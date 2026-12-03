use std::collections::{BTreeMap, BTreeSet};

use clinch_core::{DetectedSideEffect, MockCallHint, ParameterDefinition};
use mago_syntax::cst::cst::access::{Access, ClassConstantAccess};
use mago_syntax::cst::cst::argument::Argument;
use mago_syntax::cst::cst::array::ArrayElement;
use mago_syntax::cst::cst::assignment::AssignmentOperator;
use mago_syntax::cst::cst::binary::{Binary, BinaryOperator};
use mago_syntax::cst::cst::call::{Call, FunctionCall, StaticMethodCall};
use mago_syntax::cst::cst::class_like::member::ClassLikeMemberSelector;
use mago_syntax::cst::cst::construct::Construct;
use mago_syntax::cst::cst::control_flow::r#if::IfBody;
use mago_syntax::cst::cst::control_flow::r#match::MatchArm;
use mago_syntax::cst::cst::expression::Expression;
use mago_syntax::cst::cst::function_like::parameter::FunctionLikeParameterList;
use mago_syntax::cst::cst::literal::Literal;
use mago_syntax::cst::cst::statement::Statement;
use mago_syntax::cst::cst::unary::UnaryPrefixOperator;
use mago_syntax::cst::cst::variable::Variable;

use crate::mago_parse::{
    ImportScope, ParsedPhp, bytes_str, format_hint_cst, resolve_identifier_cst,
};
use crate::metadata::eval_php_string_literal;
use crate::PhpMethodMetadata;

/// Per-class context shared when analyzing method bodies.
#[derive(Debug, Clone, Default)]
pub struct ClassAnalysisContext {
    pub class_fqcn: String,
    pub class_short: String,
    pub constructor_param_names: Vec<String>,
    pub ctor_dep_prop_names: BTreeSet<String>,
    pub string_constants: BTreeMap<String, String>,
    pub all_method_names: BTreeSet<String>,
}

/// Summary of a private/protected helper method for intra-class constraint propagation.
#[derive(Debug, Clone, Default)]
pub struct HelperSummary {
    pub param_constraints: Vec<Vec<String>>,
    pub side_effects: Vec<DetectedSideEffect>,
    pub throws: Vec<String>,
    pub required_env_vars: Vec<String>,
    pub required_constants: Vec<String>,
    pub calls_exit: bool,
}

/// Tracks structural string clues per parameter before combining into `struct_sample:...`.
#[derive(Debug, Clone, Default)]
struct StringSampleClues {
    prefix: Option<String>,
    suffix: Option<String>,
    contains: Vec<String>,
    delims: Vec<String>,
    explicit_samples: Vec<String>,
}

impl StringSampleClues {
    fn synthesize(&self) -> Vec<String> {
        let mut out = Vec::new();
        for exp in &self.explicit_samples {
            if !out.contains(exp) {
                out.push(exp.clone());
            }
        }
        // Special braced CSV (`{` + `}` + `,`)
        if self.contains.iter().any(|c| c == "{")
            && self.contains.iter().any(|c| c == "}")
            && self.delims.iter().any(|d| d == ",")
        {
            out.push("{a,b}".to_string());
            return out;
        }
        // Key-value delimiter list (e.g. explode(';', $p) + str_contains($p, '='))
        if let Some(sep) = self.delims.first() {
            if self.contains.iter().any(|c| c == "=") {
                out.push(format!("a=1{}b=2", sep));
                return out;
            }
        }
        // Prefix / contains / suffix combination
        if self.prefix.is_some() || self.suffix.is_some() || !self.contains.is_empty() {
            let mut s = String::new();
            if let Some(ref pre) = self.prefix {
                s.push_str(pre);
            }
            if !self.contains.is_empty() {
                s.push('a');
                for c in &self.contains {
                    s.push_str(c);
                }
                s.push('b');
            } else {
                s.push_str("val");
            }
            if let Some(ref suf) = self.suffix {
                s.push_str(suf);
            }
            if !out.contains(&s) {
                out.push(s);
            }
            return out;
        }
        // Single delimiter explode
        for d in &self.delims {
            let sample = format!("a{}b", d);
            if !out.contains(&sample) {
                out.push(sample);
            }
        }
        out
    }
}

/// Accumulated body analysis facts for a single method or function.
#[derive(Debug, Clone, Default)]
pub struct BodyAnalysis {
    pub param_constraints: BTreeMap<String, Vec<String>>,
    pub relational_constraints: Vec<String>,
    pub detected_side_effects: Vec<DetectedSideEffect>,
    pub throws: Vec<String>,
    pub sequential_mock_targets: Vec<String>,
    pub has_catch_block: bool,
    pub calls_exit: bool,
    pub emitted_events: Vec<String>,
    pub ctor_constraints: BTreeMap<String, Vec<String>>,
    pub reads_props: Vec<String>,
    pub writes_props: Vec<String>,
    pub mock_call_hints: Vec<MockCallHint>,
    pub returned_callable_params: Vec<ParameterDefinition>,
    pub required_env_vars: Vec<String>,
    pub required_constants: Vec<String>,
    pub called_self_helpers: Vec<(String, Vec<Option<String>>)>,
}

/// Tracks active parameter bindings, local aliases, string-fn aliases, and closure shadowing.
#[derive(Debug, Clone)]
struct LexicalScope {
    param_names: BTreeSet<String>,
    param_types: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    string_var_values: BTreeMap<String, String>,
    shadowed: BTreeSet<String>,
}

impl LexicalScope {
    fn from_params(params: &[ParameterDefinition]) -> Self {
        let mut param_names = BTreeSet::new();
        let mut param_types = BTreeMap::new();
        for p in params {
            param_names.insert(p.name.clone());
            param_types.insert(p.name.clone(), p.param_type.clone());
        }
        Self {
            param_names,
            param_types,
            aliases: BTreeMap::new(),
            string_var_values: BTreeMap::new(),
            shadowed: BTreeSet::new(),
        }
    }

    fn resolve_var(&self, raw_var: &str) -> Option<String> {
        let name = raw_var.trim_start_matches('$');
        if self.shadowed.contains(name) {
            return None;
        }
        if self.param_names.contains(name) {
            return Some(name.to_string());
        }
        self.aliases.get(name).cloned()
    }

    fn enter_closure(&self, param_names: &[String], use_captures: &[String]) -> Self {
        let mut next = LexicalScope {
            param_names: BTreeSet::new(),
            param_types: self.param_types.clone(),
            aliases: BTreeMap::new(),
            string_var_values: BTreeMap::new(),
            shadowed: self.shadowed.clone(),
        };
        for p in &self.param_names {
            if use_captures.contains(p) && !param_names.iter().any(|cp| cp == p) {
                next.param_names.insert(p.clone());
            } else {
                next.shadowed.insert(p.clone());
            }
        }
        for (a, target) in &self.aliases {
            if use_captures.contains(a) && !param_names.iter().any(|cp| cp == a) {
                next.aliases.insert(a.clone(), target.clone());
            } else {
                next.shadowed.insert(a.clone());
            }
        }
        for cp in param_names {
            next.shadowed.insert(cp.clone());
        }
        next
    }

    fn enter_arrow_fn(&self, param_names: &[String]) -> Self {
        let mut next = self.clone();
        for cp in param_names {
            next.param_names.remove(cp);
            next.aliases.remove(cp);
            next.shadowed.insert(cp.clone());
        }
        next
    }
}

struct BodyWalker<'a, 'arena> {
    parsed: &'a ParsedPhp<'arena>,
    import_scope: &'a ImportScope,
    class_ctx: Option<&'a ClassAnalysisContext>,
    method_name: &'a str,
    out: BodyAnalysis,
    string_clues: BTreeMap<String, StringSampleClues>,
    /// Tracks local variables passed by reference/out-var to mock calls (e.g., `$buf` in `$this->repo->fill($buf)` -> index into `mock_call_hints`).
    out_var_hint_indices: BTreeMap<String, usize>,
    cond_depth: usize,
    loop_depth: usize,
    has_preg_call: bool,
}

impl<'a, 'arena> BodyWalker<'a, 'arena> {
    fn push_param_constraint(&mut self, param: &str, c: String) {
        let list = self
            .out
            .param_constraints
            .entry(param.to_string())
            .or_default();
        if !list.contains(&c) {
            list.push(c);
        }
    }

    fn push_ctor_constraint(&mut self, prop: &str, c: String) {
        if let Some(ctx) = self.class_ctx {
            let prop_l = prop.to_ascii_lowercase();
            if let Some(ctor_p) = ctx
                .constructor_param_names
                .iter()
                .find(|cp| cp.to_ascii_lowercase() == prop_l)
            {
                let list = self.out.ctor_constraints.entry(ctor_p.clone()).or_default();
                if !list.contains(&c) {
                    list.push(c);
                }
            }
        }
    }

    fn push_unique(vec: &mut Vec<String>, val: String) {
        if !val.is_empty() && !vec.contains(&val) {
            vec.push(val);
        }
    }

    fn push_prop_read(&mut self, prop: String) {
        if let Some(ctx) = self.class_ctx {
            if ctx.ctor_dep_prop_names.contains(&prop.to_ascii_lowercase()) {
                return;
            }
        }
        Self::push_unique(&mut self.out.reads_props, prop);
    }

    fn push_prop_write(&mut self, prop: String) {
        if let Some(ctx) = self.class_ctx {
            if ctx.ctor_dep_prop_names.contains(&prop.to_ascii_lowercase()) {
                return;
            }
        }
        Self::push_unique(&mut self.out.writes_props, prop);
    }

    fn push_side_effect(&mut self, effect_type: &str, target: &str, mockable: bool) {
        let existing = self
            .out
            .detected_side_effects
            .iter()
            .any(|se| se.effect_type == effect_type && se.target == target);
        if !existing {
            self.out.detected_side_effects.push(DetectedSideEffect {
                effect_type: effect_type.to_string(),
                target: target.to_string(),
                mockable,
            });
        }
    }

    fn record_throw_guard_inversion(&mut self, cond: &Expression<'arena>, scope: &LexicalScope) {
        if let Expression::Binary(b) = cond.unparenthesized() {
            if let Some(raw_op) = map_cmp_op(&b.operator) {
                let oriented = if let (Some(p), Some(num)) =
                    (self.expr_as_param(b.lhs, scope), eval_number_literal(b.rhs))
                {
                    Some((p, raw_op, num))
                } else if let (Some(num), Some(p)) =
                    (eval_number_literal(b.lhs), self.expr_as_param(b.rhs, scope))
                {
                    Some((p, flip_cmp_op(raw_op), num))
                } else {
                    None
                };
                if let Some((p, op, mut num)) = oriented {
                    let neg_op = match op {
                        "<" => ">=",
                        "<=" => ">",
                        ">" => "<=",
                        ">=" => "<",
                        _ => return,
                    };
                    let is_float = scope
                        .param_types
                        .get(&p)
                        .map(|t| t.contains("float"))
                        .unwrap_or(false);
                    if is_float && !num.contains('.') {
                        num.push_str(".0");
                    }
                    self.push_param_constraint(&p, format!("{} {}", neg_op, num));
                }
            }
        }
    }

    fn record_mock_hint(
        &mut self,
        dep: &str,
        method: &str,
        arg_list: &mago_syntax::cst::cst::argument::ArgumentList<'arena>,
    ) {
        let target = format!("{}.{}", dep, method);
        let unconditional = self.cond_depth == 0;
        let mut literal_args = Vec::new();
        let mut all_literal = true;
        let mut mutate_arg_index = None;
        let mut out_var_name: Option<String> = None;

        for (idx, arg) in arg_list.arguments.iter().enumerate() {
            let v = match arg {
                Argument::Positional(p) => p.value,
                Argument::Named(n) => n.value,
            };
            if let Some(lit) = eval_literal_json(v) {
                literal_args.push(lit);
            } else {
                all_literal = false;
                if let Expression::Variable(Variable::Direct(dv)) = v.unparenthesized() {
                    if mutate_arg_index.is_none() {
                        mutate_arg_index = Some(idx);
                        out_var_name = Some(bytes_str(dv.name).trim_start_matches('$').to_string());
                    }
                }
            }
        }

        let lit_vec = if all_literal && !literal_args.is_empty() {
            literal_args
        } else {
            Vec::new()
        };

        // Allow multiple distinct call hints with different literal_args (e.g. find('A'), find('B'))
        let exact_dup = self.out.mock_call_hints.iter_mut().find(|h| {
            h.target == target && h.literal_args == lit_vec && h.mutate_arg_index == mutate_arg_index
        });

        if let Some(existing) = exact_dup {
            existing.unconditional = existing.unconditional || unconditional;
        } else if self.out.mock_call_hints.len() < 12 {
            let hint_idx = self.out.mock_call_hints.len();
            self.out.mock_call_hints.push(MockCallHint {
                target,
                literal_args: lit_vec,
                unconditional,
                mutate_arg_index,
                mutate_prop: None,
            });
            if let Some(vn) = out_var_name {
                self.out_var_hint_indices.insert(vn, hint_idx);
            }
        }
    }

    fn walk_stmts(&mut self, stmts: &[Statement<'arena>], scope: &mut LexicalScope) {
        for stmt in stmts {
            self.walk_stmt(stmt, scope);
        }
    }

    fn walk_stmt(&mut self, stmt: &Statement<'arena>, scope: &mut LexicalScope) {
        match stmt {
            Statement::Block(b) => self.walk_stmts(b.statements.as_slice(), scope),
            Statement::If(i) => {
                self.cond_depth += 1;
                self.analyze_condition(i.condition, scope);
                match &i.body {
                    IfBody::Statement(body) => {
                        if stmt_has_direct_throw(body.statement) {
                            self.record_throw_guard_inversion(i.condition, scope);
                        }
                        self.walk_stmt(body.statement, scope);
                        for ei in body.else_if_clauses.iter() {
                            self.analyze_condition(ei.condition, scope);
                            self.walk_stmt(ei.statement, scope);
                        }
                        if let Some(el) = &body.else_clause {
                            self.walk_stmt(el.statement, scope);
                        }
                    }
                    IfBody::ColonDelimited(body) => {
                        if body.statements.as_slice().iter().any(stmt_has_direct_throw) {
                            self.record_throw_guard_inversion(i.condition, scope);
                        }
                        self.walk_stmts(body.statements.as_slice(), scope);
                        for ei in body.else_if_clauses.iter() {
                            self.analyze_condition(ei.condition, scope);
                            self.walk_stmts(ei.statements.as_slice(), scope);
                        }
                        if let Some(el) = &body.else_clause {
                            self.walk_stmts(el.statements.as_slice(), scope);
                        }
                    }
                }
                self.cond_depth -= 1;
            }
            Statement::Switch(sw) => {
                self.cond_depth += 1;
                self.walk_expr(sw.expression, scope);
                let target_param = self.expr_as_param(sw.expression, scope);
                for case in sw.body.cases() {
                    if let Some(case_expr) = case.expression() {
                        self.walk_expr(case_expr, scope);
                        if let Some(ref p) = target_param {
                            self.extract_eq_from_literal(p, case_expr);
                        }
                    }
                    self.walk_stmts(case.statements(), scope);
                }
                self.cond_depth -= 1;
            }
            Statement::Foreach(fe) => {
                self.loop_depth += 1;
                self.walk_expr(fe.expression, scope);
                if let Some(p) = self.expr_as_param(fe.expression, scope) {
                    self.push_param_constraint(&p, "loop_iter".to_string());
                } else if let Expression::Call(Call::Function(fc)) = fe.expression.unparenthesized() {
                    if let Some(cb) = self.expr_as_param(fc.function, scope) {
                        self.push_param_constraint(&cb, "cb_return:array".to_string());
                    }
                }
                match &fe.body {
                    mago_syntax::cst::cst::r#loop::foreach::ForeachBody::Statement(s) => {
                        self.walk_stmt(s, scope);
                    }
                    mago_syntax::cst::cst::r#loop::foreach::ForeachBody::ColonDelimited(b) => {
                        self.walk_stmts(b.statements.as_slice(), scope);
                    }
                }
                self.loop_depth -= 1;
            }
            Statement::For(f) => {
                self.loop_depth += 1;
                for e in f.initializations.iter() {
                    self.walk_expr(e, scope);
                }
                for e in f.conditions.iter() {
                    self.analyze_condition(e, scope);
                }
                for e in f.increments.iter() {
                    self.walk_expr(e, scope);
                }
                self.walk_stmts(f.body.statements(), scope);
                self.loop_depth -= 1;
            }
            Statement::While(w) => {
                self.loop_depth += 1;
                self.cond_depth += 1;
                self.analyze_condition(w.condition, scope);
                self.cond_depth -= 1;
                self.walk_stmts(w.body.statements(), scope);
                self.loop_depth -= 1;
            }
            Statement::DoWhile(dw) => {
                self.loop_depth += 1;
                self.walk_stmt(dw.statement, scope);
                self.cond_depth += 1;
                self.analyze_condition(dw.condition, scope);
                self.cond_depth -= 1;
                self.loop_depth -= 1;
            }
            Statement::Try(t) => {
                if !t.catch_clauses.is_empty() {
                    self.out.has_catch_block = true;
                }
                self.walk_stmts(t.block.statements.as_slice(), scope);
                for c in t.catch_clauses.iter() {
                    self.walk_stmts(c.block.statements.as_slice(), scope);
                }
                if let Some(fin) = &t.finally_clause {
                    self.walk_stmts(fin.block.statements.as_slice(), scope);
                }
            }
            Statement::Return(ret) => {
                if let Some(val) = ret.value {
                    self.capture_returned_callable(val);
                    // Detect `return self::method($param)` forwarding
                    self.detect_return_forwarding(val, scope);
                    self.walk_expr(val, scope);
                }
            }
            Statement::Unset(u) => {
                for expr in u.values.iter() {
                    if let Some(prop) = extract_this_prop_from_lvalue(expr) {
                        self.push_prop_write(prop);
                    } else {
                        self.walk_expr(expr, scope);
                    }
                }
            }
            Statement::Echo(e) => {
                for v in e.values.iter() {
                    self.walk_expr(v, scope);
                }
            }
            Statement::EchoTag(e) => {
                for v in e.values.iter() {
                    self.walk_expr(v, scope);
                }
            }
            Statement::Expression(es) => self.walk_expr(es.expression, scope),
            _ => {}
        }
    }

    fn detect_return_forwarding(&mut self, expr: &Expression<'arena>, scope: &LexicalScope) {
        let Some(ctx) = self.class_ctx else {
            return;
        };
        let (callee_method, arg_list) = match expr.unparenthesized() {
            Expression::Call(Call::StaticMethod(sc)) => {
                if !matches!(sc.class.unparenthesized(), Expression::Self_(_) | Expression::Static(_)) {
                    return;
                }
                let ClassLikeMemberSelector::Identifier(id) = sc.method else {
                    return;
                };
                (bytes_str(id.value), &sc.argument_list)
            }
            Expression::Call(Call::Method(mc)) => {
                if !is_this_var(mc.object) {
                    return;
                }
                let ClassLikeMemberSelector::Identifier(id) = mc.method else {
                    return;
                };
                (bytes_str(id.value), &mc.argument_list)
            }
            _ => return,
        };
        if callee_method == self.method_name || !ctx.all_method_names.contains(callee_method) {
            return;
        }
        for (idx, arg) in arg_list.arguments.iter().enumerate() {
            let v = match arg {
                Argument::Positional(p) => p.value,
                Argument::Named(n) => n.value,
            };
            if let Some(p) = self.expr_as_param(v, scope) {
                self.push_param_constraint(
                    &p,
                    format!("forward:{}::{}:{}", ctx.class_short, callee_method, idx),
                );
            }
        }
    }

    fn capture_returned_callable(&mut self, expr: &Expression<'arena>) {
        if !self.out.returned_callable_params.is_empty() {
            return;
        }
        match expr.unparenthesized() {
            Expression::Closure(cl) => {
                let mut params = extract_closure_param_defs(&cl.parameter_list, self.import_scope, self.parsed);
                let inner = analyze_method_body(
                    self.parsed,
                    self.import_scope,
                    None,
                    "<closure>",
                    cl.body.statements.as_slice(),
                    &params,
                );
                for p in &mut params {
                    if let Some(cs) = inner.param_constraints.get(&p.name) {
                        p.constraints.extend(cs.iter().cloned());
                    }
                }
                self.out.returned_callable_params = params;
            }
            Expression::ArrowFunction(af) => {
                let mut params = extract_closure_param_defs(&af.parameter_list, self.import_scope, self.parsed);
                let mut scope = LexicalScope::from_params(&params);
                let mut sub_walker = BodyWalker {
                    parsed: self.parsed,
                    import_scope: self.import_scope,
                    class_ctx: None,
                    method_name: "<arrow>",
                    out: BodyAnalysis::default(),
                    string_clues: BTreeMap::new(),
                    out_var_hint_indices: BTreeMap::new(),
                    cond_depth: 0,
                    loop_depth: 0,
                    has_preg_call: false,
                };
                sub_walker.walk_expr(af.expression, &mut scope);
                sub_walker.finalize_string_samples();
                for p in &mut params {
                    if let Some(cs) = sub_walker.out.param_constraints.get(&p.name) {
                        p.constraints.extend(cs.iter().cloned());
                    }
                }
                self.out.returned_callable_params = params;
            }
            _ => {}
        }
    }

    fn walk_expr(&mut self, expr: &Expression<'arena>, scope: &mut LexicalScope) {
        match expr {
            Expression::Parenthesized(p) => self.walk_expr(p.expression, scope),
            Expression::Assignment(assign) => {
                self.walk_expr(assign.rhs, scope);
                if matches!(assign.operator, AssignmentOperator::Coalesce(_)) {
                    self.record_nullish_lhs(assign.lhs, scope);
                }
                if let Some(prop) = extract_this_prop_direct(assign.lhs) {
                    if !matches!(assign.operator, AssignmentOperator::Assign(_)) {
                        self.push_prop_read(prop.clone());
                    }
                    self.push_prop_write(prop);
                } else if let Expression::ArrayAccess(aa) = assign.lhs {
                    if let Some(prop) = extract_this_prop_from_lvalue(aa.array) {
                        self.push_prop_write(prop);
                    }
                    self.walk_expr(aa.index, scope);
                } else if let Expression::ArrayAppend(ap) = assign.lhs {
                    if let Some(prop) = extract_this_prop_from_lvalue(ap.array) {
                        self.push_prop_write(prop);
                    }
                } else if let Expression::Variable(Variable::Direct(dv)) = assign.lhs {
                    let var_name = bytes_str(dv.name).trim_start_matches('$').to_string();
                    if matches!(assign.operator, AssignmentOperator::Assign(_)) {
                        if let Some(lit_str) = eval_php_preg_or_literal(assign.rhs) {
                            if lit_str.to_ascii_lowercase().starts_with("preg_") {
                                self.has_preg_call = true;
                            }
                            scope.string_var_values.insert(var_name.clone(), lit_str);
                        } else if !scope
                            .string_var_values
                            .get(&var_name)
                            .is_some_and(|v| v.to_ascii_lowercase().starts_with("preg_"))
                        {
                            scope.string_var_values.remove(&var_name);
                        }
                        if let Some(src_param) = self.expr_as_param(assign.rhs, scope) {
                            scope.aliases.insert(var_name, src_param);
                        } else {
                            // Same-scope reassignment (`$urn = match(...)`, `$port = (int)$port`):
                            // keep `$param` resolvable instead of shadowing it for the rest of the method.
                            scope.aliases.remove(&var_name);
                        }
                    }
                } else {
                    self.walk_expr(assign.lhs, scope);
                }
            }
            Expression::Conditional(cond) => {
                self.cond_depth += 1;
                self.analyze_condition(cond.condition, scope);
                if let Some(then) = cond.then {
                    self.walk_expr(then, scope);
                }
                self.walk_expr(cond.r#else, scope);
                self.cond_depth -= 1;
            }
            Expression::Match(m) => {
                self.cond_depth += 1;
                self.walk_expr(m.expression, scope);
                let target_param = self.expr_as_param(m.expression, scope);
                for arm in m.arms.iter() {
                    match arm {
                        MatchArm::Expression(expr_arm) => {
                            for c in expr_arm.conditions.iter() {
                                self.walk_expr(c, scope);
                                if let Some(ref p) = target_param {
                                    self.extract_eq_from_literal(p, c);
                                }
                            }
                            self.walk_expr(expr_arm.expression, scope);
                        }
                        MatchArm::Default(def_arm) => {
                            self.walk_expr(def_arm.expression, scope);
                        }
                    }
                }
                self.cond_depth -= 1;
            }
            Expression::Binary(bin) => {
                if matches!(bin.operator, BinaryOperator::NullCoalesce(_)) {
                    self.record_nullish_lhs(bin.lhs, scope);
                    self.walk_expr(bin.lhs, scope);
                    self.walk_expr(bin.rhs, scope);
                } else if matches!(
                    bin.operator,
                    BinaryOperator::And(_)
                        | BinaryOperator::Or(_)
                        | BinaryOperator::LowAnd(_)
                        | BinaryOperator::LowOr(_)
                        | BinaryOperator::Equal(_)
                        | BinaryOperator::NotEqual(_)
                        | BinaryOperator::Identical(_)
                        | BinaryOperator::NotIdentical(_)
                        | BinaryOperator::LessThan(_)
                        | BinaryOperator::LessThanOrEqual(_)
                        | BinaryOperator::GreaterThan(_)
                        | BinaryOperator::GreaterThanOrEqual(_)
                        | BinaryOperator::Instanceof(_)
                ) {
                    self.analyze_condition(expr, scope);
                } else {
                    self.walk_expr(bin.lhs, scope);
                    self.walk_expr(bin.rhs, scope);
                }
            }
            Expression::UnaryPrefix(u) => {
                if matches!(
                    u.operator,
                    UnaryPrefixOperator::PreIncrement(_) | UnaryPrefixOperator::PreDecrement(_)
                ) {
                    if let Some(prop) = extract_this_prop_direct(u.operand) {
                        self.push_prop_read(prop.clone());
                        self.push_prop_write(prop);
                        return;
                    }
                }
                self.walk_expr(u.operand, scope);
            }
            Expression::UnaryPostfix(u) => {
                if let Some(prop) = extract_this_prop_direct(u.operand) {
                    self.push_prop_read(prop.clone());
                    self.push_prop_write(prop);
                } else {
                    self.walk_expr(u.operand, scope);
                }
            }
            Expression::Access(acc) => self.analyze_access(acc, scope),
            Expression::ArrayAccess(aa) => {
                if let Expression::Variable(Variable::Direct(dv)) = aa.array.unparenthesized() {
                    let vname = bytes_str(dv.name).trim_start_matches('$');
                    if let Some(&hint_idx) = self.out_var_hint_indices.get(vname) {
                        if let Some(key) = eval_php_string_literal(aa.index) {
                            if let Some(hint) = self.out.mock_call_hints.get_mut(hint_idx) {
                                if hint.mutate_prop.is_none() {
                                    hint.mutate_prop = Some(key);
                                }
                            }
                        }
                    }
                    let raw_v = bytes_str(dv.name);
                    if raw_v == "$_ENV" || raw_v == "$_SERVER" {
                        if let Some(k) = eval_php_string_literal(aa.index) {
                            if is_env_like_key(&k) {
                                Self::push_unique(&mut self.out.required_env_vars, k);
                            }
                        }
                    }
                }
                if let Some(param) = self.expr_as_param(aa.index, scope) {
                    if let Some(tbl_name) = extract_lookup_table_name(aa.array) {
                        self.push_param_constraint(&param, format!("lookup_key:{}", tbl_name));
                    }
                }
                if let Some(param) = self.expr_as_param(aa.array, scope) {
                    if is_php_array_or_mixed_prop_target(scope.param_types.get(&param)) {
                        if let Some(key) = eval_php_string_literal(aa.index) {
                            if !key.is_empty() && key.len() <= 32 {
                                self.push_param_constraint_limit(&param, format!("prop:{}", key), 8);
                            }
                        }
                    }
                }
                self.walk_expr(aa.array, scope);
                self.walk_expr(aa.index, scope);
            }
            Expression::Array(arr) => {
                for el in arr.elements.iter() {
                    self.walk_array_element(el, scope);
                }
            }
            Expression::LegacyArray(arr) => {
                for el in arr.elements.iter() {
                    self.walk_array_element(el, scope);
                }
            }
            Expression::Call(call) => self.analyze_call(call, None, scope),
            Expression::Instantiation(inst) => {
                let ctor_cls_short: Option<String> = match inst.class.unparenthesized() {
                    Expression::Identifier(id) => {
                        let short = bytes_str(id.last_segment());
                        let cname = short.to_ascii_lowercase();
                        if matches!(cname.as_str(), "datetime" | "datetimeimmutable") {
                            self.push_side_effect("clock_read", "clock.now", true);
                        }
                        if cname.ends_with("exception") || cname.ends_with("error") {
                            None
                        } else {
                            Some(short.to_string())
                        }
                    }
                    Expression::Self_(_) | Expression::Static(_) => {
                        self.class_ctx.map(|c| c.class_short.clone()).filter(|s| !s.is_empty())
                    }
                    _ => None,
                };
                if let Some(args) = &inst.argument_list {
                    for (idx, arg) in args.arguments.iter().enumerate() {
                        let v = match arg {
                            Argument::Positional(p) => p.value,
                            Argument::Named(n) => n.value,
                        };
                        if let Some(ref cls_short) = ctor_cls_short {
                            if let Some(p) = self.expr_as_param(v, scope) {
                                self.push_param_constraint(
                                    &p,
                                    format!("forward:{}::__construct:{}", cls_short, idx),
                                );
                            }
                        }
                        self.walk_expr(v, scope);
                    }
                }
            }
            Expression::Throw(th) => {
                self.analyze_throw(th.exception);
                self.walk_expr(th.exception, scope);
            }
            Expression::Closure(cl) => {
                let cparams: Vec<String> = cl
                    .parameter_list
                    .parameters
                    .iter()
                    .map(|p| bytes_str(p.variable.name).trim_start_matches('$').to_string())
                    .collect();
                let captures: Vec<String> = cl
                    .use_clause
                    .as_ref()
                    .map(|uc| {
                        uc.variables
                            .iter()
                            .map(|v| bytes_str(v.variable.name).trim_start_matches('$').to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                let mut inner = scope.enter_closure(&cparams, &captures);
                self.walk_stmts(cl.body.statements.as_slice(), &mut inner);
            }
            Expression::ArrowFunction(af) => {
                let cparams: Vec<String> = af
                    .parameter_list
                    .parameters
                    .iter()
                    .map(|p| bytes_str(p.variable.name).trim_start_matches('$').to_string())
                    .collect();
                let mut inner = scope.enter_arrow_fn(&cparams);
                self.walk_expr(af.expression, &mut inner);
            }
            Expression::CompositeString(cs) => {
                for part in cs.parts().iter() {
                    match part {
                        mago_syntax::cst::cst::string::StringPart::Expression(e) => {
                            self.walk_expr(e, scope)
                        }
                        mago_syntax::cst::cst::string::StringPart::BracedExpression(b) => {
                            self.walk_expr(b.expression, scope);
                        }
                        _ => {}
                    }
                }
            }
            Expression::ConstantAccess(ca) => {
                let cname = bytes_str(ca.name.value()).trim_start_matches('\\');
                if is_user_constant_name(cname) {
                    Self::push_unique(&mut self.out.required_constants, cname.to_string());
                }
            }
            Expression::Construct(c) => self.analyze_construct(c, scope),
            _ => {}
        }
    }

    fn walk_array_element(&mut self, el: &ArrayElement<'arena>, scope: &mut LexicalScope) {
        match el {
            ArrayElement::KeyValue(kv) => {
                self.walk_expr(kv.key, scope);
                self.walk_expr(kv.value, scope);
            }
            ArrayElement::Value(v) => self.walk_expr(v.value, scope),
            ArrayElement::Variadic(v) => self.walk_expr(v.value, scope),
            ArrayElement::Missing(_) => {}
        }
    }

    fn analyze_access(&mut self, acc: &Access<'arena>, scope: &mut LexicalScope) {
        match acc {
            Access::Property(pa) => {
                if is_this_var(pa.object) {
                    if let ClassLikeMemberSelector::Identifier(id) = pa.property {
                        self.push_prop_read(bytes_str(id.value).to_string());
                    }
                } else if let Some(p) = self.expr_as_param(pa.object, scope) {
                    if is_php_object_prop_target(scope.param_types.get(&p)) {
                        if let ClassLikeMemberSelector::Identifier(id) = pa.property {
                            self.push_param_constraint(&p, format!("prop:{}", bytes_str(id.value)));
                        }
                    }
                } else {
                    self.walk_expr(pa.object, scope);
                }
            }
            Access::NullSafeProperty(pa) => {
                if is_this_var(pa.object) {
                    if let ClassLikeMemberSelector::Identifier(id) = pa.property {
                        self.push_prop_read(bytes_str(id.value).to_string());
                    }
                } else if let Some(p) = self.expr_as_param(pa.object, scope) {
                    if is_php_object_prop_target(scope.param_types.get(&p)) {
                        if let ClassLikeMemberSelector::Identifier(id) = pa.property {
                            self.push_param_constraint(
                                &p,
                                format!("prop_nullish:{}", bytes_str(id.value)),
                            );
                        }
                    }
                } else {
                    self.walk_expr(pa.object, scope);
                }
            }
            Access::StaticProperty(sp) => self.walk_expr(sp.class, scope),
            Access::ClassConstant(_) => {}
        }
    }

    fn record_nullish_lhs(&mut self, lhs: &Expression<'arena>, scope: &LexicalScope) {
        match lhs.unparenthesized() {
            expr if self.expr_as_param(expr, scope).is_some() => {
                if let Some(p) = self.expr_as_param(expr, scope) {
                    self.push_param_constraint(&p, "nullable_guard".to_string());
                }
            }
            Expression::ArrayAccess(aa) => {
                if let Some(p) = self.expr_as_param(aa.array, scope) {
                    if is_php_array_or_mixed_prop_target(scope.param_types.get(&p)) {
                        if let Some(key) = eval_php_string_literal(aa.index) {
                            if !key.is_empty() && key.len() <= 32 {
                                self.push_param_constraint_limit(
                                    &p,
                                    format!("prop_nullish:{}", key),
                                    8,
                                );
                            }
                        }
                    }
                }
            }
            Expression::Access(Access::Property(pa)) => {
                if let Some(p) = self.expr_as_param(pa.object, scope) {
                    if is_php_object_prop_target(scope.param_types.get(&p)) {
                        if let ClassLikeMemberSelector::Identifier(id) = pa.property {
                            self.push_param_constraint(
                                &p,
                                format!("prop_nullish:{}", bytes_str(id.value)),
                            );
                        }
                    }
                }
            }
            Expression::Access(Access::NullSafeProperty(pa)) => {
                if let Some(p) = self.expr_as_param(pa.object, scope) {
                    if is_php_object_prop_target(scope.param_types.get(&p)) {
                        if let ClassLikeMemberSelector::Identifier(id) = pa.property {
                            self.push_param_constraint(
                                &p,
                                format!("prop_nullish:{}", bytes_str(id.value)),
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn analyze_construct(&mut self, c: &Construct<'arena>, scope: &mut LexicalScope) {
        match c {
            Construct::Isset(i) => {
                for v in i.values.iter() {
                    if let Expression::ArrayAccess(aa) = v.unparenthesized() {
                        if let Some(p) = self.expr_as_param(aa.index, scope) {
                            if let Some(tbl) = extract_lookup_table_name(aa.array) {
                                self.push_param_constraint(&p, format!("lookup_key:{}", tbl));
                            }
                        }
                    }
                    if let Some(p) = self.expr_as_param(v, scope) {
                        self.push_param_constraint(&p, "nullable_guard".to_string());
                    }
                    self.walk_expr(v, scope);
                }
            }
            Construct::Empty(e) => {
                if let Some(p) = self.expr_as_param(e.value, scope) {
                    self.push_param_constraint(&p, "non-empty-string".to_string());
                }
                self.walk_expr(e.value, scope);
            }
            Construct::Eval(e) => self.walk_expr(e.value, scope),
            Construct::Include(e) => self.walk_expr(e.value, scope),
            Construct::IncludeOnce(e) => self.walk_expr(e.value, scope),
            Construct::Require(e) => self.walk_expr(e.value, scope),
            Construct::RequireOnce(e) => self.walk_expr(e.value, scope),
            Construct::Print(e) => self.walk_expr(e.value, scope),
            Construct::Exit(e) => {
                self.out.calls_exit = true;
                if let Some(args) = &e.arguments {
                    for arg in args.arguments.iter() {
                        let v = match arg {
                            Argument::Positional(p) => p.value,
                            Argument::Named(n) => n.value,
                        };
                        self.walk_expr(v, scope);
                    }
                }
            }
            Construct::Die(e) => {
                self.out.calls_exit = true;
                if let Some(args) = &e.arguments {
                    for arg in args.arguments.iter() {
                        let v = match arg {
                            Argument::Positional(p) => p.value,
                            Argument::Named(n) => n.value,
                        };
                        self.walk_expr(v, scope);
                    }
                }
            }
        }
    }

    fn analyze_throw(&mut self, expr: &Expression<'arena>) {
        if let Expression::Instantiation(inst) = expr.unparenthesized() {
            if let Expression::Identifier(id) = inst.class.unparenthesized() {
                let resolved = resolve_identifier_cst(id, self.import_scope, &self.parsed.names, true);
                Self::push_unique(&mut self.out.throws, resolved);
            }
        }
    }

    fn analyze_condition(&mut self, expr: &Expression<'arena>, scope: &mut LexicalScope) {
        match expr.unparenthesized() {
            Expression::Binary(bin) => {
                if matches!(
                    bin.operator,
                    BinaryOperator::And(_)
                        | BinaryOperator::Or(_)
                        | BinaryOperator::LowAnd(_)
                        | BinaryOperator::LowOr(_)
                ) {
                    self.extract_compound_or_relational(bin, scope);
                    self.analyze_condition(bin.lhs, scope);
                    self.analyze_condition(bin.rhs, scope);
                    return;
                }

                if matches!(bin.operator, BinaryOperator::Instanceof(_)) {
                    if let Some(p) = self.expr_as_param(bin.lhs, scope) {
                        let cls_name = match bin.rhs.unparenthesized() {
                            Expression::Identifier(id) => {
                                Some(resolve_identifier_cst(id, self.import_scope, &self.parsed.names, true))
                            }
                            Expression::Self_(_) | Expression::Static(_) => {
                                self.class_ctx.map(|c| c.class_fqcn.clone()).filter(|s| !s.is_empty())
                            }
                            _ => None,
                        };
                        if let Some(cls) = cls_name {
                            self.push_param_constraint(&p, format!("instanceof:{}", cls));
                        }
                    }
                    self.walk_expr(bin.lhs, scope);
                    self.walk_expr(bin.rhs, scope);
                    return;
                }

                if let Some(cmp_op) = map_cmp_op(&bin.operator) {
                    self.analyze_comparison(bin.lhs, cmp_op, bin.rhs, scope);
                    return;
                }

                self.walk_expr(bin.lhs, scope);
                self.walk_expr(bin.rhs, scope);
            }
            Expression::UnaryPrefix(u) => {
                if matches!(u.operator, UnaryPrefixOperator::Not(_)) {
                    if let Some(p) = self.expr_as_param(u.operand, scope) {
                        self.push_param_constraint(&p, "non-empty-string".to_string());
                    } else if let Expression::Call(Call::Function(fc)) = u.operand.unparenthesized() {
                        if let Some(cb) = self.expr_as_param(fc.function, scope) {
                            self.push_param_constraint(&cb, "cb_return:bool".to_string());
                        }
                    }
                }
                self.analyze_condition(u.operand, scope);
            }
            Expression::Call(Call::Function(fc)) => {
                if let Some(cb) = self.expr_as_param(fc.function, scope) {
                    self.push_param_constraint(&cb, "cb_return:bool".to_string());
                }
                self.analyze_function_call(fc, scope);
            }
            Expression::Call(Call::Method(mc)) => {
                self.analyze_method_call_hint(mc.object, &mc.method, &mc.argument_list, scope);
            }
            Expression::Call(Call::NullSafeMethod(mc)) => {
                self.analyze_method_call_hint(mc.object, &mc.method, &mc.argument_list, scope);
            }
            _ => self.walk_expr(expr, scope),
        }
    }

    fn extract_compound_or_relational(&mut self, bin: &Binary<'arena>, scope: &LexicalScope) {
        let joiner = match bin.operator {
            BinaryOperator::And(_) | BinaryOperator::LowAnd(_) => "&&",
            BinaryOperator::Or(_) | BinaryOperator::LowOr(_) => "||",
            _ => return,
        };
        if let (Some(l_str), Some(r_str)) = (
            self.format_compound_part(bin.lhs, scope, true),
            self.format_compound_part(bin.rhs, scope, true),
        ) {
            Self::push_unique(
                &mut self.out.relational_constraints,
                format!("compound:{}{}{}", l_str, joiner, r_str),
            );
        }
    }

    fn format_compound_part(
        &self,
        expr: &Expression<'arena>,
        scope: &LexicalScope,
        parenthesize_nested: bool,
    ) -> Option<String> {
        match expr.unparenthesized() {
            Expression::Binary(b)
                if matches!(
                    b.operator,
                    BinaryOperator::And(_)
                        | BinaryOperator::Or(_)
                        | BinaryOperator::LowAnd(_)
                        | BinaryOperator::LowOr(_)
                ) =>
            {
                let inner_j = match b.operator {
                    BinaryOperator::And(_) | BinaryOperator::LowAnd(_) => "&&",
                    _ => "||",
                };
                let l = self.format_compound_part(b.lhs, scope, false)?;
                let r = self.format_compound_part(b.rhs, scope, false)?;
                if parenthesize_nested {
                    Some(format!("({}{}{})", l, inner_j, r))
                } else {
                    Some(format!("{}{}{}", l, inner_j, r))
                }
            }
            Expression::Binary(b) => {
                let raw_op = match b.operator {
                    BinaryOperator::LessThan(_) => "<",
                    BinaryOperator::LessThanOrEqual(_) => "<=",
                    BinaryOperator::GreaterThan(_) => ">",
                    BinaryOperator::GreaterThanOrEqual(_) => ">=",
                    BinaryOperator::Identical(_) | BinaryOperator::Equal(_) => "==",
                    BinaryOperator::NotIdentical(_) | BinaryOperator::NotEqual(_) => "!=",
                    _ => return None,
                };
                let lit_str = |e: &Expression<'_>| -> Option<String> {
                    eval_number_literal(e).or_else(|| {
                        eval_php_string_literal(e).map(|s| format!("'{}'", s.replace('\'', "\\'")))
                    })
                };
                if let (Some(p), Some(rhs)) = (self.expr_as_param(b.lhs, scope), lit_str(b.rhs)) {
                    Some(format!("{} {} {}", p, raw_op, rhs))
                } else if let (Some(lhs_lit), Some(p)) =
                    (lit_str(b.lhs), self.expr_as_param(b.rhs, scope))
                {
                    Some(format!("{} {} {}", p, flip_cmp_op(raw_op), lhs_lit))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn analyze_comparison(
        &mut self,
        lhs: &Expression<'arena>,
        op: &str,
        rhs: &Expression<'arena>,
        scope: &mut LexicalScope,
    ) {
        if let (Some(lp), Some(rp)) = (self.expr_as_param(lhs, scope), self.expr_as_param(rhs, scope)) {
            if lp != rp && matches!(op, "<" | "<=" | ">" | ">=" | "==" | "!=" | "===" | "!==") {
                let norm_op = match op {
                    "===" => "==",
                    "!==" => "!=",
                    other => other,
                };
                Self::push_unique(
                    &mut self.out.relational_constraints,
                    format!("rel:{}{}{}", lp, norm_op, rp),
                );
            }
        }

        if let Expression::Binary(arith) = lhs.unparenthesized() {
            let a_op = match arith.operator {
                BinaryOperator::Addition(_) => Some("+"),
                BinaryOperator::Subtraction(_) => Some("-"),
                BinaryOperator::Multiplication(_) => Some("*"),
                BinaryOperator::Division(_) => Some("/"),
                _ => None,
            };
            if let (Some(aop), Some(lp), Some(rp), Some(tp)) = (
                a_op,
                self.expr_as_param(arith.lhs, scope),
                self.expr_as_param(arith.rhs, scope),
                self.expr_as_param(rhs, scope),
            ) {
                if matches!(op, "<" | "<=" | ">" | ">=" | "==" | "!=") {
                    Self::push_unique(
                        &mut self.out.relational_constraints,
                        format!("arith:{} {} {} {} {}", lp, aop, rp, op, tp),
                    );
                }
            }
        }

        // Constant == 'VALUE' binding (e.g. `PORTAL == 'FA'`)
        self.record_constant_equality(lhs, op, rhs);
        self.record_constant_equality(rhs, op, lhs);

        // `1 === preg_match(...)`
        if matches!(op, "===" | "==" | "!==" | "!=") {
            if is_preg_match_call(rhs) {
                self.walk_expr(rhs, scope);
                return;
            }
            if is_preg_match_call(lhs) {
                self.walk_expr(lhs, scope);
                return;
            }
        }

        // `strlen($p)` / `count($p)` comparisons
        self.extract_len_cmp(lhs, op, rhs, scope);
        self.extract_len_cmp(rhs, flip_cmp_op(op), lhs, scope);

        // Direct param vs literal/constant
        self.extract_one_sided_cmp(lhs, op, rhs, scope);
        self.extract_one_sided_cmp(rhs, flip_cmp_op(op), lhs, scope);

        self.walk_expr(lhs, scope);
        self.walk_expr(rhs, scope);
    }

    fn record_constant_equality(
        &mut self,
        const_side: &Expression<'arena>,
        op: &str,
        lit_side: &Expression<'arena>,
    ) {
        if !matches!(op, "===" | "==" | "!==" | "!=") {
            return;
        }
        if let Expression::ConstantAccess(ca) = const_side.unparenthesized() {
            let cname = bytes_str(ca.name.value()).trim_start_matches('\\');
            if is_user_constant_name(cname) {
                Self::push_unique(&mut self.out.required_constants, cname.to_string());
                if let Some(s) = eval_php_string_literal(lit_side) {
                    if !s.is_empty() {
                        Self::push_unique(&mut self.out.required_constants, format!("{}={}", cname, s));
                    }
                }
            }
        }
    }

    fn extract_len_cmp(
        &mut self,
        fn_side: &Expression<'arena>,
        op: &str,
        num_side: &Expression<'arena>,
        scope: &LexicalScope,
    ) {
        let Expression::Call(Call::Function(fc)) = fn_side.unparenthesized() else {
            return;
        };
        let Expression::Identifier(id) = fc.function.unparenthesized() else {
            return;
        };
        let fn_name = bytes_str(id.last_segment()).to_ascii_lowercase();
        if !matches!(fn_name.as_str(), "strlen" | "mb_strlen" | "count" | "sizeof") {
            return;
        }
        let Some(arg0) = first_arg_expr(&fc.argument_list) else {
            return;
        };
        let Some(num) = eval_number_literal(num_side) else {
            return;
        };
        if let Some(p) = self.expr_as_param(arg0, scope) {
            if matches!(op, "===" | "==" | "!==" | "!=") {
                self.push_param_constraint(&p, format!("length == {}", num));
            } else if matches!(op, "<" | "<=" | ">" | ">=") {
                self.push_param_constraint(&p, format!("cmp:{}:{}", op, num));
            }
        } else if let Some(prop) = extract_this_prop_direct(arg0) {
            if matches!(op, "===" | "==" | "!==" | "!=") {
                self.push_ctor_constraint(&prop, format!("length == {}", num));
            }
        }
    }

    fn extract_one_sided_cmp(
        &mut self,
        var_side: &Expression<'arena>,
        op: &str,
        lit_side: &Expression<'arena>,
        scope: &LexicalScope,
    ) {
        if let Some(p) = self.expr_as_param(var_side, scope) {
            if matches!(op, "===" | "==" | "!==" | "!=") {
                if matches!(lit_side.unparenthesized(), Expression::Literal(Literal::Null(_))) {
                    self.push_param_constraint(&p, "nullable_guard".to_string());
                    return;
                }
                self.extract_eq_from_literal(&p, lit_side);
            } else if matches!(op, "<" | "<=" | ">" | ">=") {
                if let Some(num) = eval_number_literal(lit_side) {
                    self.push_param_constraint(&p, format!("cmp:{}:{}", op, num));
                }
            }
        } else if let Some(prop) = extract_this_prop_direct(var_side) {
            if matches!(op, "===" | "==" | "!==" | "!=") {
                if let Some(s) = eval_php_string_literal(lit_side) {
                    if !s.is_empty() {
                        self.push_ctor_constraint(&prop, format!("eq:{}", s));
                    }
                } else if let Some(n) = eval_int_literal(lit_side) {
                    self.push_ctor_constraint(&prop, format!("branch_num:{}", n));
                }
            } else if matches!(op, "<" | "<=" | ">" | ">=") {
                if let Some(num) = eval_number_literal(lit_side) {
                    self.push_ctor_constraint(&prop, format!("cmp:{}:{}", op, num));
                }
            }
        }
    }

    fn extract_eq_from_literal(&mut self, param: &str, expr: &Expression<'arena>) {
        if let Some(s) = eval_php_string_literal(expr) {
            if s.is_empty() {
                self.push_param_constraint(param, "non-empty-string".to_string());
            } else {
                self.push_param_constraint(param, format!("eq:{}", s));
            }
        } else if let Some(n) = eval_int_literal(expr) {
            self.push_param_constraint(param, format!("branch_num:{}", n));
        } else if let Some(s) = self.resolve_class_string_constant(expr) {
            self.push_param_constraint(param, format!("eq:{}", s));
        }
    }

    fn analyze_call(
        &mut self,
        call: &Call<'arena>,
        _return_hint: Option<String>,
        scope: &mut LexicalScope,
    ) {
        match call {
            Call::Function(fc) => self.analyze_function_call(fc, scope),
            Call::Method(mc) => self.analyze_method_call_hint(mc.object, &mc.method, &mc.argument_list, scope),
            Call::NullSafeMethod(mc) => {
                self.analyze_method_call_hint(mc.object, &mc.method, &mc.argument_list, scope);
            }
            Call::StaticMethod(sc) => self.analyze_static_call(sc, scope),
        }
    }

    fn analyze_function_call(&mut self, fc: &FunctionCall<'arena>, scope: &mut LexicalScope) {
        let args: Vec<&Expression<'arena>> = fc
            .argument_list
            .arguments
            .iter()
            .map(|a| match a {
                Argument::Positional(p) => p.value,
                Argument::Named(n) => n.value,
            })
            .collect();

        // Handle variable function calls: `$match = 'preg_replace'; $match($fromRegexp, ...)`
        if let Expression::Variable(Variable::Direct(dv)) = fc.function.unparenthesized() {
            let vname = bytes_str(dv.name).trim_start_matches('$');
            if let Some(resolved_fn) = scope.string_var_values.get(vname).cloned() {
                self.handle_builtin_call(&resolved_fn.to_ascii_lowercase(), &args, scope);
            } else if let Some(p) = self.expr_as_param(fc.function, scope) {
                self.push_param_constraint(&p, "type_guard:callable".to_string());
            }
        }
        if let Expression::Identifier(id) = fc.function.unparenthesized() {
            let fname = bytes_str(id.last_segment()).to_ascii_lowercase();
            self.handle_builtin_call(&fname, &args, scope);
        }

        for v in args {
            self.walk_expr(v, scope);
        }
    }

    fn handle_builtin_call(
        &mut self,
        fname: &str,
        args: &[&Expression<'arena>],
        scope: &LexicalScope,
    ) {
        match fname {
            "preg_match" | "preg_match_all" | "preg_replace" | "preg_replace_callback"
            | "preg_split" | "preg_grep" => {
                self.has_preg_call = true;
                // If pattern itself is a parameter (`preg_match($p, ...)` or `preg_match($regexp . 'u', ...)`), emit `struct_sample:/test/`
                if let Some(pat_arg) = args.first() {
                    if let Some(p) = self.expr_param_in_concat(pat_arg, scope) {
                        self.string_clues
                            .entry(p)
                            .or_default()
                            .explicit_samples
                            .push("/test/".to_string());
                        return;
                    }
                }
                let subj_idx = if matches!(fname, "preg_replace" | "preg_replace_callback") {
                    2
                } else {
                    1
                };
                if let (Some(pat_expr), Some(subj_expr)) = (args.first(), args.get(subj_idx)) {
                    if let Some(p) = self.expr_as_param(subj_expr, scope) {
                        if let Some(pat) = self.resolve_regex_pattern(pat_expr) {
                            self.push_param_constraint(&p, format!("regex:{}", pat));
                            if let Some(sample) = clinch_core::project_index::sample_from_regex(&pat)
                                .or_else(|| synthesize_simple_regex_sample(&pat))
                            {
                                self.push_param_constraint(&p, format!("valid:{}", sample));
                                self.push_param_constraint(&p, format!("eq:{}", sample));
                            }
                        }
                    }
                }
            }
            "in_array" if args.len() >= 2 => {
                if let Some(p) = self.expr_as_param(args[0], scope) {
                    for item in extract_array_scalar_values(args[1], self.class_ctx) {
                        self.push_param_constraint(&p, item);
                    }
                    if let Some(tbl) = extract_lookup_table_name(args[1]) {
                        self.push_param_constraint(&p, format!("lookup_key:{}", tbl));
                    }
                }
            }
            "array_key_exists" | "key_exists" if args.len() >= 2 => {
                if let Some(p) = self.expr_as_param(args[0], scope) {
                    if let Some(tbl) = extract_lookup_table_name(args[1]) {
                        self.push_param_constraint(&p, format!("lookup_key:{}", tbl));
                    }
                }
            }
            "str_starts_with" if args.len() >= 2 => {
                if let Some(p) = self.expr_as_param(args[0], scope) {
                    if let Some(pre) = safe_sample_fragment(args[1]) {
                        self.string_clues.entry(p).or_default().prefix = Some(pre);
                    }
                }
            }
            "str_ends_with" if args.len() >= 2 => {
                if let Some(p) = self.expr_as_param(args[0], scope) {
                    if let Some(suf) = safe_sample_fragment(args[1]) {
                        self.string_clues.entry(p).or_default().suffix = Some(suf);
                    }
                }
            }
            "str_contains" | "strpos" | "stripos" if args.len() >= 2 => {
                if let Some(p) = self.expr_as_param(args[0], scope) {
                    if let Some(needle) = safe_sample_fragment(args[1]) {
                        let clues = self.string_clues.entry(p).or_default();
                        if !clues.contains.contains(&needle) {
                            clues.contains.push(needle);
                        }
                    }
                }
            }
            "explode" if args.len() >= 2 => {
                if let Some(p) = self.expr_as_param(args[1], scope) {
                    if let Some(delim) = safe_sample_fragment(args[0]) {
                        let clues = self.string_clues.entry(p).or_default();
                        if !clues.delims.contains(&delim) {
                            clues.delims.push(delim);
                        }
                    }
                }
            }
            "strlen" | "mb_strlen" => {
                if let Some(arg0) = args.first() {
                    if let Expression::Call(Call::Function(inner)) = arg0.unparenthesized() {
                        if let Some(cb) = self.expr_as_param(inner.function, scope) {
                            self.push_param_constraint(&cb, "cb_return:string".to_string());
                        }
                    }
                }
            }
            "count" | "sizeof" => {
                if let Some(arg0) = args.first() {
                    if let Expression::Call(Call::Function(inner)) = arg0.unparenthesized() {
                        if let Some(cb) = self.expr_as_param(inner.function, scope) {
                            self.push_param_constraint(&cb, "cb_return:array".to_string());
                        }
                    }
                }
            }
            "is_string" | "is_int" | "is_integer" | "is_float" | "is_double" | "is_numeric"
            | "is_bool" | "is_array" | "is_callable" | "is_object" | "is_null" => {
                if let Some(arg0) = args.first() {
                    if let Some(p) = self.expr_as_param(arg0, scope) {
                        let tag = match fname {
                            "is_string" => "type_guard:string",
                            "is_int" | "is_integer" | "is_float" | "is_double" | "is_numeric" => {
                                "type_guard:number"
                            }
                            "is_bool" => "type_guard:boolean",
                            "is_array" => "type_guard:array",
                            "is_callable" => "type_guard:callable",
                            "is_null" => "nullable_guard",
                            _ => "type_guard:object",
                        };
                        self.push_param_constraint(&p, tag.to_string());
                    }
                }
            }
            "getenv" => {
                if let Some(arg0) = args.first() {
                    if let Some(key) = eval_php_string_literal(arg0) {
                        if is_env_like_key(&key) {
                            Self::push_unique(&mut self.out.required_env_vars, key);
                        }
                    }
                }
            }
            "defined" | "constant" => {
                if let Some(arg0) = args.first() {
                    if let Some(key) = eval_php_string_literal(arg0) {
                        if is_user_constant_name(&key) {
                            Self::push_unique(&mut self.out.required_constants, key);
                        }
                    }
                }
            }
            "call_user_func" | "call_user_func_array" => {
                if let Some(arg0) = args.first() {
                    if let Some(p) = self.expr_as_param(arg0, scope) {
                        self.push_param_constraint(&p, "type_guard:callable".to_string());
                    }
                }
            }
            "time" | "microtime" | "hrtime" | "strtotime" | "date" | "gmdate" => {
                self.push_side_effect("clock_read", "clock.now", true);
            }
            "rand" | "mt_rand" | "random_int" | "random_bytes" | "uniqid" | "shuffle"
            | "str_shuffle" => {
                self.push_side_effect("rng", "random", true);
            }
            "curl_exec" => {
                self.push_side_effect("http_call", "http.request", true);
            }
            "file_get_contents" => {
                let target = args
                    .first()
                    .and_then(|a| eval_php_string_literal(a))
                    .map(|p| format!("fs.read:{}", p))
                    .unwrap_or_else(|| "fs.read".to_string());
                self.push_side_effect("fs_read", &target, true);
            }
            "exec" | "system" | "shell_exec" | "passthru" | "proc_open" => {
                self.push_side_effect("unmockable_side_effect", "global.state", false);
            }
            "event" => {
                if let Some(arg0) = args.first() {
                    if let Some(ev) = extract_event_name(arg0, self.import_scope) {
                        Self::push_unique(&mut self.out.emitted_events, ev);
                    }
                }
            }
            _ => {}
        }
    }

    fn analyze_method_call_hint(
        &mut self,
        object: &Expression<'arena>,
        method_sel: &ClassLikeMemberSelector<'arena>,
        arg_list: &mago_syntax::cst::cst::argument::ArgumentList<'arena>,
        scope: &mut LexicalScope,
    ) {
        let method_name = match method_sel {
            ClassLikeMemberSelector::Identifier(id) => bytes_str(id.value).to_string(),
            _ => String::new(),
        };

        // Always detect event dispatch on any receiver (`$this->dispatcher->dispatch(...)`, `$bus->emit(...)`)
        if matches!(method_name.to_ascii_lowercase().as_str(), "dispatch" | "emit" | "trigger") {
            if let Some(arg0) = first_arg_expr(arg_list) {
                if let Some(ev) = extract_event_name(arg0, self.import_scope) {
                    Self::push_unique(&mut self.out.emitted_events, ev);
                }
            }
        }

        if let Some(p) = self.expr_as_param(object, scope) {
            if !method_name.is_empty() {
                if self.loop_depth > 0 {
                    Self::push_unique(&mut self.out.sequential_mock_targets, format!("{}.{}", p, method_name));
                }
                self.record_mock_hint(&p, &method_name, arg_list);
            }
        } else if let Some(prop) = extract_this_prop_direct(object) {
            self.push_prop_read(prop.clone());
            if !method_name.is_empty() {
                if let Some(ctx) = self.class_ctx {
                    let prop_l = prop.to_ascii_lowercase();
                    if let Some(ctor_p) = ctx
                        .constructor_param_names
                        .iter()
                        .find(|cp| cp.to_ascii_lowercase() == prop_l)
                        .cloned()
                    {
                        self.push_side_effect(
                            "interface_call",
                            &format!("{}.{}", ctor_p, method_name),
                            true,
                        );
                        self.record_mock_hint(&ctor_p, &method_name, arg_list);
                        if self.loop_depth > 0 {
                            Self::push_unique(
                                &mut self.out.sequential_mock_targets,
                                format!("{}.{}", ctor_p, method_name),
                            );
                        }
                    }
                }
            }
        } else if is_this_var(object) && !method_name.is_empty() {
            if let Some(ctx) = self.class_ctx {
                if ctx.all_method_names.contains(&method_name) && method_name != self.method_name {
                    let arg_params: Vec<Option<String>> = arg_list
                        .arguments
                        .iter()
                        .map(|a| {
                            let v = match a {
                                Argument::Positional(p) => p.value,
                                Argument::Named(n) => n.value,
                            };
                            self.expr_as_param(v, scope)
                        })
                        .collect();
                    for (idx, maybe_p) in arg_params.iter().enumerate() {
                        if let Some(ref p) = maybe_p {
                            self.push_param_constraint(
                                p,
                                format!("forward:{}::{}:{}", ctx.class_short, method_name, idx),
                            );
                        }
                    }
                    self.out.called_self_helpers.push((method_name.clone(), arg_params));
                }
            }
        } else {
            self.walk_expr(object, scope);
        }

        // Cross-class / instance method forwarding (`$obj->getCurrency($param)` etc.)
        if !method_name.is_empty()
            && !is_this_var(object)
            && !matches!(
                method_name.to_ascii_lowercase().as_str(),
                "tostring" | "getmessage" | "getcode" | "format" | "count"
            )
        {
            for (idx, arg) in arg_list.arguments.iter().enumerate() {
                let v = match arg {
                    Argument::Positional(p) => p.value,
                    Argument::Named(n) => n.value,
                };
                if let Some(p) = self.expr_as_param(v, scope) {
                    self.push_param_constraint(&p, format!("forward:{}:{}", method_name, idx));
                }
            }
        }

        for arg in arg_list.arguments.iter() {
            let v = match arg {
                Argument::Positional(p) => p.value,
                Argument::Named(n) => n.value,
            };
            self.walk_expr(v, scope);
        }
    }

    fn analyze_static_call(&mut self, sc: &StaticMethodCall<'arena>, scope: &mut LexicalScope) {
        if let ClassLikeMemberSelector::Identifier(id) = sc.method {
            let mname = bytes_str(id.value);
            if matches!(sc.class.unparenthesized(), Expression::Self_(_) | Expression::Static(_)) {
                if let Some(ctx) = self.class_ctx {
                    if mname != self.method_name && ctx.all_method_names.contains(mname) {
                        let mut arg_params = Vec::new();
                        for (idx, arg) in sc.argument_list.arguments.iter().enumerate() {
                            let v = match arg {
                                Argument::Positional(p) => p.value,
                                Argument::Named(n) => n.value,
                            };
                            let maybe_p = self.expr_as_param(v, scope);
                            if let Some(ref p) = maybe_p {
                                self.push_param_constraint(
                                    p,
                                    format!("forward:{}::{}:{}", ctx.class_short, mname, idx),
                                );
                            }
                            arg_params.push(maybe_p);
                        }
                        self.out.called_self_helpers.push((mname.to_string(), arg_params));
                    }
                }
            } else if let Expression::Identifier(cls_id) = sc.class.unparenthesized() {
                let short_cls = bytes_str(cls_id.last_segment());
                if !short_cls.is_empty() {
                    for (idx, arg) in sc.argument_list.arguments.iter().enumerate() {
                        let v = match arg {
                            Argument::Positional(p) => p.value,
                            Argument::Named(n) => n.value,
                        };
                        if let Some(p) = self.expr_as_param(v, scope) {
                            self.push_param_constraint(
                                &p,
                                format!("forward:{}::{}:{}", short_cls, mname, idx),
                            );
                        }
                    }
                }
            }
            if mname.eq_ignore_ascii_case("dispatch") || mname.eq_ignore_ascii_case("emit") {
                if let Some(arg0) = first_arg_expr(&sc.argument_list) {
                    if let Some(ev) = extract_event_name(arg0, self.import_scope) {
                        Self::push_unique(&mut self.out.emitted_events, ev);
                    }
                }
            }
        }
        for arg in sc.argument_list.arguments.iter() {
            let v = match arg {
                Argument::Positional(p) => p.value,
                Argument::Named(n) => n.value,
            };
            self.walk_expr(v, scope);
        }
    }

    fn finalize_string_samples(&mut self) {
        let entries: Vec<(String, StringSampleClues)> =
            std::mem::take(&mut self.string_clues).into_iter().collect();
        for (p, clues) in entries {
            for sample in clues.synthesize() {
                self.push_param_constraint(&p, format!("struct_sample:{}", sample));
            }
        }
    }

    fn push_param_constraint_limit(&mut self, param: &str, c: String, limit: usize) {
        let count = self
            .out
            .param_constraints
            .get(param)
            .map(|v| v.iter().filter(|x| x.starts_with("prop:")).count())
            .unwrap_or(0);
        if count < limit {
            self.push_param_constraint(param, c);
        }
    }

    fn expr_as_param(&self, expr: &Expression<'arena>, scope: &LexicalScope) -> Option<String> {
        match expr.unparenthesized() {
            Expression::Variable(Variable::Direct(dv)) => scope.resolve_var(bytes_str(dv.name)),
            Expression::UnaryPrefix(u) if u.operator.is_cast() => self.expr_as_param(u.operand, scope),
            _ => None,
        }
    }

    fn expr_param_in_concat(&self, expr: &Expression<'arena>, scope: &LexicalScope) -> Option<String> {
        if let Some(p) = self.expr_as_param(expr, scope) {
            return Some(p);
        }
        if let Expression::Binary(bin) = expr.unparenthesized() {
            if matches!(bin.operator, BinaryOperator::StringConcat(_)) {
                return self
                    .expr_param_in_concat(bin.lhs, scope)
                    .or_else(|| self.expr_param_in_concat(bin.rhs, scope));
            }
        }
        None
    }

    fn resolve_class_string_constant(&self, expr: &Expression<'arena>) -> Option<String> {
        let Expression::Access(Access::ClassConstant(ClassConstantAccess {
            class, constant, ..
        })) = expr.unparenthesized()
        else {
            return None;
        };
        let mago_syntax::cst::cst::class_like::member::ClassLikeConstantSelector::Identifier(cid) =
            constant
        else {
            return None;
        };
        let cname = bytes_str(cid.value);
        let ctx = self.class_ctx?;
        if matches!(class.unparenthesized(), Expression::Self_(_) | Expression::Static(_)) {
            return ctx.string_constants.get(cname).cloned();
        }
        if let Expression::Identifier(cls_id) = class.unparenthesized() {
            let short = bytes_str(cls_id.last_segment());
            if short == ctx.class_short {
                return ctx.string_constants.get(cname).cloned();
            }
        }
        None
    }

    fn resolve_regex_pattern(&self, expr: &Expression<'arena>) -> Option<String> {
        if let Some(s) = eval_php_string_literal(expr) {
            return Some(s);
        }
        if let Some(s) = self.resolve_class_string_constant(expr) {
            return Some(s);
        }
        if let Expression::Binary(bin) = expr.unparenthesized() {
            if matches!(bin.operator, BinaryOperator::StringConcat(_)) {
                let l = self.resolve_regex_pattern(bin.lhs)?;
                let r = self.resolve_regex_pattern(bin.rhs)?;
                return Some(format!("{}{}", l, r));
            }
        }
        None
    }
}

/// Analyzes property default / constructor expressions for required constants & env vars.
pub fn scan_expr_for_env_and_constants<'arena>(
    expr: &Expression<'arena>,
    req_env: &mut Vec<String>,
    req_consts: &mut Vec<String>,
) {
    match expr.unparenthesized() {
        Expression::ConstantAccess(ca) => {
            let cname = bytes_str(ca.name.value()).trim_start_matches('\\');
            if is_user_constant_name(cname) && !req_consts.contains(&cname.to_string()) {
                req_consts.push(cname.to_string());
            }
        }
        Expression::Binary(b) => {
            scan_expr_for_env_and_constants(b.lhs, req_env, req_consts);
            scan_expr_for_env_and_constants(b.rhs, req_env, req_consts);
        }
        Expression::Array(a) => {
            for el in a.elements.iter() {
                match el {
                    ArrayElement::KeyValue(kv) => {
                        scan_expr_for_env_and_constants(kv.key, req_env, req_consts);
                        scan_expr_for_env_and_constants(kv.value, req_env, req_consts);
                    }
                    ArrayElement::Value(v) => scan_expr_for_env_and_constants(v.value, req_env, req_consts),
                    ArrayElement::Variadic(v) => scan_expr_for_env_and_constants(v.value, req_env, req_consts),
                    ArrayElement::Missing(_) => {}
                }
            }
        }
        Expression::Call(Call::Function(fc)) => {
            if let Expression::Identifier(id) = fc.function.unparenthesized() {
                if bytes_str(id.last_segment()).eq_ignore_ascii_case("getenv") {
                    if let Some(arg0) = first_arg_expr(&fc.argument_list) {
                        if let Some(k) = eval_php_string_literal(arg0) {
                            if is_env_like_key(&k) && !req_env.contains(&k) {
                                req_env.push(k);
                            }
                        }
                    }
                }
            }
        }
        Expression::Conditional(c) => {
            scan_expr_for_env_and_constants(c.condition, req_env, req_consts);
            if let Some(t) = c.then {
                scan_expr_for_env_and_constants(t, req_env, req_consts);
            }
            scan_expr_for_env_and_constants(c.r#else, req_env, req_consts);
        }
        _ => {}
    }
}

/// Analyzes a method or function CST body and populates behavioral/constraint metadata.
pub fn analyze_method_body<'arena>(
    parsed: &ParsedPhp<'arena>,
    import_scope: &ImportScope,
    class_ctx: Option<&ClassAnalysisContext>,
    method_name: &str,
    stmts: &[Statement<'arena>],
    params: &[ParameterDefinition],
) -> BodyAnalysis {
    let mut scope = LexicalScope::from_params(params);
    let mut walker = BodyWalker {
        parsed,
        import_scope,
        class_ctx,
        method_name,
        out: BodyAnalysis::default(),
        string_clues: BTreeMap::new(),
        out_var_hint_indices: BTreeMap::new(),
        cond_depth: 0,
        loop_depth: 0,
        has_preg_call: false,
    };

    let m_lower = method_name.to_ascii_lowercase();
    if m_lower.contains("random")
        || m_lower.contains("uuid1")
        || m_lower.contains("uuid2")
        || m_lower.contains("uuid4")
        || m_lower.contains("uuid6")
        || m_lower.contains("uuid7")
        || m_lower.contains("fromdatetime")
        || m_lower.contains("fromrandom")
    {
        walker.push_side_effect("rng", "random", true);
    }

    walker.walk_stmts(stmts, &mut scope);
    if walker.has_preg_call {
        for p in params {
            let pt_l = p.param_type.to_ascii_lowercase();
            let pn_l = p.name.to_ascii_lowercase();
            if (pt_l.contains("string") || pt_l == "mixed")
                && (pn_l.contains("regexp")
                    || pn_l == "regex"
                    || pn_l == "pattern"
                    || pn_l == "delimiter")
            {
                walker
                    .string_clues
                    .entry(p.name.clone())
                    .or_default()
                    .explicit_samples
                    .push("/test/".to_string());
            }
        }
    }
    walker.finalize_string_samples();
    walker.out
}

/// Applies analyzed body facts + intra-class helper summaries onto `PhpMethodMetadata`.
pub fn apply_body_analysis(
    method: &mut PhpMethodMetadata,
    analysis: BodyAnalysis,
    helper_map: &BTreeMap<String, HelperSummary>,
) {
    for p in &mut method.parameters {
        if let Some(cs) = analysis.param_constraints.get(&p.name) {
            for c in cs {
                if !p.constraints.contains(c) {
                    p.constraints.push(c.clone());
                }
            }
        }
    }
    method.relational_constraints = analysis.relational_constraints;
    for se in analysis.detected_side_effects {
        if !method
            .detected_side_effects
            .iter()
            .any(|e| e.effect_type == se.effect_type && e.target == se.target)
        {
            method.detected_side_effects.push(se);
        }
    }
    for t in analysis.throws {
        if !method.throws.contains(&t) {
            method.throws.push(t);
        }
    }
    method.sequential_mock_targets = analysis.sequential_mock_targets;
    method.has_catch_block = analysis.has_catch_block;
    method.calls_exit |= analysis.calls_exit;
    method.emitted_events = analysis.emitted_events;
    method.ctor_constraints = analysis.ctor_constraints;
    method.reads_props = analysis.reads_props;
    method.writes_props = analysis.writes_props;
    method.mock_call_hints = analysis.mock_call_hints;
    if method.returned_callable_params.is_empty() {
        method.returned_callable_params = analysis.returned_callable_params;
    }
    method.required_env_vars = analysis.required_env_vars;
    method.required_constants = analysis.required_constants;

    for (helper_name, arg_params) in &analysis.called_self_helpers {
        if let Some(helper) = helper_map.get(helper_name) {
            if helper.calls_exit {
                method.calls_exit = true;
            }
            for (idx, maybe_caller_param) in arg_params.iter().enumerate() {
                if let (Some(caller_p), Some(helper_cs)) =
                    (maybe_caller_param, helper.param_constraints.get(idx))
                {
                    if let Some(pdef) = method.parameters.iter_mut().find(|p| p.name == *caller_p) {
                        for c in helper_cs {
                            if !pdef.constraints.contains(c) {
                                pdef.constraints.push(c.clone());
                            }
                        }
                    }
                }
            }
            for se in &helper.side_effects {
                if !method
                    .detected_side_effects
                    .iter()
                    .any(|e| e.effect_type == se.effect_type && e.target == se.target)
                {
                    method.detected_side_effects.push(se.clone());
                }
            }
            for t in &helper.throws {
                if !method.throws.contains(t) {
                    method.throws.push(t.clone());
                }
            }
            for env in &helper.required_env_vars {
                if !method.required_env_vars.contains(env) {
                    method.required_env_vars.push(env.clone());
                }
            }
            for c in &helper.required_constants {
                if !method.required_constants.contains(c) {
                    method.required_constants.push(c.clone());
                }
            }
        }
    }
}

fn stmt_has_direct_throw(stmt: &Statement<'_>) -> bool {
    match stmt {
        Statement::Block(b) => b.statements.iter().any(|s| {
            matches!(
                s,
                Statement::Expression(es) if matches!(es.expression.unparenthesized(), Expression::Throw(_))
            )
        }),
        Statement::Expression(es) => matches!(es.expression.unparenthesized(), Expression::Throw(_)),
        _ => false,
    }
}

fn safe_sample_fragment(expr: &Expression<'_>) -> Option<String> {
    let s = eval_php_string_literal(expr)?;
    if s.is_empty() || s.contains('\\') || s.len() > 24 {
        None
    } else {
        Some(s)
    }
}

fn is_preg_match_call(expr: &Expression<'_>) -> bool {
    if let Expression::Call(Call::Function(fc)) = expr.unparenthesized() {
        if let Expression::Identifier(id) = fc.function.unparenthesized() {
            return bytes_str(id.last_segment()).eq_ignore_ascii_case("preg_match");
        }
    }
    false
}

/// Synthesizes a minimal matching string for common PHP regex patterns like `/^urn:(?<nid>[a-z0-9]...):(?<nss>.*?)$/xi`.
fn synthesize_simple_regex_sample(pat: &str) -> Option<String> {
    let trimmed = pat.trim();
    let body = if trimmed.starts_with('/') {
        let last_slash = trimmed.rfind('/')?;
        if last_slash == 0 {
            return None;
        }
        &trimmed[1..last_slash]
    } else {
        trimmed
    };
    let s = body.trim_start_matches('^').trim_end_matches('$');
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'(' => {
                // Skip non-capturing `(?:` or named `(?<...>` prefix
                if s[i..].starts_with("(?:") {
                    i += 3;
                } else if s[i..].starts_with("(?<") {
                    if let Some(gt) = s[i + 3..].find('>') {
                        i += 4 + gt;
                    } else {
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            b')' => {
                i += 1;
                // Skip trailing quantifier on group
                if i < bytes.len() && matches!(bytes[i], b'?' | b'*' | b'+') {
                    i += 1;
                    if i < bytes.len() && bytes[i] == b'?' {
                        i += 1;
                    }
                }
            }
            b'[' => {
                if let Some(close) = s[i + 1..].find(']') {
                    let cls = &s[i + 1..i + 1 + close];
                    let ch = if cls.contains("a-z") || cls.contains("a-f") {
                        'a'
                    } else if cls.contains("A-Z") || cls.contains("A-F") {
                        'A'
                    } else if cls.contains("0-9") {
                        '0'
                    } else {
                        cls.chars().find(|c| *c != '^').unwrap_or('a')
                    };
                    i = i + 2 + close;
                    let rep = parse_quantifier(bytes, &mut i);
                    for _ in 0..rep {
                        out.push(ch);
                    }
                } else {
                    i += 1;
                }
            }
            b'.' => {
                i += 1;
                let rep = parse_quantifier(bytes, &mut i);
                if rep > 0 {
                    out.push('a');
                }
            }
            b'\\' if i + 1 < bytes.len() => {
                let next = bytes[i + 1];
                let ch = match next {
                    b'd' => '1',
                    b'w' => 'a',
                    b's' => ' ',
                    other => other as char,
                };
                i += 2;
                let rep = parse_quantifier(bytes, &mut i);
                for _ in 0..rep {
                    out.push(ch);
                }
            }
            b'|' => {
                // Take first alternative
                break;
            }
            c if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b':' | b'/' | b'.') => {
                i += 1;
                let rep = parse_quantifier(bytes, &mut i);
                for _ in 0..rep {
                    out.push(c as char);
                }
            }
            _ => {
                i += 1;
            }
        }
        if out.len() >= 24 {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn parse_quantifier(bytes: &[u8], i: &mut usize) -> usize {
    if *i >= bytes.len() {
        return 1;
    }
    match bytes[*i] {
        b'?' => {
            *i += 1;
            0
        }
        b'*' => {
            *i += 1;
            if *i < bytes.len() && bytes[*i] == b'?' {
                *i += 1;
            }
            1
        }
        b'+' => {
            *i += 1;
            if *i < bytes.len() && bytes[*i] == b'?' {
                *i += 1;
            }
            1
        }
        b'{' => {
            if let Some(close) = bytes[*i + 1..].iter().position(|b| *b == b'}') {
                let inner = std::str::from_utf8(&bytes[*i + 1..*i + 1 + close]).unwrap_or("");
                let count = inner
                    .split(',')
                    .next()
                    .and_then(|n| n.trim().parse::<usize>().ok())
                    .unwrap_or(1);
                *i = *i + 2 + close;
                count.min(4)
            } else {
                1
            }
        }
        _ => 1,
    }
}

fn extract_closure_param_defs<'arena>(
    list: &FunctionLikeParameterList<'arena>,
    scope: &ImportScope,
    parsed: &ParsedPhp<'arena>,
) -> Vec<ParameterDefinition> {
    list.parameters
        .iter()
        .map(|p| {
            let name = bytes_str(p.variable.name).trim_start_matches('$').to_string();
            let ty = p
                .hint
                .as_ref()
                .map(|h| format_hint_cst(h, scope, &parsed.names))
                .unwrap_or_else(|| "mixed".to_string());
            let mut cs = Vec::new();
            if p.is_variadic() {
                cs.push("variadic".to_string());
            }
            let default_value = p.default_value.as_ref().and_then(|dv| eval_literal_json(dv.value));
            ParameterDefinition {
                name,
                param_type: ty,
                constraints: cs,
                default_value,
            }
        })
        .collect()
}

fn is_this_var(expr: &Expression<'_>) -> bool {
    matches!(
        expr.unparenthesized(),
        Expression::Variable(Variable::Direct(dv)) if bytes_str(dv.name) == "$this"
    )
}

fn extract_this_prop_direct(expr: &Expression<'_>) -> Option<String> {
    if let Expression::Access(Access::Property(pa)) = expr.unparenthesized() {
        if is_this_var(pa.object) {
            if let ClassLikeMemberSelector::Identifier(id) = pa.property {
                return Some(bytes_str(id.value).to_string());
            }
        }
    }
    None
}

fn extract_this_prop_from_lvalue(expr: &Expression<'_>) -> Option<String> {
    match expr.unparenthesized() {
        Expression::Access(Access::Property(_)) => extract_this_prop_direct(expr),
        Expression::ArrayAccess(aa) => extract_this_prop_from_lvalue(aa.array),
        _ => None,
    }
}

fn extract_lookup_table_name(expr: &Expression<'_>) -> Option<String> {
    match expr.unparenthesized() {
        Expression::Access(Access::ClassConstant(cc)) => {
            if let mago_syntax::cst::cst::class_like::member::ClassLikeConstantSelector::Identifier(
                id,
            ) = cc.constant
            {
                Some(bytes_str(id.value).to_string())
            } else {
                None
            }
        }
        Expression::Access(Access::Property(pa)) => {
            if let ClassLikeMemberSelector::Identifier(id) = pa.property {
                Some(bytes_str(id.value).to_string())
            } else {
                None
            }
        }
        Expression::Access(Access::StaticProperty(sp)) => {
            if let Variable::Direct(ref dv) = sp.property {
                Some(bytes_str(dv.name).trim_start_matches('$').to_string())
            } else {
                None
            }
        }
        Expression::Variable(Variable::Direct(dv)) => {
            Some(bytes_str(dv.name).trim_start_matches('$').to_string())
        }
        _ => None,
    }
}

fn first_arg_expr<'a>(
    list: &'a mago_syntax::cst::cst::argument::ArgumentList<'a>,
) -> Option<&'a Expression<'a>> {
    list.arguments.first().map(|a| match a {
        Argument::Positional(p) => p.value,
        Argument::Named(n) => n.value,
    })
}

fn map_cmp_op(op: &BinaryOperator<'_>) -> Option<&'static str> {
    match op {
        BinaryOperator::Equal(_) => Some("=="),
        BinaryOperator::NotEqual(_) | BinaryOperator::AngledNotEqual(_) => Some("!="),
        BinaryOperator::Identical(_) => Some("==="),
        BinaryOperator::NotIdentical(_) => Some("!=="),
        BinaryOperator::LessThan(_) => Some("<"),
        BinaryOperator::LessThanOrEqual(_) => Some("<="),
        BinaryOperator::GreaterThan(_) => Some(">"),
        BinaryOperator::GreaterThanOrEqual(_) => Some(">="),
        _ => None,
    }
}

fn flip_cmp_op(op: &str) -> &'static str {
    match op {
        "<" => ">",
        "<=" => ">=",
        ">" => "<",
        ">=" => "<=",
        "==" => "==",
        "!=" => "!=",
        "===" => "===",
        "!==" => "!==",
        _ => "==",
    }
}

fn eval_php_preg_or_literal(expr: &Expression<'_>) -> Option<String> {
    if let Some(s) = eval_php_string_literal(expr) {
        return Some(s);
    }
    if let Expression::Conditional(cond) = expr.unparenthesized() {
        for branch in [cond.then, Some(cond.r#else)].into_iter().flatten() {
            if let Some(s) = eval_php_preg_or_literal(branch) {
                if s.to_ascii_lowercase().starts_with("preg_") {
                    return Some(s);
                }
            }
        }
    }
    None
}

fn eval_int_literal(expr: &Expression<'_>) -> Option<i64> {
    match expr.unparenthesized() {
        Expression::Literal(Literal::Integer(i)) => i.value.and_then(|u| i64::try_from(u).ok()),
        Expression::UnaryPrefix(u) if matches!(u.operator, UnaryPrefixOperator::Negation(_)) => {
            eval_int_literal(u.operand).map(|v| -v)
        }
        _ => None,
    }
}

fn eval_number_literal(expr: &Expression<'_>) -> Option<String> {
    match expr.unparenthesized() {
        Expression::Literal(Literal::Integer(i)) => i.value.map(|u| u.to_string()),
        Expression::Literal(Literal::Float(f)) => Some(f.value.into_inner().to_string()),
        Expression::UnaryPrefix(u) if matches!(u.operator, UnaryPrefixOperator::Negation(_)) => {
            eval_number_literal(u.operand).map(|s| format!("-{}", s))
        }
        _ => None,
    }
}

fn eval_literal_json(expr: &Expression<'_>) -> Option<serde_json::Value> {
    match expr.unparenthesized() {
        Expression::Literal(lit) => match lit {
            Literal::String(_) => eval_php_string_literal(expr).map(serde_json::Value::String),
            Literal::Integer(i) => i.value.and_then(|u| i64::try_from(u).ok()).map(|n| serde_json::json!(n)),
            Literal::Float(f) => f
                .value
                .into_inner()
                .is_finite()
                .then(|| serde_json::json!(f.value.into_inner())),
            Literal::True(_) => Some(serde_json::Value::Bool(true)),
            Literal::False(_) => Some(serde_json::Value::Bool(false)),
            Literal::Null(_) => Some(serde_json::Value::Null),
        },
        Expression::UnaryPrefix(u) if matches!(u.operator, UnaryPrefixOperator::Negation(_)) => {
            eval_int_literal(expr).map(|v| serde_json::json!(v))
        }
        _ => None,
    }
}

fn is_php_array_or_mixed_prop_target(param_type: Option<&String>) -> bool {
    let Some(pt) = param_type else {
        return true;
    };
    let lower = pt.trim().to_ascii_lowercase();
    lower == "array"
        || lower == "mixed"
        || lower == "iterable"
        || lower.starts_with("array<")
        || lower.starts_with("array|")
        || lower.ends_with("|array")
}

fn is_php_object_prop_target(param_type: Option<&String>) -> bool {
    let Some(pt) = param_type else {
        return true;
    };
    let lower = pt.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "mixed" | "object" | "stdclass" | "\\stdclass")
}

fn extract_array_scalar_values(
    expr: &Expression<'_>,
    class_ctx: Option<&ClassAnalysisContext>,
) -> Vec<String> {
    let elements = match expr.unparenthesized() {
        Expression::Array(a) => Some(a.elements.iter()),
        Expression::LegacyArray(a) => Some(a.elements.iter()),
        _ => None,
    };
    let Some(elems) = elements else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for el in elems {
        if let ArrayElement::Value(v) = el {
            if let Some(s) = eval_php_string_literal(v.value) {
                if !s.is_empty() {
                    out.push(format!("eq:{}", s));
                }
            } else if let Some(n) = eval_int_literal(v.value) {
                out.push(format!("branch_num:{}", n));
            } else if let Expression::Access(Access::ClassConstant(cc)) = v.value.unparenthesized() {
                if matches!(cc.class.unparenthesized(), Expression::Self_(_) | Expression::Static(_)) {
                    if let mago_syntax::cst::cst::class_like::member::ClassLikeConstantSelector::Identifier(cid) = cc.constant {
                        if let Some(ctx) = class_ctx {
                            if let Some(val) = ctx.string_constants.get(bytes_str(cid.value)) {
                                if let Ok(n) = val.parse::<i64>() {
                                    out.push(format!("branch_num:{}", n));
                                } else if !val.is_empty() {
                                    out.push(format!("eq:{}", val));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

fn extract_event_name(expr: &Expression<'_>, scope: &ImportScope) -> Option<String> {
    if let Some(s) = eval_php_string_literal(expr) {
        return Some(s);
    }
    if let Expression::Instantiation(inst) = expr.unparenthesized() {
        if let Expression::Identifier(id) = inst.class.unparenthesized() {
            return Some(crate::mago_parse::resolve_type_str(bytes_str(id.value()), scope));
        }
    }
    None
}

fn is_env_like_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 64 && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_user_constant_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 2 || bytes.len() > 64 || !bytes[0].is_ascii_uppercase() {
        return false;
    }
    if !bytes.iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_') {
        return false;
    }
    let prefixes = [
        "PHP_", "E_", "ENT_", "SORT_", "PREG_", "JSON_", "LOCK_", "FILE_", "FILTER_",
        "PATHINFO_", "DATE_", "STR_", "MB_", "CURL", "PDO", "IMAGETYPE_", "HTML_", "LC_",
        "LOG_", "M_", "INF", "NAN", "STDIN", "STDOUT", "STDERR", "DIRECTORY_SEPARATOR",
        "PATH_SEPARATOR", "SEEK_", "INI_", "ASSERT_", "UPLOAD_ERR_", "PASSWORD_",
    ];
    !prefixes.iter().any(|p| name.starts_with(p))
}
