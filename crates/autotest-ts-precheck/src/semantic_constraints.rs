use std::collections::{BTreeMap, HashMap, HashSet};

use autotest_core::{DetectedSideEffect, MockCallHint, ParameterDefinition};
use oxc_ast::ast::*;
use oxc_semantic::{Semantic, SymbolId};
use oxc_syntax::node::NodeId;
use oxc_syntax::operator::{AssignmentOperator, BinaryOperator, LogicalOperator, UnaryOperator};

use crate::metadata::eval_literal_expr;

const BUILTIN_PROPS: &[&str] = &[
    "length", "map", "filter", "forEach", "push", "pop", "slice", "splice", "reduce", "find",
    "some", "every", "includes", "indexOf", "lastIndexOf", "join", "concat", "flatMap",
    "toString", "valueOf", "hasOwnProperty", "constructor", "trim", "startsWith", "endsWith",
    "replace", "split", "toLowerCase", "toUpperCase", "charCodeAt", "charAt", "codePointAt",
    "substring", "substr", "repeat", "match", "search", "padStart", "padEnd", "at", "exec",
    "test", "call", "apply", "bind", "get", "set", "has", "delete", "keys", "values", "entries",
    "size",
];

#[derive(Clone, Debug)]
pub struct ExtractedParam {
    pub def: ParameterDefinition,
    pub symbol_id: Option<SymbolId>,
    /// For destructured object params `({ a, b })`: `(BindingSymbolId, property_name)`
    pub destructured_props: Vec<(SymbolId, String)>,
    pub is_public_prop: bool,
    pub is_private_prop: bool,
}

#[derive(Default)]
pub struct ModuleContext {
    pub regex_by_symbol: HashMap<SymbolId, (String, String)>,
    pub regex_by_name: BTreeMap<String, (String, String)>,
    pub env_by_symbol: HashMap<SymbolId, String>,
    pub top_level_env_vars: Vec<String>,
    pub non_node_global: bool,
}

#[derive(Default)]
pub struct BodyAnalysis {
    pub detected_side_effects: Vec<DetectedSideEffect>,
    pub metadata_keys: Vec<String>,
    pub throws: Vec<String>,
    pub relational_constraints: Vec<String>,
    pub sequential_mock_targets: Vec<String>,
    pub has_catch_block: bool,
    pub emitted_events: Vec<String>,
    pub ctor_constraints: BTreeMap<String, Vec<String>>,
    pub reads_props: Vec<String>,
    pub writes_props: Vec<String>,
    pub mock_call_hints: Vec<MockCallHint>,
    pub required_env_vars: Vec<String>,
    pub inferred_return_type: Option<String>,
    pub called_this_methods: Vec<String>,
}

#[derive(Default)]
struct StructTokens {
    split_delims: Vec<String>,
    search_tokens: Vec<String>,
    prefixes: Vec<String>,
    suffixes: Vec<String>,
}

#[derive(Clone)]
enum ResolvedTarget {
    Param(usize),
    DestructuredProp(usize, String),
    LengthOf(usize),
    CtorField(String),
}

pub fn collect_module_context<'a>(
    program: &Program<'a>,
    semantic: &Semantic<'a>,
    source: &str,
) -> ModuleContext {
    let mut ctx = ModuleContext::default();

    for stmt in &program.body {
        let var_decl = match stmt {
            Statement::VariableDeclaration(v) => Some(v.as_ref()),
            Statement::ExportDeclaration(e) => match &e.declaration {
                Declaration::VariableDeclaration(v) => Some(v.as_ref()),
                _ => None,
            },
            _ => None,
        };
        if let Some(v) = var_decl {
            for d in &v.declarations {
                collect_top_level_var(d, semantic, &mut ctx);
            }
        }
        // Harvest class-field regex initializers (`private static batchIdPattern = /.../`)
        let cls_opt = match stmt {
            Statement::ClassDeclaration(c) => Some(c.as_ref()),
            Statement::ExportDeclaration(e) => match &e.declaration {
                Declaration::ClassDeclaration(c) => Some(c.as_ref()),
                _ => None,
            },
            Statement::ExportDefaultDeclaration(e) => match &e.declaration {
                ExportDefaultDeclarationKind::ClassDeclaration(c) => Some(c.as_ref()),
                _ => None,
            },
            _ => None,
        };
        if let Some(cls) = cls_opt {
            for el in &cls.body.body {
                if let ClassElement::PropertyDefinition(prop) = el {
                    if let (Some(pname), Some(init)) = (prop_key_str(&prop.key), &prop.value) {
                        if let Some(rx) = extract_regex_from_expr(unwrap_expr(init)) {
                            ctx.regex_by_name.insert(pname, rx);
                        }
                    }
                }
            }
        }
        collect_stmt_top_level_env_and_globals(stmt, semantic, source, &mut ctx);
    }

    ctx
}

fn unwrap_binding_ident<'a, 'b>(pat: &'b BindingPattern<'a>) -> Option<&'b BindingIdentifier<'a>> {
    let mut cur = pat;
    while let BindingPattern::AssignmentPattern(ap) = cur {
        cur = &ap.left;
    }
    match cur {
        BindingPattern::BindingIdentifier(bi) => Some(bi),
        _ => None,
    }
}

fn collect_top_level_var<'a>(
    d: &VariableDeclarator<'a>,
    semantic: &Semantic<'a>,
    ctx: &mut ModuleContext,
) {
    let Some(init) = &d.init else {
        return;
    };

    // Destructured env: `const { A, B = 'x' } = process.env`
    if let BindingPattern::ObjectPattern(obj) = &d.id {
        if is_process_env_obj(init) {
            for p in &obj.properties {
                if let Some(k) = prop_key_str(&p.key) {
                    push_unique(&mut ctx.top_level_env_vars, k.clone());
                    if let Some(bi) = unwrap_binding_ident(&p.value) {
                        if let Some(sym) = bi.symbol_id.get() {
                            ctx.env_by_symbol.insert(sym, k);
                        }
                    }
                }
            }
            return;
        }
        // Top-level unbound `const { open } = Deno`
        if let Expression::Identifier(id) = unwrap_expr(init) {
            if matches!(id.name.as_str(), "Deno" | "Bun") && is_unbound_ref(id, semantic) {
                ctx.non_node_global = true;
            }
        }
    }

    let BindingPattern::BindingIdentifier(bi) = &d.id else {
        collect_env_expr(init, semantic, &ctx.env_by_symbol, &mut ctx.top_level_env_vars);
        return;
    };
    let name = bi.name.as_str();
    let sym_opt = bi.symbol_id.get();

    // Check top-level `Deno` / `Bun`
    let u = unwrap_expr(init);
    if is_unbound_non_node_expr(u, semantic) {
        ctx.non_node_global = true;
    }

    // Regex constant: `/.../` or `new RegExp('...')`
    if let Some((raw_pat, sample)) = extract_regex_from_expr(u) {
        if let Some(sym) = sym_opt {
            ctx.regex_by_symbol
                .insert(sym, (raw_pat.clone(), sample.clone()));
        }
        ctx.regex_by_name.insert(name.to_string(), (raw_pat, sample));
    }

    // Top-level env var binding: `const X = process.env.X` / `env("KEY")?.toLowerCase() === "true"`
    let mut visited_env = Vec::new();
    collect_env_expr(u, semantic, &ctx.env_by_symbol, &mut visited_env);
    for ev in visited_env {
        push_unique(&mut ctx.top_level_env_vars, ev);
    }
    if let Some((key, maybe_val)) = extract_env_read_or_cmp(u) {
        push_unique(&mut ctx.top_level_env_vars, key.clone());
        if let Some(val) = maybe_val {
            push_unique(&mut ctx.top_level_env_vars, format!("{}={}", key, val));
        } else if let Some(sym) = sym_opt {
            ctx.env_by_symbol.insert(sym, key);
        }
    }
}

fn collect_stmt_top_level_env_and_globals<'a>(
    stmt: &Statement<'a>,
    semantic: &Semantic<'a>,
    source: &str,
    ctx: &mut ModuleContext,
) {
    match stmt {
        Statement::ExpressionStatement(es) => {
            collect_env_expr(
                &es.expression,
                semantic,
                &ctx.env_by_symbol,
                &mut ctx.top_level_env_vars,
            );
            if has_unguarded_non_node_global(&es.expression, semantic) {
                ctx.non_node_global = true;
            }
        }
        Statement::IfStatement(ifs) => {
            collect_env_expr(
                &ifs.test,
                semantic,
                &ctx.env_by_symbol,
                &mut ctx.top_level_env_vars,
            );
            if !is_typeof_non_node_guard(&ifs.test) && has_unguarded_non_node_global(&ifs.test, semantic) {
                ctx.non_node_global = true;
            }
        }
        Statement::ExportDefaultDeclaration(ed) => {
            if let Some(expr) = ed.declaration.as_expression() {
                collect_env_expr(expr, semantic, &ctx.env_by_symbol, &mut ctx.top_level_env_vars);
            }
        }
        Statement::ExportDeclaration(ed) => {
            if let Declaration::VariableDeclaration(v) = &ed.declaration {
                for d in &v.declarations {
                    if let Some(init) = &d.init {
                        collect_env_expr(init, semantic, &ctx.env_by_symbol, &mut ctx.top_level_env_vars);
                    }
                }
            }
        }
        _ => {
            let _ = source;
        }
    }
}

fn has_unguarded_non_node_global<'a>(expr: &Expression<'a>, semantic: &Semantic<'a>) -> bool {
    match unwrap_expr(expr) {
        Expression::Identifier(id) => {
            matches!(id.name.as_str(), "Deno" | "Bun") && is_unbound_ref(id, semantic)
        }
        Expression::StaticMemberExpression(s) => has_unguarded_non_node_global(&s.object, semantic),
        Expression::ComputedMemberExpression(c) => {
            has_unguarded_non_node_global(&c.object, semantic)
        }
        Expression::CallExpression(call) => has_unguarded_non_node_global(&call.callee, semantic),
        _ => false,
    }
}

fn is_unguarded_typeof(u: &UnaryExpression<'_>) -> bool {
    u.operator == UnaryOperator::Typeof
}

fn is_typeof_non_node_guard(expr: &Expression<'_>) -> bool {
    match unwrap_expr(expr) {
        Expression::BinaryExpression(b) => {
            matches!(unwrap_expr(&b.left), Expression::UnaryExpression(u) if is_unguarded_typeof(u))
                || matches!(unwrap_expr(&b.right), Expression::UnaryExpression(u) if is_unguarded_typeof(u))
        }
        _ => false,
    }
}

fn is_unbound_non_node_expr<'a>(expr: &Expression<'a>, semantic: &Semantic<'a>) -> bool {
    has_unguarded_non_node_global(expr, semantic)
}

fn is_unbound_ref<'a>(id: &IdentifierReference<'a>, semantic: &Semantic<'a>) -> bool {
    semantic
        .scoping()
        .get_reference(id.reference_id())
        .symbol_id()
        .is_none()
}

pub fn analyze_statements_with_semantic<'a>(
    stmts: &'a [Statement<'a>],
    concise_expr: Option<&'a Expression<'a>>,
    params: &mut [ExtractedParam],
    ctor_params: &[ExtractedParam],
    ctor_prop_aliases: &HashMap<String, String>,
    semantic: &Semantic<'a>,
    module_ctx: &ModuleContext,
) -> BodyAnalysis {
    let mut tracker = AnalyzerState::new(params, ctor_params, ctor_prop_aliases, semantic, module_ctx);
    tracker.required_env_vars = module_ctx.top_level_env_vars.clone();

    // Pass 1: discover local aliases (`const x = param`, `const len = param.length`, `const r = /.../`, local objects)
    for stmt in stmts {
        tracker.prescan_stmt(stmt);
    }

    // Pass 2: walk AST with CFG reachability + condition nesting
    for stmt in stmts {
        tracker.visit_stmt(stmt, 0, false);
    }
    if let Some(expr) = concise_expr {
        tracker.visit_expr(expr, 0, false, false);
        if tracker.inferred_return_type.is_none() {
            if let Expression::NewExpression(ne) = unwrap_expr(expr) {
                if let Expression::Identifier(id) = &ne.callee {
                    tracker.inferred_return_type = Some(id.name.to_string());
                }
            }
        }
    }

    tracker.finalize(params)
}

/// Also used for constructor bodies (only extracting branch constraints onto ctor params and `this.prop = ctorParam` mappings).
pub fn analyze_constructor_body<'a>(
    stmts: &'a [Statement<'a>],
    ctor_params: &mut [ExtractedParam],
    semantic: &Semantic<'a>,
    module_ctx: &ModuleContext,
) -> HashMap<String, String> {
    let mut prop_to_ctor: HashMap<String, String> = HashMap::new();
    for cp in ctor_params.iter() {
        if (cp.is_public_prop || cp.is_private_prop) && !cp.def.name.is_empty() {
            prop_to_ctor.insert(cp.def.name.clone(), cp.def.name.clone());
        }
    }
    let ctor_sym_to_name: HashMap<SymbolId, String> = ctor_params
        .iter()
        .filter_map(|p| p.symbol_id.map(|s| (s, p.def.name.clone())))
        .collect();

    for stmt in stmts {
        if let Statement::ExpressionStatement(es) = stmt {
            if let Expression::AssignmentExpression(asgn) = unwrap_expr(&es.expression) {
                if asgn.operator == AssignmentOperator::Assign {
                    if let AssignmentTarget::StaticMemberExpression(lhs) = &asgn.left {
                        if matches!(lhs.object, Expression::ThisExpression(_)) {
                            if let Expression::Identifier(rhs_id) = unwrap_expr(&asgn.right) {
                                if let Some(sym) = semantic
                                    .scoping()
                                    .get_reference(rhs_id.reference_id())
                                    .symbol_id()
                                {
                                    if let Some(cp_name) = ctor_sym_to_name.get(&sym) {
                                        prop_to_ctor
                                            .insert(lhs.property.name.to_string(), cp_name.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut tracker =
        AnalyzerState::new(ctor_params, &[], &prop_to_ctor, semantic, module_ctx);
    for stmt in stmts {
        tracker.prescan_stmt(stmt);
    }
    for stmt in stmts {
        tracker.visit_stmt(stmt, 0, false);
    }
    let _ = tracker.finalize(ctor_params);

    prop_to_ctor
}

struct AnalyzerState<'a, 'm> {
    semantic: &'m Semantic<'a>,
    module_ctx: &'m ModuleContext,
    // Symbol -> target mapping (for formal params + local aliases)
    sym_map: HashMap<SymbolId, ResolvedTarget>,
    // Track local regex constants declared inside body
    local_regex: HashMap<SymbolId, (String, String)>,
    // Track local env aliases inside body
    local_env: HashMap<SymbolId, String>,
    // Track local object variables (`const buf = {}`) declared in body (for `mutate_arg_index`/`mutate_prop`)
    local_obj_syms: HashMap<SymbolId, u32>, // SymbolId -> decl end byte offset
    // Prop reads on local objects AFTER mock calls: `buf.loaded` -> Store property accesses by SymbolId with byte offset
    local_obj_prop_reads: HashMap<SymbolId, Vec<(u32, String)>>,

    // Constructor param metadata
    ctor_param_names: HashSet<String>,
    excluded_service_props: HashSet<String>,
    ctor_prop_aliases: HashMap<String, String>,

    // Accumulated outputs per param index
    param_constraints: Vec<Vec<String>>,
    param_types: Vec<String>,
    struct_tokens: Vec<StructTokens>,
    // Candidate rel/arith/compound
    relational_constraints: Vec<String>,
    detected_side_effects: Vec<DetectedSideEffect>,
    metadata_keys: Vec<String>,
    throws: Vec<String>,
    has_catch_block: bool,
    emitted_events: Vec<String>,
    ctor_constraints: BTreeMap<String, Vec<String>>,
    reads_props: Vec<String>,
    writes_props: Vec<String>,
    mock_calls_raw: Vec<(Option<u32>, MockCallHint, Option<(SymbolId, usize, u32)>)>,
    required_env_vars: Vec<String>,
    inferred_return_type: Option<String>,
    has_loop: bool,
    called_this_methods: Vec<String>,
}

impl<'a, 'm> AnalyzerState<'a, 'm> {
    fn new(
        params: &[ExtractedParam],
        ctor_params: &[ExtractedParam],
        ctor_prop_aliases: &HashMap<String, String>,
        semantic: &'m Semantic<'a>,
        module_ctx: &'m ModuleContext,
    ) -> Self {
        let mut sym_map = HashMap::new();
        for (idx, p) in params.iter().enumerate() {
            if let Some(sym) = p.symbol_id {
                sym_map.insert(sym, ResolvedTarget::Param(idx));
            }
            for (dsym, prop) in &p.destructured_props {
                sym_map.insert(*dsym, ResolvedTarget::DestructuredProp(idx, prop.clone()));
            }
        }

        let mut ctor_param_names = HashSet::new();
        let mut excluded_service_props = HashSet::new();
        for cp in ctor_params {
            ctor_param_names.insert(cp.def.name.clone());
            let t = cp.def.param_type.trim().to_lowercase();
            let is_prim_or_col = t.is_empty()
                || matches!(t.as_str(), "string" | "number" | "boolean" | "any" | "unknown")
                || t.ends_with("[]")
                || t.starts_with("array<")
                || t.starts_with("map<")
                || t.starts_with("set<");
            if !is_prim_or_col {
                excluded_service_props.insert(cp.def.name.clone());
            }
        }

        let param_constraints = params.iter().map(|p| p.def.constraints.clone()).collect();
        let param_types = params.iter().map(|p| p.def.param_type.clone()).collect();
        let struct_tokens = (0..params.len()).map(|_| StructTokens::default()).collect();

        Self {
            semantic,
            module_ctx,
            sym_map,
            local_regex: HashMap::new(),
            local_env: module_ctx.env_by_symbol.clone(),
            local_obj_syms: HashMap::new(),
            local_obj_prop_reads: HashMap::new(),
            ctor_param_names,
            excluded_service_props,
            ctor_prop_aliases: ctor_prop_aliases.clone(),
            param_constraints,
            param_types,
            struct_tokens,
            relational_constraints: Vec::new(),
            detected_side_effects: Vec::new(),
            metadata_keys: Vec::new(),
            throws: Vec::new(),
            has_catch_block: false,
            emitted_events: Vec::new(),
            ctor_constraints: BTreeMap::new(),
            reads_props: Vec::new(),
            writes_props: Vec::new(),
            mock_calls_raw: Vec::new(),
            required_env_vars: Vec::new(),
            inferred_return_type: None,
            has_loop: false,
            called_this_methods: Vec::new(),
        }
    }

    fn is_node_reachable(&self, node_id: NodeId) -> bool {
        let Some(cfg) = self.semantic.cfg() else {
            return true;
        };
        let bb = self.semantic.nodes().cfg_id(node_id);
        !cfg.basic_block(bb).is_unreachable()
    }

    fn push_param_constraint(&mut self, idx: usize, constraint: String) {
        if let Some(list) = self.param_constraints.get_mut(idx) {
            if !list.contains(&constraint) {
                list.push(constraint);
            }
        }
    }

    fn push_ctor_constraint(&mut self, ctor_name: &str, constraint: String) {
        let entry = self
            .ctor_constraints
            .entry(ctor_name.to_string())
            .or_default();
        if entry.len() < 8 && !entry.contains(&constraint) {
            entry.push(constraint);
        }
    }

    fn resolve_expr_target(&self, expr: &Expression<'a>) -> Option<ResolvedTarget> {
        match unwrap_expr(expr) {
            Expression::Identifier(id) => {
                let sym = self
                    .semantic
                    .scoping()
                    .get_reference(id.reference_id())
                    .symbol_id()?;
                self.sym_map.get(&sym).cloned()
            }
            Expression::StaticMemberExpression(s) => {
                if matches!(s.object, Expression::ThisExpression(_)) {
                    let pname = s.property.name.as_str();
                    if let Some(ctor_name) = self.ctor_prop_aliases.get(pname) {
                        return Some(ResolvedTarget::CtorField(ctor_name.clone()));
                    }
                    if self.ctor_param_names.contains(pname) {
                        return Some(ResolvedTarget::CtorField(pname.to_string()));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn resolve_env_key(&self, expr: &Expression<'a>) -> Option<String> {
        let u = unwrap_expr(expr);
        if let Some((k, None)) = extract_env_read_or_cmp(u) {
            return Some(k);
        }
        match u {
            Expression::Identifier(id) => {
                let sym = self
                    .semantic
                    .scoping()
                    .get_reference(id.reference_id())
                    .symbol_id()?;
                self.local_env.get(&sym).cloned()
            }
            Expression::CallExpression(call) => {
                if let Expression::StaticMemberExpression(s) = &call.callee {
                    if matches!(
                        s.property.name.as_str(),
                        "toLowerCase" | "toUpperCase" | "trim"
                    ) && call.arguments.is_empty()
                    {
                        return self.resolve_env_key(&s.object);
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn resolve_regex(&self, expr: &Expression<'a>) -> Option<(String, String)> {
        let u = unwrap_expr(expr);
        if let Some(pair) = extract_regex_from_expr(u) {
            return Some(pair);
        }
        if let Expression::Identifier(id) = u {
            if let Some(sym) = self
                .semantic
                .scoping()
                .get_reference(id.reference_id())
                .symbol_id()
            {
                return self
                    .local_regex
                    .get(&sym)
                    .or_else(|| self.module_ctx.regex_by_symbol.get(&sym))
                    .cloned();
            }
            return self
                .module_ctx
                .regex_by_name
                .get(id.name.as_str())
                .cloned();
        }
        if let Expression::StaticMemberExpression(s) = u {
            return self
                .module_ctx
                .regex_by_name
                .get(s.property.name.as_str())
                .cloned();
        }
        None
    }

    fn prescan_stmt(&mut self, stmt: &Statement<'a>) {
        match stmt {
            Statement::VariableDeclaration(v) => {
                for d in &v.declarations {
                    self.prescan_var_decl(d);
                }
            }
            Statement::BlockStatement(b) => {
                for s in &b.body {
                    self.prescan_stmt(s);
                }
            }
            Statement::IfStatement(i) => {
                self.prescan_stmt(&i.consequent);
                if let Some(alt) = &i.alternate {
                    self.prescan_stmt(alt);
                }
            }
            Statement::TryStatement(t) => {
                for s in &t.block.body {
                    self.prescan_stmt(s);
                }
                if let Some(h) = &t.handler {
                    for s in &h.body.body {
                        self.prescan_stmt(s);
                    }
                }
                if let Some(f) = &t.finalizer {
                    for s in &f.body {
                        self.prescan_stmt(s);
                    }
                }
            }
            _ => {}
        }
    }

    fn prescan_var_decl(&mut self, d: &VariableDeclarator<'a>) {
        let Some(init) = &d.init else {
            return;
        };
        let u = unwrap_expr(init);

        // `const { a, b = 1 } = param` or `const { A = 'x' } = process.env`
        if let BindingPattern::ObjectPattern(obj) = &d.id {
            if is_process_env_obj(u) {
                for p in &obj.properties {
                    if let Some(k) = prop_key_str(&p.key) {
                        push_unique(&mut self.required_env_vars, k.clone());
                        if let Some(bi) = unwrap_binding_ident(&p.value) {
                            if let Some(sym) = bi.symbol_id.get() {
                                self.local_env.insert(sym, k);
                            }
                        }
                    }
                }
                return;
            }
            if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(u) {
                for p in &obj.properties {
                    if let Some(k) = prop_key_str(&p.key) {
                        if !BUILTIN_PROPS.contains(&k.as_str()) {
                            self.push_param_constraint(idx, format!("prop:{}", k));
                        }
                        if let Some(bi) = unwrap_binding_ident(&p.value) {
                            if let Some(sym) = bi.symbol_id.get() {
                                self.sym_map
                                    .insert(sym, ResolvedTarget::DestructuredProp(idx, k));
                            }
                        }
                    }
                }
                return;
            }
        }

        let BindingPattern::BindingIdentifier(bi) = &d.id else {
            return;
        };
        let Some(sym) = bi.symbol_id.get() else {
            return;
        };

        // `const buf = {}` (for MockCallHint mutate detection)
        if matches!(u, Expression::ObjectExpression(_)) {
            self.local_obj_syms.insert(sym, d.span.end);
        }

        // `const x = param`
        if let Some(target) = self.resolve_expr_target(u) {
            self.sym_map.insert(sym, target);
            return;
        }

        // `const len = param.length`
        if let Expression::StaticMemberExpression(s) = u {
            if s.property.name == "length" {
                if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&s.object) {
                    self.sym_map.insert(sym, ResolvedTarget::LengthOf(idx));
                    return;
                }
            }
        }

        // `const re = /.../`
        if let Some(rx) = extract_regex_from_expr(u) {
            self.local_regex.insert(sym, rx);
            return;
        }

        // `const mode = process.env.MODE` / `env('MODE')`
        if let Some((key, None)) = extract_env_read_or_cmp(u) {
            self.local_env.insert(sym, key);
        }
    }

    fn visit_stmt(&mut self, stmt: &'a Statement<'a>, cond_depth: usize, in_loop: bool) {
        if !self.is_node_reachable(stmt.node_id()) {
            return;
        }
        match stmt {
            Statement::BlockStatement(b) => {
                for s in &b.body {
                    self.visit_stmt(s, cond_depth, in_loop);
                }
            }
            Statement::ExpressionStatement(es) => {
                self.visit_expr(&es.expression, cond_depth, in_loop, false);
            }
            Statement::VariableDeclaration(v) => {
                for d in &v.declarations {
                    if let Some(init) = &d.init {
                        self.visit_expr(init, cond_depth, in_loop, false);
                    }
                }
            }
            Statement::ReturnStatement(r) => {
                if let Some(arg) = &r.argument {
                    self.visit_expr(arg, cond_depth, in_loop, false);
                    if self.inferred_return_type.is_none() {
                        if let Expression::NewExpression(ne) = unwrap_expr(arg) {
                            if let Expression::Identifier(id) = &ne.callee {
                                self.inferred_return_type = Some(id.name.to_string());
                            }
                        }
                    }
                }
            }
            Statement::ThrowStatement(t) => {
                self.visit_expr(&t.argument, cond_depth, in_loop, false);
                if let Expression::NewExpression(ne) = unwrap_expr(&t.argument) {
                    if let Expression::Identifier(id) = &ne.callee {
                        push_unique(&mut self.throws, id.name.to_string());
                    }
                }
            }
            Statement::IfStatement(i) => {
                self.visit_expr(&i.test, cond_depth, in_loop, true);
                let throws_in_consequent = block_or_stmt_throws(&i.consequent);
                if !throws_in_consequent {
                    self.collect_struct_tokens_from_expr(&i.test, false);
                }
                self.visit_stmt(&i.consequent, cond_depth + 1, in_loop);
                if let Some(alt) = &i.alternate {
                    self.visit_stmt(alt, cond_depth + 1, in_loop);
                }
            }
            Statement::SwitchStatement(sw) => {
                self.visit_expr(&sw.discriminant, cond_depth, in_loop, true);
                if let Some(target) = self.resolve_expr_target(&sw.discriminant) {
                    for case in &sw.cases {
                        if let Some(test) = &case.test {
                            if let Some(serde_json::Value::String(s)) = eval_literal_expr(test) {
                                if !s.is_empty() && s.len() <= 32 {
                                    self.emit_eq_target(&target, &s);
                                }
                            }
                        }
                    }
                }
                for case in &sw.cases {
                    for s in &case.consequent {
                        self.visit_stmt(s, cond_depth + 1, in_loop);
                    }
                }
            }
            Statement::ForStatement(f) => {
                self.has_loop = true;
                if let Some(init) = &f.init {
                    match init {
                        ForStatementInit::VariableDeclaration(v) => {
                            for d in &v.declarations {
                                if let Some(e) = &d.init {
                                    self.visit_expr(e, cond_depth, in_loop, false);
                                }
                            }
                        }
                        _ => {
                            if let Some(e) = init.as_expression() {
                                self.visit_expr(e, cond_depth, in_loop, false);
                            }
                        }
                    }
                }
                if let Some(test) = &f.test {
                    self.visit_expr(test, cond_depth, in_loop, true);
                    // `< param.length` loop_iter
                    if let Expression::BinaryExpression(b) = unwrap_expr(test) {
                        if matches!(
                            b.operator,
                            BinaryOperator::LessThan | BinaryOperator::LessEqualThan
                        ) {
                            if let Expression::StaticMemberExpression(s) = unwrap_expr(&b.right) {
                                if s.property.name == "length" {
                                    if let Some(ResolvedTarget::Param(idx)) =
                                        self.resolve_expr_target(&s.object)
                                    {
                                        self.push_param_constraint(idx, "loop_iter".to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(upd) = &f.update {
                    self.visit_expr(upd, cond_depth + 1, true, false);
                }
                self.visit_stmt(&f.body, cond_depth + 1, true);
            }
            Statement::ForOfStatement(fo) => {
                self.has_loop = true;
                self.visit_expr(&fo.right, cond_depth, in_loop, false);
                if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&fo.right) {
                    self.push_param_constraint(idx, "loop_iter".to_string());
                } else if let Expression::CallExpression(c) = unwrap_expr(&fo.right) {
                    if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&c.callee) {
                        self.push_param_constraint(idx, "cb_return:array".to_string());
                    }
                }
                self.visit_stmt(&fo.body, cond_depth + 1, true);
            }
            Statement::ForInStatement(fi) => {
                self.has_loop = true;
                self.visit_expr(&fi.right, cond_depth, in_loop, false);
                self.visit_stmt(&fi.body, cond_depth + 1, true);
            }
            Statement::WhileStatement(w) => {
                self.has_loop = true;
                self.visit_expr(&w.test, cond_depth, in_loop, true);
                self.visit_stmt(&w.body, cond_depth + 1, true);
            }
            Statement::DoWhileStatement(d) => {
                self.has_loop = true;
                self.visit_stmt(&d.body, cond_depth + 1, true);
                self.visit_expr(&d.test, cond_depth + 1, true, true);
            }
            Statement::TryStatement(t) => {
                if t.handler.is_some() {
                    self.has_catch_block = true;
                }
                for s in &t.block.body {
                    self.visit_stmt(s, cond_depth, in_loop);
                }
                if let Some(h) = &t.handler {
                    for s in &h.body.body {
                        self.visit_stmt(s, cond_depth + 1, in_loop);
                    }
                }
                if let Some(f) = &t.finalizer {
                    for s in &f.body {
                        self.visit_stmt(s, cond_depth, in_loop);
                    }
                }
            }
            Statement::LabeledStatement(l) => self.visit_stmt(&l.body, cond_depth, in_loop),
            _ => {}
        }
    }

    fn visit_expr(
        &mut self,
        expr: &'a Expression<'a>,
        cond_depth: usize,
        in_loop: bool,
        in_branch_cond: bool,
    ) {
        match expr {
            Expression::ParenthesizedExpression(p) => {
                self.visit_expr(&p.expression, cond_depth, in_loop, in_branch_cond)
            }
            Expression::TSAsExpression(a) => {
                self.visit_expr(&a.expression, cond_depth, in_loop, in_branch_cond)
            }
            Expression::TSSatisfiesExpression(s) => {
                self.visit_expr(&s.expression, cond_depth, in_loop, in_branch_cond)
            }
            Expression::TSNonNullExpression(n) => {
                self.visit_expr(&n.expression, cond_depth, in_loop, in_branch_cond)
            }
            Expression::TSTypeAssertion(t) => {
                self.visit_expr(&t.expression, cond_depth, in_loop, in_branch_cond)
            }
            Expression::AwaitExpression(a) => {
                self.visit_expr(&a.argument, cond_depth, in_loop, in_branch_cond)
            }
            Expression::ChainExpression(ch) => {
                self.visit_chain_elem(&ch.expression, cond_depth, in_loop, in_branch_cond);
            }
            Expression::SequenceExpression(seq) => {
                for e in &seq.expressions {
                    self.visit_expr(e, cond_depth, in_loop, in_branch_cond);
                }
            }
            Expression::ArrayExpression(arr) => {
                for elem in &arr.elements {
                    if let Some(e) = elem.as_expression() {
                        self.visit_expr(e, cond_depth, in_loop, false);
                    }
                }
            }
            Expression::ObjectExpression(obj) => {
                for prop in &obj.properties {
                    match prop {
                        ObjectPropertyKind::ObjectProperty(p) => {
                            self.visit_expr(&p.value, cond_depth, in_loop, false);
                        }
                        ObjectPropertyKind::SpreadProperty(sp) => {
                            self.visit_expr(&sp.argument, cond_depth, in_loop, false);
                        }
                    }
                }
            }
            Expression::ConditionalExpression(cond) => {
                self.visit_expr(&cond.test, cond_depth, in_loop, true);
                self.visit_expr(&cond.consequent, cond_depth + 1, in_loop, false);
                self.visit_expr(&cond.alternate, cond_depth + 1, in_loop, false);
            }
            Expression::LogicalExpression(l) => {
                let left_guard = in_branch_cond
                    && !(l.operator == LogicalOperator::And
                        && self
                            .resolve_param_prop(&l.left)
                            .is_some_and(|(idx, f)| self.expr_compares_param_prop(&l.right, idx, &f)));
                self.visit_expr(&l.left, cond_depth, in_loop, left_guard);
                self.visit_expr(&l.right, cond_depth + 1, in_loop, in_branch_cond);
                if matches!(l.operator, LogicalOperator::Coalesce | LogicalOperator::Or) {
                    if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&l.left) {
                        if l.operator == LogicalOperator::Coalesce {
                            self.push_param_constraint(idx, "nullable_guard".to_string());
                        }
                    } else if let Some((idx, field)) = self.resolve_param_prop(&l.left) {
                        if !BUILTIN_PROPS.contains(&field.as_str()) {
                            self.push_param_constraint(idx, format!("prop_nullish:{}", field));
                        }
                    }
                }
            }
            Expression::UnaryExpression(u) => {
                self.visit_expr(&u.argument, cond_depth, in_loop, false);
                match u.operator {
                    UnaryOperator::LogicalNot => {
                        if let Some(ResolvedTarget::Param(idx)) =
                            self.resolve_expr_target(&u.argument)
                        {
                            self.push_param_constraint(idx, "nullable_guard".to_string());
                        }
                    }
                    UnaryOperator::Delete => {
                        if let Some(prop) = extract_this_prop(&u.argument) {
                            if !self.excluded_service_props.contains(&prop) {
                                push_unique_limit(&mut self.writes_props, prop, 8);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Expression::UpdateExpression(up) => {
                if let SimpleAssignmentTarget::StaticMemberExpression(s) = &up.argument {
                    if matches!(s.object, Expression::ThisExpression(_)) {
                        let prop = s.property.name.to_string();
                        if !self.excluded_service_props.contains(&prop) {
                            push_unique_limit(&mut self.writes_props, prop, 8);
                        }
                    }
                }
            }
            Expression::AssignmentExpression(asgn) => {
                self.visit_expr(&asgn.right, cond_depth, in_loop, false);
                match &asgn.left {
                    AssignmentTarget::StaticMemberExpression(s) => {
                        if matches!(s.object, Expression::ThisExpression(_)) {
                            let prop = s.property.name.to_string();
                            if !self.excluded_service_props.contains(&prop) {
                                push_unique_limit(&mut self.writes_props, prop, 8);
                            }
                        } else {
                            self.visit_expr(&s.object, cond_depth, in_loop, false);
                        }
                    }
                    AssignmentTarget::ComputedMemberExpression(c) => {
                        if matches!(c.object, Expression::ThisExpression(_)) {
                            // `this.x[k] = ...`? handled below via recursion on `c.object`
                        } else if let Expression::StaticMemberExpression(s) = &c.object {
                            if matches!(s.object, Expression::ThisExpression(_)) {
                                let prop = s.property.name.to_string();
                                if !self.excluded_service_props.contains(&prop) {
                                    push_unique_limit(&mut self.writes_props, prop, 8);
                                }
                            }
                        }
                        self.visit_expr(&c.object, cond_depth, in_loop, false);
                        self.visit_expr(&c.expression, cond_depth, in_loop, false);
                    }
                    _ => {}
                }
            }
            Expression::BinaryExpression(b) => {
                self.visit_binary_expr(b, cond_depth, in_loop);
            }
            Expression::CallExpression(call) => {
                self.visit_call_expr(call, cond_depth, in_loop, in_branch_cond);
            }
            Expression::NewExpression(ne) => {
                self.visit_new_expr(ne, cond_depth, in_loop);
            }
            Expression::StaticMemberExpression(s) => {
                self.visit_static_member(s, cond_depth, in_loop, in_branch_cond, false);
            }
            Expression::ComputedMemberExpression(c) => {
                self.visit_computed_member(c, cond_depth, in_loop);
            }
            Expression::ArrowFunctionExpression(arrow) => {
                let saved_ret = self.inferred_return_type.clone();
                let saved_throws = self.throws.clone();
                match &arrow.body {
                    ArrowFunctionBody::FunctionBody(fb) => {
                        for s in &fb.statements {
                            self.visit_stmt(s, cond_depth + 1, in_loop);
                        }
                    }
                    _ => {
                        if let Some(e) = arrow.get_expression() {
                            self.visit_expr(e, cond_depth + 1, in_loop, false);
                        }
                    }
                }
                self.inferred_return_type = saved_ret;
                self.throws = saved_throws;
            }
            Expression::TemplateLiteral(tl) => {
                for e in &tl.expressions {
                    self.visit_expr(e, cond_depth, in_loop, false);
                }
            }
            Expression::TaggedTemplateExpression(tt) => {
                self.visit_expr(&tt.tag, cond_depth, in_loop, false);
                for e in &tt.quasi.expressions {
                    self.visit_expr(e, cond_depth, in_loop, false);
                }
            }
            Expression::FunctionExpression(f) => {
                let saved_ret = self.inferred_return_type.clone();
                let saved_throws = self.throws.clone();
                let saved_reads = self.reads_props.clone();
                let saved_writes = self.writes_props.clone();
                if let Some(fb) = &f.body {
                    for s in &fb.statements {
                        self.visit_stmt(s, cond_depth + 1, in_loop);
                    }
                }
                self.inferred_return_type = saved_ret;
                self.throws = saved_throws;
                self.reads_props = saved_reads;
                self.writes_props = saved_writes;
            }
            _ => {}
        }

        if in_branch_cond {
            self.check_truthy_prop_guard(expr, false);
        }
    }

    fn visit_chain_elem(
        &mut self,
        ce: &'a ChainElement<'a>,
        cond_depth: usize,
        in_loop: bool,
        in_branch_cond: bool,
    ) {
        match ce {
            ChainElement::CallExpression(c) => {
                self.visit_call_expr(c, cond_depth, in_loop, in_branch_cond);
            }
            ChainElement::TSNonNullExpression(n) => {
                self.visit_expr(&n.expression, cond_depth, in_loop, in_branch_cond);
            }
            ChainElement::StaticMemberExpression(s) => {
                self.visit_static_member(s, cond_depth, in_loop, in_branch_cond, false);
            }
            ChainElement::ComputedMemberExpression(c) => {
                self.visit_computed_member(c, cond_depth, in_loop);
            }
            ChainElement::PrivateFieldExpression(p) => {
                self.visit_expr(&p.object, cond_depth, in_loop, false);
            }
        }
    }

    fn visit_static_member(
        &mut self,
        s: &'a StaticMemberExpression<'a>,
        cond_depth: usize,
        in_loop: bool,
        in_branch_cond: bool,
        is_callee: bool,
    ) {
        let field = s.property.name.as_str();

        // `process.env.X` / `import.meta.env.X`
        if let Some((k, None)) = extract_env_read_or_cmp_member(s) {
            push_unique(&mut self.required_env_vars, k);
        }

        // `this.prop` read (when not a method call `this.prop(...)`)
        if !is_callee && matches!(s.object, Expression::ThisExpression(_)) {
            let prop = field.to_string();
            if !self.excluded_service_props.contains(&prop) {
                push_unique_limit(&mut self.reads_props, prop, 8);
            }
        }

        // Local object property read (`buf.loaded` for MockCallHint mutate detection)
        if !is_callee {
            if let Expression::Identifier(id) = unwrap_expr(&s.object) {
                if let Some(sym) = self
                    .semantic
                    .scoping()
                    .get_reference(id.reference_id())
                    .symbol_id()
                {
                    if self.local_obj_syms.contains_key(&sym) {
                        self.local_obj_prop_reads
                            .entry(sym)
                            .or_default()
                            .push((s.span.start, field.to_string()));
                    }
                }
            }
        }

        // Object property access constraint `prop:field` (skip method calls & builtin props!)
        if !is_callee && !BUILTIN_PROPS.contains(&field) {
            if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&s.object) {
                if !is_primitive_param_type(&self.param_types[idx]) {
                    let count = self.param_constraints[idx]
                        .iter()
                        .filter(|c| c.starts_with("prop:"))
                        .count();
                    if count < 8 {
                        self.push_param_constraint(idx, format!("prop:{}", field));
                    }
                }
            } else if let Some(ResolvedTarget::DestructuredProp(idx, outer)) =
                self.resolve_expr_target(&s.object)
            {
                if !is_primitive_param_type(&self.param_types[idx]) {
                    let count = self.param_constraints[idx]
                        .iter()
                        .filter(|c| c.starts_with("prop:"))
                        .count();
                    if count < 8 {
                        self.push_param_constraint(idx, format!("prop:{}", outer));
                    }
                }
            }
        }

        // Handle chain element inside optional chaining `a?.b.c`
        self.visit_expr(&s.object, cond_depth, in_loop, in_branch_cond && is_callee);
    }

    fn visit_computed_member(
        &mut self,
        c: &'a ComputedMemberExpression<'a>,
        cond_depth: usize,
        in_loop: bool,
    ) {
        // `TABLE[param]` and `this.table[param]`
        match unwrap_expr(&c.object) {
            Expression::Identifier(tbl) => {
                let tn = tbl.name.as_str();
                if !matches!(tn, "this" | "Object" | "Array" | "Reflect" | "Math" | "JSON") {
                    if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&c.expression) {
                        self.push_param_constraint(idx, format!("lookup_key:{}", tn));
                    }
                }
            }
            Expression::StaticMemberExpression(s) if matches!(s.object, Expression::ThisExpression(_)) => {
                let tn = s.property.name.as_str();
                if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&c.expression) {
                    self.push_param_constraint(idx, format!("lookup_key:{}", tn));
                }
            }
            _ => {}
        }
        // `process.env['KEY']`
        if is_process_env_obj(&c.object) {
            if let Some(serde_json::Value::String(k)) = eval_literal_expr(&c.expression) {
                if !k.is_empty() {
                    push_unique(&mut self.required_env_vars, k);
                }
            }
        }
        self.visit_expr(&c.object, cond_depth, in_loop, false);
        self.visit_expr(&c.expression, cond_depth, in_loop, false);
    }

    fn visit_binary_expr(&mut self, b: &'a BinaryExpression<'a>, cond_depth: usize, in_loop: bool) {
        self.visit_expr(&b.left, cond_depth, in_loop, false);
        self.visit_expr(&b.right, cond_depth, in_loop, false);

        // Env literal equality: `mode === 'strict'` or `process.env.MODE === 'strict'`
        if matches!(
            b.operator,
            BinaryOperator::Equality
                | BinaryOperator::StrictEquality
                | BinaryOperator::Inequality
                | BinaryOperator::StrictInequality
        ) {
            if let Some(k) = self.resolve_env_key(&b.left) {
                if let Some(serde_json::Value::String(v)) = eval_literal_expr(&b.right) {
                    if !v.is_empty() && v.len() <= 64 {
                        push_unique(&mut self.required_env_vars, format!("{}={}", k, v));
                    }
                }
            } else if let Some(k) = self.resolve_env_key(&b.right) {
                if let Some(serde_json::Value::String(v)) = eval_literal_expr(&b.left) {
                    if !v.is_empty() && v.len() <= 64 {
                        push_unique(&mut self.required_env_vars, format!("{}={}", k, v));
                    }
                }
            }
        }

        // `typeof param === 'function'`
        if matches!(
            b.operator,
            BinaryOperator::Equality
                | BinaryOperator::StrictEquality
                | BinaryOperator::Inequality
                | BinaryOperator::StrictInequality
        ) {
            if self.try_handle_typeof_cmp(&b.left, &b.right)
                || self.try_handle_typeof_cmp(&b.right, &b.left)
            {
                return;
            }
        }

        // `param instanceof Cls`
        if b.operator == BinaryOperator::Instanceof {
            if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&b.left) {
                if let Expression::Identifier(cls) = unwrap_expr(&b.right) {
                    self.push_param_constraint(idx, format!("instanceof:{}", cls.name.as_str()));
                }
            }
            return;
        }

        // `param in TABLE`
        if b.operator == BinaryOperator::In {
            if let Expression::Identifier(tbl) = unwrap_expr(&b.right) {
                let tn = tbl.name.as_str();
                if !matches!(tn, "this" | "Object" | "Array" | "Reflect" | "Math" | "JSON") {
                    if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&b.left) {
                        self.push_param_constraint(idx, format!("lookup_key:{}", tn));
                    }
                }
            }
            return;
        }

        // Comparison operators
        if let Some(norm_op) = norm_cmp_op(b.operator) {
            // `param.length === N` / `len_alias === N`
            self.try_len_cmp(&b.left, &b.right, b.operator);
            self.try_len_cmp(&b.right, &b.left, b.operator);

            // `param == null` / `param === undefined`
            if matches!(
                b.operator,
                BinaryOperator::Equality
                    | BinaryOperator::Inequality
                    | BinaryOperator::StrictEquality
                    | BinaryOperator::StrictInequality
            ) {
                if is_null_or_undefined(&b.right) {
                    if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&b.left) {
                        self.push_param_constraint(idx, "nullable_guard".to_string());
                    }
                } else if is_null_or_undefined(&b.left) {
                    if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&b.right) {
                        self.push_param_constraint(idx, "nullable_guard".to_string());
                    }
                }
            }

            // `param?.field === true|false`
            if matches!(
                b.operator,
                BinaryOperator::StrictEquality | BinaryOperator::Equality
            ) {
                if let Some((idx, field)) = self.resolve_param_prop(&b.left) {
                    if let Some(serde_json::Value::Bool(bv)) = eval_literal_expr(&b.right) {
                        if !is_primitive_param_type(&self.param_types[idx]) {
                            self.push_param_constraint(idx, format!("prop_bool:{}:{}", field, bv));
                        }
                    }
                }
            }

            // Callback numeric return inference: `cb(...) + 1` or `cb(...) === 0` or `cb(...) < 5`
            if let Some(cb_idx) = self.resolve_direct_param_call(&b.left) {
                self.maybe_push_inferred_cb(cb_idx, "number");
            } else if let Some(cb_idx) = self.resolve_direct_param_call(&b.right) {
                self.maybe_push_inferred_cb(cb_idx, "number");
            }

            // Numeric literal comparisons: `param < N` or `N > param`
            if let Some(num_str) = extract_number_str(&b.right) {
                if let Some(target) = self.resolve_expr_target(&b.left) {
                    self.emit_numeric_cmp(&target, norm_op, &num_str);
                }
            } else if let Some(num_str) = extract_number_str(&b.left) {
                if let Some(target) = self.resolve_expr_target(&b.right) {
                    self.emit_numeric_cmp(&target, flip_cmp_op(norm_op), &num_str);
                }
            }

            // String literal comparisons: `param === 'lit'`
            if matches!(
                b.operator,
                BinaryOperator::Equality
                    | BinaryOperator::StrictEquality
                    | BinaryOperator::Inequality
                    | BinaryOperator::StrictInequality
            ) {
                if let Some(serde_json::Value::String(s)) = eval_literal_expr(&b.right) {
                    if !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_alphanumeric() || "_./:-".contains(c)) {
                        if let Some(target) = self.resolve_expr_target(&b.left) {
                            self.emit_eq_target(&target, &s);
                        }
                    }
                } else if let Some(serde_json::Value::String(s)) = eval_literal_expr(&b.left) {
                    if !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_alphanumeric() || "_./:-".contains(c)) {
                        if let Some(target) = self.resolve_expr_target(&b.right) {
                            self.emit_eq_target(&target, &s);
                        }
                    }
                }
            }
        } else if matches!(
            b.operator,
            BinaryOperator::Addition
                | BinaryOperator::Subtraction
                | BinaryOperator::Multiplication
                | BinaryOperator::Division
        ) {
            if let Some(cb_idx) = self.resolve_direct_param_call(&b.left) {
                self.maybe_push_inferred_cb(cb_idx, "number");
            }
            if let Some(cb_idx) = self.resolve_direct_param_call(&b.right) {
                self.maybe_push_inferred_cb(cb_idx, "number");
            }
        }
    }

    fn visit_call_expr(
        &mut self,
        call: &'a CallExpression<'a>,
        cond_depth: usize,
        in_loop: bool,
        in_branch_cond: bool,
    ) {
        // First visit arguments
        for arg in &call.arguments {
            if let Some(e) = arg.as_expression() {
                self.visit_expr(e, cond_depth, in_loop, false);
            } else if let Argument::SpreadElement(sp) = arg {
                self.visit_expr(&sp.argument, cond_depth, in_loop, false);
            }
        }

        // Direct callee check
        let callee_expr = unwrap_expr(&call.callee);

        // Side-effect / env / regex / builtin calls
        match callee_expr {
            Expression::Identifier(id) => {
                let name = id.name.as_str();
                match name {
                    "eval" => push_unmockable(&mut self.detected_side_effects, "eval"),
                    "fetch" => push_mockable(&mut self.detected_side_effects, "http_call", "fetch"),
                    "readFileSync" => {
                        self.push_fs_read(call.arguments.first().and_then(|a| a.as_expression()));
                    }
                    "isNaN" => {
                        if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                            if let Some(ResolvedTarget::Param(idx)) =
                                self.resolve_expr_target(unwrap_coalesce_lhs(arg))
                            {
                                self.push_param_constraint(idx, "check_nan".to_string());
                            }
                        }
                    }
                    "env" | "getEnv" => {
                        if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                            if let Some(serde_json::Value::String(k)) = eval_literal_expr(arg) {
                                push_unique(&mut self.required_env_vars, k);
                            }
                        }
                    }
                    "dispatchEvent" => {
                        if let Some(Expression::NewExpression(ne)) =
                            call.arguments.first().and_then(|a| a.as_expression())
                        {
                            if let Expression::Identifier(cname) = unwrap_expr(&ne.callee) {
                                if matches!(cname.name.as_str(), "Event" | "CustomEvent") {
                                    if let Some(serde_json::Value::String(ev)) = ne
                                        .arguments
                                        .first()
                                        .and_then(|a| a.as_expression())
                                        .and_then(eval_literal_expr)
                                    {
                                        push_unique_limit(&mut self.emitted_events, ev, 4);
                                    }
                                }
                            }
                        }
                    }
                    "getRandomValues" | "randomFillSync" | "randomBytes" | "randomUUID"
                    | "randomStringGenerator" | "createContextId" | "fillRandom" | "getRandom"
                    | "uuid" => {
                        push_rng(&mut self.detected_side_effects);
                    }
                    _ => {}
                }

                // Parser table helpers like `parse(param, [regexConst, ...])`
                if name == "parse" && call.arguments.len() >= 2 {
                    if let (Some(a0), Some(a1)) = (
                        call.arguments[0].as_expression(),
                        call.arguments[1].as_expression(),
                    ) {
                        if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(a0) {
                            if let Expression::ArrayExpression(arr) = unwrap_expr(a1) {
                                for elem in &arr.elements {
                                    if let Some(e) = elem.as_expression() {
                                        if let Some((raw_pat, sample)) = self.resolve_regex(e) {
                                            self.emit_regex_constraint(idx, &raw_pat, &sample);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Inter-procedural forwarding
                if !matches!(
                    name,
                    "if" | "while"
                        | "for"
                        | "switch"
                        | "catch"
                        | "return"
                        | "typeof"
                        | "Array"
                        | "Object"
                        | "String"
                        | "Number"
                        | "Boolean"
                        | "isNaN"
                        | "parseInt"
                        | "parseFloat"
                ) {
                    for (arg_idx, arg) in call.arguments.iter().enumerate() {
                        if let Some(e) = arg.as_expression() {
                            if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(e) {
                                self.push_param_constraint(
                                    idx,
                                    format!("forward:{}:{}", name, arg_idx),
                                );
                            }
                        }
                    }
                }
            }
            Expression::StaticMemberExpression(s) => {
                // Visit object (marking `is_callee = true` so `param.foo()` is NOT treated as `prop:foo`!)
                self.visit_static_member(s, cond_depth, in_loop, false, true);

                let meth = s.property.name.as_str();
                self.handle_member_call(s, meth, call, cond_depth, in_branch_cond);
            }
            Expression::ComputedMemberExpression(c) => {
                self.visit_computed_member(c, cond_depth, in_loop);
            }
            _ => {
                self.visit_expr(callee_expr, cond_depth, in_loop, false);
            }
        }
    }

    fn handle_member_call(
        &mut self,
        s: &StaticMemberExpression<'a>,
        meth: &str,
        call: &CallExpression<'a>,
        cond_depth: usize,
        in_branch_cond: bool,
    ) {
        let obj = unwrap_expr(&s.object);

        // Check `process.exit` / `process.abort`
        if let Expression::Identifier(id) = obj {
            let oname = id.name.as_str();
            if oname == "process" && matches!(meth, "exit" | "abort") {
                push_unmockable(&mut self.detected_side_effects, "process.exit");
                return;
            }
            if oname == "Array" && meth == "isArray" {
                if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                    if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(arg) {
                        self.push_param_constraint(idx, "type_guard:array".to_string());
                    } else if let Some((idx, field)) = self.resolve_param_prop(arg) {
                        if !is_primitive_param_type(&self.param_types[idx]) {
                            self.push_param_constraint(idx, format!("prop_arr:{}", field));
                        }
                    }
                }
                return;
            }
            if oname == "Number" && meth == "isNaN" {
                if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                    if let Some(ResolvedTarget::Param(idx)) =
                        self.resolve_expr_target(unwrap_coalesce_lhs(arg))
                    {
                        self.push_param_constraint(idx, "check_nan".to_string());
                    }
                }
                return;
            }
            if oname == "Math" && meth == "random" {
                push_rng(&mut self.detected_side_effects);
                return;
            }
            if oname == "Date" && meth == "now" {
                push_mockable(&mut self.detected_side_effects, "clock_read", "clock.now");
                return;
            }
            if oname == "ContextIdFactory" && matches!(meth, "create" | "getByRequest") {
                push_rng(&mut self.detected_side_effects);
            }
            if oname == "Promise" && meth == "reject" {
                if let Some(Expression::NewExpression(ne)) =
                    call.arguments.first().and_then(|a| a.as_expression())
                {
                    if let Expression::Identifier(err_id) = unwrap_expr(&ne.callee) {
                        push_unique(&mut self.throws, err_id.name.to_string());
                    }
                }
            }
            if oname == "fs"
                && matches!(meth, "writeFileSync" | "unlinkSync" | "rmSync")
            {
                push_unmockable(&mut self.detected_side_effects, "fs.sync");
            }
            if oname == "fs" && matches!(meth, "readFileSync" | "readFile" | "existsSync") {
                self.push_fs_read(call.arguments.first().and_then(|a| a.as_expression()));
            }
            if matches!(oname, "http" | "https" | "net") && meth == "createServer" {
                push_unmockable(&mut self.detected_side_effects, "net.listen");
            }
            if oname == "server" && meth == "close" {
                push_unmockable(&mut self.detected_side_effects, "net.listen");
            }
            if oname == "Reflect" && matches!(meth, "getMetadata" | "getOwnMetadata") {
                if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                    self.record_metadata_key(arg);
                }
            }
        }

        // `fs.promises.readFile(...)`
        if let Expression::StaticMemberExpression(inner_s) = obj {
            if let Expression::Identifier(id) = unwrap_expr(&inner_s.object) {
                if id.name == "fs" && inner_s.property.name == "promises" && meth == "readFile" {
                    self.push_fs_read(call.arguments.first().and_then(|a| a.as_expression()));
                }
            }
        }

        // `reflector.get*`
        if matches!(
            meth,
            "get" | "getAll" | "getAllAndMerge" | "getAllAndOverride"
        ) {
            if let Expression::Identifier(id) = obj {
                if id.name == "reflector" {
                    if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                        self.record_metadata_key(arg);
                    }
                }
            } else if let Expression::StaticMemberExpression(s_obj) = obj {
                if s_obj.property.name == "reflector" {
                    if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                        self.record_metadata_key(arg);
                    }
                }
            }
        }

        // `listen(...)`, `createIOServer(...)`, RNG member calls, `connect()` on broker clients, `toLocaleString()`, `emit(...)`
        if matches!(meth, "listen" | "createIOServer") {
            push_unmockable(&mut self.detected_side_effects, "net.listen");
        }
        if matches!(
            meth,
            "getRandomValues"
                | "randomFillSync"
                | "randomBytes"
                | "randomUUID"
                | "randomStringGenerator"
                | "createContextId"
                | "fillRandom"
                | "getRandom"
                | "uuid"
        ) {
            push_rng(&mut self.detected_side_effects);
        }
        if meth == "connect" {
            if let Expression::StaticMemberExpression(s_obj) = obj {
                if matches!(s_obj.object, Expression::ThisExpression(_)) {
                    let fld = s_obj.property.name.as_str();
                    if !self.ctor_param_names.contains(fld)
                        && !self.ctor_prop_aliases.contains_key(fld)
                        && matches!(
                            fld,
                            "subClient"
                                | "pubClient"
                                | "consumer"
                                | "producer"
                                | "client"
                                | "redis"
                                | "kafka"
                        )
                    {
                        push_unmockable(&mut self.detected_side_effects, "net.listen");
                    }
                }
            }
        }
        if matches!(meth, "createRedisClient" | "createClient") {
            push_unmockable(&mut self.detected_side_effects, "net.listen");
        }
        if let Expression::ThisExpression(_) = obj {
            push_unique(&mut self.called_this_methods, meth.to_string());
        }
        if meth == "toLocaleString" {
            push_mockable(&mut self.detected_side_effects, "clock_read", "clock.now");
        }
        if matches!(meth, "emit" | "dispatch") {
            if let Some(serde_json::Value::String(ev)) = call
                .arguments
                .first()
                .and_then(|a| a.as_expression())
                .and_then(eval_literal_expr)
            {
                push_unique_limit(&mut self.emitted_events, ev, 4);
            }
        }

        // `rx.test(param)` / `rx.exec(param)`
        if matches!(meth, "test" | "exec") {
            if let Some((raw_pat, sample)) = self.resolve_regex(obj) {
                if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                    if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(arg) {
                        self.emit_regex_constraint(idx, &raw_pat, &sample);
                    }
                }
            }
        }

        // `param.match(rx)`
        if meth == "match" {
            if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(obj) {
                if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                    if let Some((raw_pat, sample)) = self.resolve_regex(arg) {
                        self.emit_regex_constraint(idx, &raw_pat, &sample);
                    }
                }
            }
        }

        // `TABLE.get(param)` / `TABLE.has(param)`
        if matches!(meth, "get" | "has") {
            if let Expression::Identifier(tbl) = obj {
                let tn = tbl.name.as_str();
                if !matches!(tn, "this" | "Object" | "Array" | "Reflect" | "Math" | "JSON") {
                    if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                        if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(arg) {
                            self.push_param_constraint(idx, format!("lookup_key:{}", tn));
                        }
                    }
                }
            }
        }

        // `param.split/includes/startsWith/endsWith(...)` outside branch conditions
        if !in_branch_cond
            && matches!(
                meth,
                "split" | "indexOf" | "lastIndexOf" | "includes" | "startsWith" | "endsWith"
            )
        {
            self.record_struct_call(s, call, false);
        }

        // `param.forEach/map/filter/reduce` -> `loop_iter`
        if matches!(meth, "forEach" | "map" | "filter" | "reduce") {
            if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(obj) {
                self.push_param_constraint(idx, "loop_iter".to_string());
            } else if let Some(cb_idx) = self.resolve_direct_param_call(obj) {
                if matches!(meth, "forEach" | "map" | "filter") {
                    self.maybe_push_inferred_cb(cb_idx, "array");
                }
            }
        }

        // Callback string return inference: `cb(...).trim()` / `.toUpperCase()` / etc.
        if matches!(
            meth,
            "trim" | "split" | "startsWith" | "endsWith" | "toLowerCase" | "toUpperCase"
        ) {
            if let Some(cb_idx) = self.resolve_direct_param_call(obj) {
                self.maybe_push_inferred_cb(cb_idx, "string");
            }
        }

        // `this.<prop>.push(...)` etc. -> writes_props
        if matches!(
            meth,
            "push" | "pop" | "shift" | "unshift" | "splice" | "set" | "add" | "delete" | "clear"
        ) {
            if let Expression::StaticMemberExpression(s_prop) = obj {
                if matches!(s_prop.object, Expression::ThisExpression(_)) {
                    let prop = s_prop.property.name.to_string();
                    if !self.excluded_service_props.contains(&prop) {
                        push_unique_limit(&mut self.writes_props, prop, 8);
                    }
                }
            }
        }

        // `this.<dep>.<method>(...)` -> service_call side effect + mock_call_hints
        if let Expression::StaticMemberExpression(inner_s) = obj {
            if matches!(inner_s.object, Expression::ThisExpression(_)) {
                let raw_dep = inner_s.property.name.as_str();
                let dep_name = self
                    .ctor_prop_aliases
                    .get(raw_dep)
                    .map(|s| s.as_str())
                    .unwrap_or(raw_dep);
                let target_str = format!("{}.{}", dep_name, meth);
                self.detected_side_effects.push(DetectedSideEffect {
                    effect_type: "service_call".to_string(),
                    target: target_str.clone(),
                    mockable: true,
                });

                if self.ctor_param_names.contains(dep_name) && self.mock_calls_raw.len() < 12 {
                    let mut literal_args = Vec::new();
                    let mut all_literal = !call.arguments.is_empty();
                    let mut local_arg_sym = None;
                    for (arg_idx, arg) in call.arguments.iter().enumerate() {
                        if let Some(ae) = arg.as_expression() {
                            if let Some(val) = eval_scalar_literal(ae) {
                                literal_args.push(val);
                            } else {
                                all_literal = false;
                                if let Expression::Identifier(id) = unwrap_expr(ae) {
                                    if let Some(sym) = self
                                        .semantic
                                        .scoping()
                                        .get_reference(id.reference_id())
                                        .symbol_id()
                                    {
                                        if self.local_obj_syms.contains_key(&sym) {
                                            local_arg_sym = Some((sym, arg_idx, call.span.end));
                                        }
                                    }
                                }
                            }
                        } else {
                            all_literal = false;
                        }
                    }

                    let unconditional =
                        cond_depth == 0 && self.is_node_reachable(call.node_id());
                    let hint = MockCallHint {
                        target: target_str,
                        literal_args: if all_literal { literal_args } else { Vec::new() },
                        unconditional,
                        mutate_arg_index: None,
                        mutate_prop: None,
                    };
                    self.mock_calls_raw
                        .push((Some(call.span.end), hint, local_arg_sym));
                }
            }
        }

        // Inter-procedural forwarding on method call args (`this.helper(param)` or `helper(param)`)
        let skip_forward_receiver = matches!(obj, Expression::Identifier(id) if matches!(id.name.as_str(), "console" | "Reflect" | "Math" | "Object" | "Array" | "JSON" | "Promise"));
        if !skip_forward_receiver
            && !matches!(
                meth,
                "includes"
                    | "startsWith"
                    | "endsWith"
                    | "split"
                    | "indexOf"
                    | "lastIndexOf"
                    | "forEach"
                    | "map"
                    | "filter"
                    | "reduce"
            )
        {
            for (arg_idx, arg) in call.arguments.iter().enumerate() {
                if let Some(e) = arg.as_expression() {
                    if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(e) {
                        self.push_param_constraint(idx, format!("forward:{}:{}", meth, arg_idx));
                    }
                }
            }
        }
    }

    fn visit_new_expr(&mut self, ne: &'a NewExpression<'a>, cond_depth: usize, in_loop: bool) {
        for arg in &ne.arguments {
            if let Some(e) = arg.as_expression() {
                self.visit_expr(e, cond_depth, in_loop, false);
            }
        }
        if let Expression::Identifier(id) = unwrap_expr(&ne.callee) {
            match id.name.as_str() {
                "Function" => push_unmockable(&mut self.detected_side_effects, "eval"),
                "Server" => push_unmockable(&mut self.detected_side_effects, "net.listen"),
                "Date" => push_mockable(&mut self.detected_side_effects, "clock_read", "clock.now"),
                _ => {}
            }
        }
    }

    fn collect_struct_tokens_from_expr(&mut self, expr: &'a Expression<'a>, guard_throws: bool) {
        match unwrap_expr(expr) {
            Expression::UnaryExpression(u) => {
                self.collect_struct_tokens_from_expr(&u.argument, guard_throws)
            }
            Expression::LogicalExpression(l) => {
                self.collect_struct_tokens_from_expr(&l.left, guard_throws);
                self.collect_struct_tokens_from_expr(&l.right, guard_throws);
            }
            Expression::BinaryExpression(b) => {
                self.collect_struct_tokens_from_expr(&b.left, guard_throws);
                self.collect_struct_tokens_from_expr(&b.right, guard_throws);
            }
            Expression::CallExpression(c) => {
                if let Expression::StaticMemberExpression(s) = unwrap_expr(&c.callee) {
                    self.record_struct_call(s, c, guard_throws);
                }
            }
            _ => {}
        }
    }

    fn record_struct_call(
        &mut self,
        s: &StaticMemberExpression<'a>,
        c: &CallExpression<'a>,
        guard_throws: bool,
    ) {
        let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&s.object) else {
            return;
        };
        let pt_l = self.param_types[idx].to_lowercase();
        if !pt_l.contains("string") && pt_l != "any" && pt_l != "unknown" {
            return;
        }
        let Some(serde_json::Value::String(raw_tok)) = c
            .arguments
            .first()
            .and_then(|a| a.as_expression())
            .and_then(eval_literal_expr)
        else {
            return;
        };
        if raw_tok.is_empty() {
            return;
        }
        match s.property.name.as_str() {
            "split" if raw_tok.len() <= 8 => {
                push_unique(&mut self.struct_tokens[idx].split_delims, raw_tok);
            }
            "indexOf" | "lastIndexOf" | "includes"
                if !guard_throws && raw_tok.len() <= 16 && raw_tok != "\\" =>
            {
                push_unique(&mut self.struct_tokens[idx].search_tokens, raw_tok);
            }
            "startsWith" if raw_tok.len() <= 16 => {
                push_unique(&mut self.struct_tokens[idx].prefixes, raw_tok);
            }
            "endsWith" if raw_tok.len() <= 16 => {
                push_unique(&mut self.struct_tokens[idx].suffixes, raw_tok);
            }
            _ => {}
        }
    }

    fn expr_compares_param_prop(&self, expr: &'a Expression<'a>, idx: usize, field: &str) -> bool {
        match unwrap_expr(expr) {
            Expression::BinaryExpression(b) => {
                let matches_side = |side: &Expression<'a>| {
                    self.resolve_param_prop(side)
                        .is_some_and(|(i, f)| i == idx && f == field)
                };
                matches_side(&b.left)
                    || matches_side(&b.right)
                    || self.expr_compares_param_prop(&b.left, idx, field)
                    || self.expr_compares_param_prop(&b.right, idx, field)
            }
            Expression::LogicalExpression(l) => {
                self.expr_compares_param_prop(&l.left, idx, field)
                    || self.expr_compares_param_prop(&l.right, idx, field)
            }
            _ => false,
        }
    }

    fn check_truthy_prop_guard(&mut self, expr: &'a Expression<'a>, negated: bool) {
        let u = unwrap_expr(expr);
        if let Expression::UnaryExpression(un) = u {
            if un.operator == UnaryOperator::LogicalNot {
                self.check_truthy_prop_guard(&un.argument, !negated);
                return;
            }
        }
        if let Some((idx, field)) = self.resolve_param_prop(u) {
            if !is_primitive_param_type(&self.param_types[idx])
                && !BUILTIN_PROPS.contains(&field.as_str())
            {
                let pb_count = self.param_constraints[idx]
                    .iter()
                    .filter(|c| c.starts_with("prop_bool:"))
                    .count();
                if pb_count < 6 {
                    self.push_param_constraint(
                        idx,
                        format!("prop_bool:{}:{}", field, if negated { "false" } else { "true" }),
                    );
                }
            }
        } else if let Some(cb_idx) = self.resolve_direct_param_call(u) {
            self.maybe_push_inferred_cb(cb_idx, "boolean");
        }
    }

    fn resolve_param_prop(&self, expr: &Expression<'a>) -> Option<(usize, String)> {
        let u = unwrap_expr(expr);
        match u {
            Expression::StaticMemberExpression(s) => {
                let field = s.property.name.as_str();
                if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&s.object) {
                    return Some((idx, field.to_string()));
                }
                None
            }
            Expression::ChainExpression(ch) => {
                if let ChainElement::StaticMemberExpression(s) = &ch.expression {
                    let field = s.property.name.as_str();
                    if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&s.object) {
                        return Some((idx, field.to_string()));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn resolve_direct_param_call(&self, expr: &Expression<'a>) -> Option<usize> {
        if let Expression::CallExpression(c) = unwrap_expr(expr) {
            if let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&c.callee) {
                return Some(idx);
            }
        }
        None
    }

    fn maybe_push_inferred_cb(&mut self, idx: usize, ty: &str) {
        let pt_lower = self.param_types[idx].to_lowercase();
        let is_callable = pt_lower == "any"
            || pt_lower == "unknown"
            || pt_lower == "function"
            || self.param_types[idx].contains("=>")
            || pt_lower.contains("callback")
            || pt_lower.contains("callable")
            || pt_lower.contains("predicate")
            || pt_lower.contains("handler");
        if is_callable
            && !self.param_constraints[idx]
                .iter()
                .any(|c| c.starts_with("cb_return:"))
        {
            self.push_param_constraint(idx, format!("cb_return:{}", ty));
        }
    }

    fn try_handle_typeof_cmp(&mut self, lhs: &Expression<'a>, rhs: &Expression<'a>) -> bool {
        let Expression::UnaryExpression(u) = unwrap_expr(lhs) else {
            return false;
        };
        if u.operator != UnaryOperator::Typeof {
            return false;
        }
        let Some(ResolvedTarget::Param(idx)) = self.resolve_expr_target(&u.argument) else {
            return true;
        };
        if let Some(serde_json::Value::String(ty)) = eval_literal_expr(rhs) {
            if matches!(
                ty.as_str(),
                "function" | "array" | "string" | "number" | "boolean" | "object"
            ) {
                self.push_param_constraint(idx, format!("type_guard:{}", ty));
            }
        }
        true
    }

    fn try_len_cmp(&mut self, lhs: &Expression<'a>, rhs: &Expression<'a>, op: BinaryOperator) {
        if !matches!(
            op,
            BinaryOperator::StrictEquality
                | BinaryOperator::Equality
                | BinaryOperator::StrictInequality
                | BinaryOperator::Inequality
        ) {
            return;
        }
        let param_idx = match unwrap_expr(lhs) {
            Expression::StaticMemberExpression(s) if s.property.name == "length" => {
                match self.resolve_expr_target(&s.object) {
                    Some(ResolvedTarget::Param(i)) => Some(i),
                    _ => None,
                }
            }
            _ => match self.resolve_expr_target(lhs) {
                Some(ResolvedTarget::LengthOf(i)) => Some(i),
                _ => None,
            },
        };
        let Some(idx) = param_idx else {
            return;
        };
        if let Some(n_str) = extract_number_str(rhs) {
            if let Ok(len) = n_str.parse::<usize>() {
                if len > 0 && len <= 1024 {
                    self.push_param_constraint(idx, format!("length == {}", len));
                }
            }
        }
    }

    fn emit_numeric_cmp(&mut self, target: &ResolvedTarget, op: &str, num_str: &str) {
        match target {
            ResolvedTarget::Param(idx) => {
                let pt_l = self.param_types[*idx].to_lowercase();
                if pt_l.contains("number") || pt_l == "any" || pt_l == "unknown" {
                    let cmp_count = self.param_constraints[*idx]
                        .iter()
                        .filter(|c| c.starts_with("cmp:"))
                        .count();
                    if cmp_count < 4 {
                        self.push_param_constraint(*idx, format!("cmp:{}:{}", op, num_str));
                    }
                    self.push_param_constraint(*idx, format!("branch_num:{}", num_str));
                    if num_str == "0" && (op == "<" || op == "<=") {
                        self.push_param_constraint(*idx, "branch_num:-1".to_string());
                    }
                }
            }
            ResolvedTarget::CtorField(ctor_name) => {
                self.push_ctor_constraint(ctor_name, format!("cmp:{}:{}", op, num_str));
                self.push_ctor_constraint(ctor_name, format!("branch_num:{}", num_str));
            }
            ResolvedTarget::DestructuredProp(idx, prop) => {
                if num_str == "0" && (op == "<" || op == "<=") {
                    self.push_param_constraint(*idx, format!("prop:{}", prop));
                }
            }
            ResolvedTarget::LengthOf(_) => {}
        }
    }

    fn emit_eq_target(&mut self, target: &ResolvedTarget, lit: &str) {
        match target {
            ResolvedTarget::Param(idx) => {
                let eq_count = self.param_constraints[*idx]
                    .iter()
                    .filter(|c| c.starts_with("eq:"))
                    .count();
                if eq_count < 8 {
                    self.push_param_constraint(*idx, format!("eq:{}", lit));
                }
            }
            ResolvedTarget::DestructuredProp(idx, field) => {
                if !BUILTIN_PROPS.contains(&field.as_str()) {
                    self.push_param_constraint(*idx, format!("prop:{}", field));
                }
            }
            ResolvedTarget::CtorField(ctor_name) => {
                self.push_ctor_constraint(ctor_name, format!("eq:{}", lit));
            }
            ResolvedTarget::LengthOf(_) => {}
        }
    }

    fn emit_regex_constraint(&mut self, idx: usize, raw_pat: &str, sample: &str) {
        self.push_param_constraint(idx, format!("valid:{}", sample));
        self.push_param_constraint(idx, format!("eq:{}", sample));
        let rx_count = self.param_constraints[idx]
            .iter()
            .filter(|c| c.starts_with("regex:"))
            .count();
        if rx_count < 2 {
            self.push_param_constraint(idx, format!("regex:{}", raw_pat));
        }
    }

    fn push_fs_read(&mut self, arg0: Option<&Expression<'a>>) {
        if let Some(e) = arg0 {
            if let Some(serde_json::Value::String(path)) = eval_literal_expr(e) {
                push_mockable(
                    &mut self.detected_side_effects,
                    "fs_read",
                    &format!("fs.read:{}", path),
                );
                return;
            }
        }
        push_mockable(&mut self.detected_side_effects, "fs_read", "fs.read");
    }

    fn record_metadata_key(&mut self, expr: &Expression<'a>) {
        if self.metadata_keys.len() >= 8 {
            return;
        }
        let key = match unwrap_expr(expr) {
            Expression::Identifier(id) => Some(id.name.to_string()),
            Expression::StringLiteral(s) => s.value.as_str().map(|v| format!("'{}'", v)),
            Expression::StaticMemberExpression(s) => Some(format!(
                "{}.{}",
                expr_short_name(&s.object),
                s.property.name.as_str()
            )),
            _ => None,
        };
        if let Some(k) = key {
            if !k.is_empty() && !self.metadata_keys.contains(&k) {
                self.metadata_keys.push(k);
            }
        }
    }

    fn finalize(mut self, params: &mut [ExtractedParam]) -> BodyAnalysis {
        // Finalize struct_samples per param
        for (idx, tokens) in self.struct_tokens.iter().enumerate() {
            let pt_l = self.param_types[idx].to_lowercase();
            if pt_l.contains("string") || pt_l == "any" || pt_l == "unknown" {
                for sample in build_struct_samples(tokens) {
                    let c = format!("struct_sample:{}", sample);
                    if !self.param_constraints[idx].contains(&c) {
                        self.param_constraints[idx].push(c);
                    }
                }
            }
            params[idx].def.constraints = std::mem::take(&mut self.param_constraints[idx]);
        }

        // Deduplicate & compute sequential_mock_targets
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for eff in &self.detected_side_effects {
            if eff.mockable && (eff.effect_type == "interface_call" || eff.effect_type == "service_call") {
                *counts.entry(eff.target.clone()).or_insert(0) += 1;
            }
        }
        let mut sequential_mock_targets = Vec::new();
        for (target, count) in counts {
            if count >= 2 || self.has_loop {
                sequential_mock_targets.push(target);
                if sequential_mock_targets.len() >= 2 {
                    break;
                }
            }
        }

        // Resolve mock_call_hints (plus mutate_arg_index / mutate_prop from local_obj_prop_reads after call end)
        let mut mock_call_hints = Vec::new();
        for (_end, mut hint, local_arg) in self.mock_calls_raw {
            if let Some((sym, arg_idx, call_end)) = local_arg {
                if let Some(reads) = self.local_obj_prop_reads.get(&sym) {
                    if let Some((_, prop)) = reads.iter().find(|(pos, _)| *pos > call_end) {
                        hint.mutate_arg_index = Some(arg_idx);
                        hint.mutate_prop = Some(prop.clone());
                    }
                }
            }
            mock_call_hints.push(hint);
        }

        BodyAnalysis {
            detected_side_effects: self.detected_side_effects,
            metadata_keys: self.metadata_keys,
            throws: self.throws,
            relational_constraints: self.relational_constraints,
            sequential_mock_targets,
            has_catch_block: self.has_catch_block,
            emitted_events: self.emitted_events,
            ctor_constraints: self.ctor_constraints,
            reads_props: self.reads_props,
            writes_props: self.writes_props,
            mock_call_hints,
            required_env_vars: self.required_env_vars,
            inferred_return_type: self.inferred_return_type,
            called_this_methods: self.called_this_methods,
        }
    }
}

/// Separate focused pass for `relational_constraints`, `rel:`, `arith:`, `compound:` AND struct calls nested in bodies,
/// using `oxc_semantic` symbol bindings so parameter aliases resolve accurately and shadowed params never leak.
pub fn collect_relational_and_struct_extras<'a>(
    stmts: &'a [Statement<'a>],
    concise_expr: Option<&'a Expression<'a>>,
    params: &mut [ExtractedParam],
    semantic: &Semantic<'a>,
    relational_out: &mut Vec<String>,
) {
    let mut param_syms: HashMap<SymbolId, usize> = HashMap::new();
    for (idx, p) in params.iter().enumerate() {
        if let Some(s) = p.symbol_id {
            param_syms.insert(s, idx);
        }
    }
    // Include local aliases (`const x = param`) including inside nested blocks
    collect_local_param_aliases(stmts, semantic, &mut param_syms);

    let param_names: Vec<String> = params.iter().map(|p| p.def.name.clone()).collect();
    let mut ctx = RelCtx {
        semantic,
        param_syms: &param_syms,
        param_names: &param_names,
        out: relational_out,
        compound_count: 0,
    };

    for s in stmts {
        visit_rel_stmt(s, &mut ctx);
    }
    if let Some(e) = concise_expr {
        visit_rel_expr(e, &mut ctx);
    }

    // Also handle top-level `if` struct calls when not inside a throwing block (for expressions inside calls like `part.split('=')` vs `header.split(';')`)
    let mut tokens: Vec<StructTokens> = (0..params.len()).map(|_| StructTokens::default()).collect();
    for s in stmts {
        collect_stmt_struct_calls(s, &param_syms, semantic, &mut tokens);
    }
    for (idx, tk) in tokens.into_iter().enumerate() {
        let pt_l = params[idx].def.param_type.to_lowercase();
        if pt_l.contains("string") || pt_l == "any" || pt_l == "unknown" {
            for sample in build_struct_samples(&tk) {
                let c = format!("struct_sample:{}", sample);
                if !params[idx].def.constraints.contains(&c) {
                    params[idx].def.constraints.push(c);
                }
            }
        }
    }
}

struct RelCtx<'a, 'b> {
    semantic: &'b Semantic<'a>,
    param_syms: &'b HashMap<SymbolId, usize>,
    param_names: &'b [String],
    out: &'b mut Vec<String>,
    compound_count: usize,
}

impl<'a, 'b> RelCtx<'a, 'b> {
    fn param_name_of(&self, expr: &Expression<'a>) -> Option<&str> {
        let Expression::Identifier(id) = unwrap_expr(expr) else {
            return None;
        };
        let sym = self
            .semantic
            .scoping()
            .get_reference(id.reference_id())
            .symbol_id()?;
        let &idx = self.param_syms.get(&sym)?;
        Some(self.param_names[idx].as_str())
    }
}

fn is_stmt_reachable(node_id: NodeId, semantic: &Semantic<'_>) -> bool {
    let Some(cfg) = semantic.cfg() else {
        return true;
    };
    let bb = semantic.nodes().cfg_id(node_id);
    !cfg.basic_block(bb).is_unreachable()
}

fn collect_local_param_aliases<'a>(
    stmts: &'a [Statement<'a>],
    semantic: &Semantic<'a>,
    param_syms: &mut HashMap<SymbolId, usize>,
) {
    for stmt in stmts {
        if !is_stmt_reachable(stmt.node_id(), semantic) {
            continue;
        }
        match stmt {
            Statement::VariableDeclaration(v) => {
                for d in &v.declarations {
                    if let (BindingPattern::BindingIdentifier(bi), Some(init)) = (&d.id, &d.init) {
                        if let (Some(sym), Expression::Identifier(id)) =
                            (bi.symbol_id.get(), unwrap_expr(init))
                        {
                            if let Some(ref_sym) =
                                semantic.scoping().get_reference(id.reference_id()).symbol_id()
                            {
                                if let Some(&idx) = param_syms.get(&ref_sym) {
                                    param_syms.insert(sym, idx);
                                }
                            }
                        }
                    }
                }
            }
            Statement::BlockStatement(b) => collect_local_param_aliases(&b.body, semantic, param_syms),
            Statement::IfStatement(i) => {
                collect_local_param_aliases(std::slice::from_ref(&i.consequent), semantic, param_syms);
                if let Some(alt) = &i.alternate {
                    collect_local_param_aliases(std::slice::from_ref(alt), semantic, param_syms);
                }
            }
            Statement::TryStatement(t) => {
                collect_local_param_aliases(&t.block.body, semantic, param_syms);
                if let Some(h) = &t.handler {
                    collect_local_param_aliases(&h.body.body, semantic, param_syms);
                }
                if let Some(f) = &t.finalizer {
                    collect_local_param_aliases(&f.body, semantic, param_syms);
                }
            }
            Statement::WhileStatement(w) => {
                collect_local_param_aliases(std::slice::from_ref(&w.body), semantic, param_syms);
            }
            Statement::ForStatement(f) => {
                collect_local_param_aliases(std::slice::from_ref(&f.body), semantic, param_syms);
            }
            Statement::ForOfStatement(fo) => {
                collect_local_param_aliases(std::slice::from_ref(&fo.body), semantic, param_syms);
            }
            _ => {}
        }
    }
}

fn visit_rel_stmt<'a>(stmt: &'a Statement<'a>, ctx: &mut RelCtx<'a, '_>) {
    if !is_stmt_reachable(stmt.node_id(), ctx.semantic) {
        return;
    }
    match stmt {
        Statement::BlockStatement(b) => {
            for s in &b.body {
                visit_rel_stmt(s, ctx);
            }
        }
        Statement::IfStatement(i) => {
            visit_rel_expr(&i.test, ctx);
            if ctx.compound_count < 3 {
                if let Some(norm) = normalize_compound_expr(&i.test, ctx) {
                    let c = format!("compound:{}", norm);
                    if !ctx.out.contains(&c) {
                        ctx.out.push(c);
                        ctx.compound_count += 1;
                    }
                }
            }
            visit_rel_stmt(&i.consequent, ctx);
            if let Some(alt) = &i.alternate {
                visit_rel_stmt(alt, ctx);
            }
        }
        Statement::ExpressionStatement(es) => visit_rel_expr(&es.expression, ctx),
        Statement::ReturnStatement(r) => {
            if let Some(arg) = &r.argument {
                visit_rel_expr(arg, ctx);
            }
        }
        Statement::VariableDeclaration(v) => {
            for d in &v.declarations {
                if let Some(init) = &d.init {
                    visit_rel_expr(init, ctx);
                }
            }
        }
        Statement::TryStatement(t) => {
            for s in &t.block.body {
                visit_rel_stmt(s, ctx);
            }
            if let Some(h) = &t.handler {
                for s in &h.body.body {
                    visit_rel_stmt(s, ctx);
                }
            }
            if let Some(f) = &t.finalizer {
                for s in &f.body {
                    visit_rel_stmt(s, ctx);
                }
            }
        }
        Statement::WhileStatement(w) => {
            visit_rel_expr(&w.test, ctx);
            visit_rel_stmt(&w.body, ctx);
        }
        Statement::ForStatement(f) => {
            if let Some(test) = &f.test {
                visit_rel_expr(test, ctx);
            }
            visit_rel_stmt(&f.body, ctx);
        }
        _ => {}
    }
}

fn visit_rel_expr<'a>(expr: &'a Expression<'a>, ctx: &mut RelCtx<'a, '_>) {
    match unwrap_expr(expr) {
        Expression::BinaryExpression(b) => {
            if let Some(op) = norm_cmp_op(b.operator) {
                if let (Some(l), Some(r)) = (ctx.param_name_of(&b.left), ctx.param_name_of(&b.right))
                {
                    if l != r && ctx.out.len() < 4 {
                        let c = format!("rel:{}{}{}", l, op, r);
                        if !ctx.out.contains(&c) {
                            ctx.out.push(c);
                        }
                    }
                }
                if let Some((k_prefix, p1, arith_op, p2)) = extract_linear_lhs(&b.left, ctx) {
                    let rhs_str = if let Some(p3) = ctx.param_name_of(&b.right) {
                        Some(p3.to_string())
                    } else {
                        extract_number_str(&b.right)
                    };
                    if let Some(rhs) = rhs_str {
                        if ctx.out.len() < 6 {
                            let c = format!("arith:{}{} {} {} {} {}", k_prefix, p1, arith_op, p2, op, rhs);
                            if !ctx.out.contains(&c) {
                                ctx.out.push(c);
                            }
                        }
                    }
                }
            }
            visit_rel_expr(&b.left, ctx);
            visit_rel_expr(&b.right, ctx);
        }
        Expression::LogicalExpression(l) => {
            visit_rel_expr(&l.left, ctx);
            visit_rel_expr(&l.right, ctx);
        }
        Expression::ConditionalExpression(c) => {
            visit_rel_expr(&c.test, ctx);
            visit_rel_expr(&c.consequent, ctx);
            visit_rel_expr(&c.alternate, ctx);
        }
        _ => {}
    }
}

fn extract_linear_lhs<'a>(
    expr: &Expression<'a>,
    ctx: &RelCtx<'a, '_>,
) -> Option<(String, String, &'static str, String)> {
    let Expression::BinaryExpression(b) = unwrap_expr(expr) else {
        return None;
    };
    let arith_op = match b.operator {
        BinaryOperator::Addition => "+",
        BinaryOperator::Subtraction => "-",
        _ => return None,
    };
    let p2 = ctx.param_name_of(&b.right)?.to_string();
    match unwrap_expr(&b.left) {
        Expression::BinaryExpression(mul) if mul.operator == BinaryOperator::Multiplication => {
            let k = extract_number_str(&mul.left)?;
            let p1 = ctx.param_name_of(&mul.right)?.to_string();
            Some((format!("{}*", k), p1, arith_op, p2))
        }
        other => {
            let p1 = ctx.param_name_of(other)?.to_string();
            Some((String::new(), p1, arith_op, p2))
        }
    }
}

fn normalize_compound_expr<'a>(expr: &Expression<'a>, ctx: &RelCtx<'a, '_>) -> Option<String> {
    let mut clauses = 0usize;
    let s = fmt_compound(expr, ctx, &mut clauses, true)?;
    if (2..=4).contains(&clauses) {
        Some(s)
    } else {
        None
    }
}

fn fmt_compound<'a>(
    expr: &Expression<'a>,
    ctx: &RelCtx<'a, '_>,
    clauses: &mut usize,
    is_root: bool,
) -> Option<String> {
    match unwrap_expr(expr) {
        Expression::LogicalExpression(l)
            if matches!(l.operator, LogicalOperator::And | LogicalOperator::Or) =>
        {
            let lhs = fmt_compound(&l.left, ctx, clauses, false)?;
            let rhs = fmt_compound(&l.right, ctx, clauses, false)?;
            let op = if l.operator == LogicalOperator::And {
                "&&"
            } else {
                "||"
            };
            let joined = format!("{}{}{}", lhs, op, rhs);
            if !is_root && matches!(l.operator, LogicalOperator::And | LogicalOperator::Or) {
                Some(format!("({})", joined))
            } else {
                Some(joined)
            }
        }
        other => {
            let atom = fmt_compound_atom(other, ctx)?;
            *clauses += 1;
            if *clauses > 4 {
                return None;
            }
            Some(atom)
        }
    }
}

fn fmt_compound_atom<'a>(expr: &Expression<'a>, ctx: &RelCtx<'a, '_>) -> Option<String> {
    match unwrap_expr(expr) {
        Expression::Identifier(_) => ctx.param_name_of(expr).map(|s| s.to_string()),
        Expression::UnaryExpression(u) if u.operator == UnaryOperator::LogicalNot => {
            ctx.param_name_of(&u.argument).map(|s| format!("!{}", s))
        }
        Expression::BinaryExpression(b) => {
            let op = norm_cmp_op(b.operator)?;
            let p = ctx.param_name_of(&b.left)?;
            let rhs = if let Some(n) = extract_number_str(&b.right) {
                n
            } else if let Some(serde_json::Value::String(s)) = eval_literal_expr(&b.right) {
                format!("'{}'", s)
            } else if let Some(serde_json::Value::Bool(bv)) = eval_literal_expr(&b.right) {
                bv.to_string()
            } else {
                return None;
            };
            Some(format!("{} {} {}", p, op, rhs))
        }
        _ => None,
    }
}

fn collect_stmt_struct_calls<'a>(
    stmt: &Statement<'a>,
    param_syms: &HashMap<SymbolId, usize>,
    semantic: &Semantic<'a>,
    tokens: &mut [StructTokens],
) {
    if !is_stmt_reachable(stmt.node_id(), semantic) {
        return;
    }
    match stmt {
        Statement::BlockStatement(b) => {
            for s in &b.body {
                collect_stmt_struct_calls(s, param_syms, semantic, tokens);
            }
        }
        Statement::IfStatement(i) => {
            let throws = block_or_stmt_throws(&i.consequent);
            collect_expr_struct_calls(&i.test, param_syms, semantic, tokens, throws);
            collect_stmt_struct_calls(&i.consequent, param_syms, semantic, tokens);
            if let Some(alt) = &i.alternate {
                collect_stmt_struct_calls(alt, param_syms, semantic, tokens);
            }
        }
        Statement::ExpressionStatement(es) => {
            collect_expr_struct_calls(&es.expression, param_syms, semantic, tokens, false);
        }
        Statement::ReturnStatement(r) => {
            if let Some(a) = &r.argument {
                collect_expr_struct_calls(a, param_syms, semantic, tokens, false);
            }
        }
        Statement::VariableDeclaration(v) => {
            for d in &v.declarations {
                if let Some(init) = &d.init {
                    collect_expr_struct_calls(init, param_syms, semantic, tokens, false);
                }
            }
        }
        Statement::ForOfStatement(fo) => {
            collect_expr_struct_calls(&fo.right, param_syms, semantic, tokens, false);
            collect_stmt_struct_calls(&fo.body, param_syms, semantic, tokens);
        }
        _ => {}
    }
}

fn collect_expr_struct_calls<'a>(
    expr: &Expression<'a>,
    param_syms: &HashMap<SymbolId, usize>,
    semantic: &Semantic<'a>,
    tokens: &mut [StructTokens],
    guard_throws: bool,
) {
    match unwrap_expr(expr) {
        Expression::UnaryExpression(u) => {
            collect_expr_struct_calls(&u.argument, param_syms, semantic, tokens, guard_throws);
        }
        Expression::LogicalExpression(l) => {
            collect_expr_struct_calls(&l.left, param_syms, semantic, tokens, guard_throws);
            collect_expr_struct_calls(&l.right, param_syms, semantic, tokens, guard_throws);
        }
        Expression::CallExpression(c) => {
            if let Expression::StaticMemberExpression(s) = unwrap_expr(&c.callee) {
                if let Expression::Identifier(id) = unwrap_expr(&s.object) {
                    if let Some(sym) = semantic.scoping().get_reference(id.reference_id()).symbol_id() {
                        if let Some(&idx) = param_syms.get(&sym) {
                            if let Some(serde_json::Value::String(raw_tok)) = c
                                .arguments
                                .first()
                                .and_then(|a| a.as_expression())
                                .and_then(eval_literal_expr)
                            {
                                if !raw_tok.is_empty() {
                                    match s.property.name.as_str() {
                                        "split" if raw_tok.len() <= 8 => {
                                            push_unique(&mut tokens[idx].split_delims, raw_tok);
                                        }
                                        "indexOf" | "lastIndexOf" | "includes"
                                            if !guard_throws && raw_tok.len() <= 16 && raw_tok != "\\" =>
                                        {
                                            push_unique(&mut tokens[idx].search_tokens, raw_tok);
                                        }
                                        "startsWith" if raw_tok.len() <= 16 => {
                                            push_unique(&mut tokens[idx].prefixes, raw_tok);
                                        }
                                        "endsWith" if raw_tok.len() <= 16 => {
                                            push_unique(&mut tokens[idx].suffixes, raw_tok);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for a in &c.arguments {
                if let Some(e) = a.as_expression() {
                    collect_expr_struct_calls(e, param_syms, semantic, tokens, false);
                }
            }
        }
        _ => {}
    }
}

fn build_struct_samples(tk: &StructTokens) -> Vec<String> {
    let mut all_delims = tk.split_delims.clone();
    for t in &tk.search_tokens {
        if !all_delims.contains(t) {
            all_delims.push(t.clone());
        }
    }
    if all_delims.is_empty() && tk.prefixes.is_empty() && tk.suffixes.is_empty() {
        return Vec::new();
    }
    let prefix = tk.prefixes.first().map(|s| s.as_str()).unwrap_or("");
    let suffix = tk.suffixes.first().map(|s| s.as_str()).unwrap_or("");
    let core1 = if all_delims.len() >= 2 {
        format!("a{}1{}b{}2", all_delims[1], all_delims[0], all_delims[1])
    } else if all_delims.len() == 1 {
        format!("a{}b", all_delims[0])
    } else {
        "a".to_string()
    };

    let cap_len = |s: String| -> String {
        if s.len() <= 64 {
            return s;
        }
        let mut end = 64;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s[..end].to_string()
    };

    let mut out = Vec::new();
    let s1 = cap_len(format!("{}{}{}", prefix, core1, suffix));
    if !s1.is_empty() {
        out.push(s1);
    }
    let s2_opt = if tk.prefixes.len() >= 2 {
        Some(format!("{}{}{}", tk.prefixes[1], core1, suffix))
    } else if tk.suffixes.len() >= 2 {
        Some(format!("{}{}{}", prefix, core1, tk.suffixes[1]))
    } else if all_delims.len() >= 3 {
        Some(format!("{}a{}b{}", prefix, all_delims[2], suffix))
    } else if all_delims.len() == 2 {
        Some(format!("{}a{}b{}", prefix, all_delims[0], suffix))
    } else {
        None
    };
    if let Some(raw_s2) = s2_opt {
        let s2 = cap_len(raw_s2);
        if !s2.is_empty() && !out.contains(&s2) {
            out.push(s2);
        }
    }
    out
}

pub(crate) fn unwrap_expr<'a>(mut expr: &'a Expression<'a>) -> &'a Expression<'a> {
    loop {
        match expr {
            Expression::ParenthesizedExpression(p) => expr = &p.expression,
            Expression::TSAsExpression(a) => expr = &a.expression,
            Expression::TSSatisfiesExpression(s) => expr = &s.expression,
            Expression::TSNonNullExpression(n) => expr = &n.expression,
            Expression::TSTypeAssertion(t) => expr = &t.expression,
            Expression::AwaitExpression(a) => expr = &a.argument,
            _ => return expr,
        }
    }
}

fn unwrap_coalesce_lhs<'a>(expr: &'a Expression<'a>) -> &'a Expression<'a> {
    match unwrap_expr(expr) {
        Expression::LogicalExpression(l) if l.operator == LogicalOperator::Coalesce => &l.left,
        other => other,
    }
}

fn block_or_stmt_throws(stmt: &Statement<'_>) -> bool {
    match stmt {
        Statement::ThrowStatement(_) => true,
        Statement::BlockStatement(b) => {
            let throw_idx = b.body.iter().position(|s| matches!(s, Statement::ThrowStatement(_)));
            let ret_idx = b.body.iter().position(|s| matches!(s, Statement::ReturnStatement(_)));
            matches!((throw_idx, ret_idx), (Some(t), Some(r)) if t < r)
                || (throw_idx.is_some() && ret_idx.is_none())
        }
        _ => false,
    }
}

fn extract_regex_from_expr(expr: &Expression<'_>) -> Option<(String, String)> {
    match unwrap_expr(expr) {
        Expression::RegExpLiteral(re) => {
            let pat = re.regex.pattern.text.as_str();
            let sample = autotest_core::sample_from_regex(pat)?;
            Some((format!("/{}/", pat), sample))
        }
        Expression::NewExpression(ne) => {
            if let Expression::Identifier(id) = unwrap_expr(&ne.callee) {
                if id.name == "RegExp" {
                    if let Some(serde_json::Value::String(pat)) = ne
                        .arguments
                        .first()
                        .and_then(|a| a.as_expression())
                        .and_then(eval_literal_expr)
                    {
                        let sample = autotest_core::sample_from_regex(&pat)?;
                        return Some((format!("/{}/", pat), sample));
                    }
                }
            }
            None
        }
        Expression::CallExpression(c) => {
            if let Expression::Identifier(id) = unwrap_expr(&c.callee) {
                if id.name == "RegExp" {
                    if let Some(serde_json::Value::String(pat)) = c
                        .arguments
                        .first()
                        .and_then(|a| a.as_expression())
                        .and_then(eval_literal_expr)
                    {
                        let sample = autotest_core::sample_from_regex(&pat)?;
                        return Some((format!("/{}/", pat), sample));
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn is_process_env_obj(expr: &Expression<'_>) -> bool {
    match unwrap_expr(expr) {
        Expression::StaticMemberExpression(s) => {
            if s.property.name != "env" {
                return false;
            }
            matches!(unwrap_expr(&s.object), Expression::Identifier(id) if id.name == "process")
                || matches!(unwrap_expr(&s.object), Expression::ImportMeta(_))
        }
        _ => false,
    }
}

fn extract_env_read_or_cmp_member(s: &StaticMemberExpression<'_>) -> Option<(String, Option<String>)> {
    if is_process_env_obj(&s.object) {
        return Some((s.property.name.to_string(), None));
    }
    None
}

fn extract_env_read_or_cmp<'a>(expr: &Expression<'a>) -> Option<(String, Option<String>)> {
    match unwrap_expr(expr) {
        Expression::StaticMemberExpression(s) => extract_env_read_or_cmp_member(s),
        Expression::ComputedMemberExpression(c) => {
            if is_process_env_obj(&c.object) {
                if let Some(serde_json::Value::String(k)) = eval_literal_expr(&c.expression) {
                    if !k.is_empty() {
                        return Some((k, None));
                    }
                }
            }
            None
        }
        Expression::CallExpression(call) => {
            if let Expression::Identifier(id) = unwrap_expr(&call.callee) {
                if matches!(id.name.as_str(), "env" | "getEnv") {
                    if let Some(serde_json::Value::String(k)) = call
                        .arguments
                        .first()
                        .and_then(|a| a.as_expression())
                        .and_then(eval_literal_expr)
                    {
                        return Some((k, None));
                    }
                }
            }
            if let Expression::StaticMemberExpression(s) = unwrap_expr(&call.callee) {
                if matches!(
                    s.property.name.as_str(),
                    "toLowerCase" | "toUpperCase" | "trim"
                ) && call.arguments.is_empty()
                {
                    return extract_env_read_or_cmp(&s.object);
                }
            }
            None
        }
        Expression::ChainExpression(ch) => match &ch.expression {
            ChainElement::CallExpression(call) => {
                if let Expression::StaticMemberExpression(s) = unwrap_expr(&call.callee) {
                    if matches!(
                        s.property.name.as_str(),
                        "toLowerCase" | "toUpperCase" | "trim"
                    ) {
                        return extract_env_read_or_cmp(&s.object);
                    }
                }
                None
            }
            ChainElement::StaticMemberExpression(s) => extract_env_read_or_cmp_member(s),
            _ => None,
        },
        Expression::BinaryExpression(b)
            if matches!(
                b.operator,
                BinaryOperator::Equality
                    | BinaryOperator::StrictEquality
                    | BinaryOperator::Inequality
                    | BinaryOperator::StrictInequality
            ) =>
        {
            if let (Some((k, None)), Some(serde_json::Value::String(v))) =
                (extract_env_read_or_cmp(&b.left), eval_literal_expr(&b.right))
            {
                return Some((k, Some(v)));
            }
            if let (Some((k, None)), Some(serde_json::Value::String(v))) =
                (extract_env_read_or_cmp(&b.right), eval_literal_expr(&b.left))
            {
                return Some((k, Some(v)));
            }
            None
        }
        _ => None,
    }
}

fn collect_env_expr<'a>(
    expr: &Expression<'a>,
    semantic: &Semantic<'a>,
    env_by_symbol: &HashMap<SymbolId, String>,
    out: &mut Vec<String>,
) {
    if let Some((k, v)) = extract_env_read_or_cmp(expr) {
        push_unique(out, k.clone());
        if let Some(val) = v {
            push_unique(out, format!("{}={}", k, val));
        }
    }
    match unwrap_expr(expr) {
        Expression::ConditionalExpression(c) => {
            collect_env_expr(&c.test, semantic, env_by_symbol, out);
            collect_env_expr(&c.consequent, semantic, env_by_symbol, out);
            collect_env_expr(&c.alternate, semantic, env_by_symbol, out);
        }
        Expression::UnaryExpression(u) => {
            collect_env_expr(&u.argument, semantic, env_by_symbol, out);
        }
        Expression::CallExpression(c) => {
            collect_env_expr(&c.callee, semantic, env_by_symbol, out);
            for arg in &c.arguments {
                if let Some(e) = arg.as_expression() {
                    collect_env_expr(e, semantic, env_by_symbol, out);
                }
            }
        }
        Expression::ChainExpression(ch) => match &ch.expression {
            ChainElement::CallExpression(c) => {
                collect_env_expr(&c.callee, semantic, env_by_symbol, out);
                for arg in &c.arguments {
                    if let Some(e) = arg.as_expression() {
                        collect_env_expr(e, semantic, env_by_symbol, out);
                    }
                }
            }
            ChainElement::StaticMemberExpression(s) => {
                collect_env_expr(&s.object, semantic, env_by_symbol, out);
            }
            ChainElement::ComputedMemberExpression(c) => {
                collect_env_expr(&c.object, semantic, env_by_symbol, out);
                collect_env_expr(&c.expression, semantic, env_by_symbol, out);
            }
            _ => {}
        },
        Expression::StaticMemberExpression(s) => {
            collect_env_expr(&s.object, semantic, env_by_symbol, out);
        }
        Expression::ComputedMemberExpression(c) => {
            collect_env_expr(&c.object, semantic, env_by_symbol, out);
            collect_env_expr(&c.expression, semantic, env_by_symbol, out);
        }
        Expression::ArrayExpression(arr) => {
            for el in &arr.elements {
                if let Some(e) = el.as_expression() {
                    collect_env_expr(e, semantic, env_by_symbol, out);
                }
            }
        }
        Expression::ObjectExpression(obj) => {
            for p in &obj.properties {
                match p {
                    ObjectPropertyKind::ObjectProperty(op) => {
                        collect_env_expr(&op.value, semantic, env_by_symbol, out);
                    }
                    ObjectPropertyKind::SpreadProperty(sp) => {
                        collect_env_expr(&sp.argument, semantic, env_by_symbol, out);
                    }
                }
            }
        }
        Expression::TemplateLiteral(tl) => {
            for e in &tl.expressions {
                collect_env_expr(e, semantic, env_by_symbol, out);
            }
        }
        Expression::BinaryExpression(b) => {
            collect_env_expr(&b.left, semantic, env_by_symbol, out);
            collect_env_expr(&b.right, semantic, env_by_symbol, out);
        }
        Expression::LogicalExpression(l) => {
            collect_env_expr(&l.left, semantic, env_by_symbol, out);
            collect_env_expr(&l.right, semantic, env_by_symbol, out);
        }
        _ => {}
    }
}

fn extract_this_prop(expr: &Expression<'_>) -> Option<String> {
    match unwrap_expr(expr) {
        Expression::StaticMemberExpression(s) => {
            if matches!(s.object, Expression::ThisExpression(_)) {
                Some(s.property.name.to_string())
            } else {
                None
            }
        }
        Expression::ComputedMemberExpression(c) => {
            if let Expression::StaticMemberExpression(s) = unwrap_expr(&c.object) {
                if matches!(s.object, Expression::ThisExpression(_)) {
                    return Some(s.property.name.to_string());
                }
            }
            None
        }
        _ => None,
    }
}

fn norm_cmp_op(op: BinaryOperator) -> Option<&'static str> {
    match op {
        BinaryOperator::Equality | BinaryOperator::StrictEquality => Some("=="),
        BinaryOperator::Inequality | BinaryOperator::StrictInequality => Some("!="),
        BinaryOperator::LessThan => Some("<"),
        BinaryOperator::LessEqualThan => Some("<="),
        BinaryOperator::GreaterThan => Some(">"),
        BinaryOperator::GreaterEqualThan => Some(">="),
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
        _ => "==",
    }
}

fn format_num_value(v: f64) -> String {
    if v.fract() == 0.0 && v.is_finite() && v >= (i64::MIN as f64) && v <= (i64::MAX as f64) {
        (v as i64).to_string()
    } else {
        v.to_string()
    }
}

fn extract_number_str(expr: &Expression<'_>) -> Option<String> {
    match unwrap_expr(expr) {
        Expression::NumericLiteral(n) => Some(format_num_value(n.value)),
        Expression::UnaryExpression(u) if u.operator == UnaryOperator::UnaryNegation => {
            if let Expression::NumericLiteral(n) = unwrap_expr(&u.argument) {
                Some(format!("-{}", format_num_value(n.value)))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn eval_scalar_literal(expr: &Expression<'_>) -> Option<serde_json::Value> {
    match eval_literal_expr(expr)? {
        v @ (serde_json::Value::String(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::Bool(_)) => Some(v),
        _ => None,
    }
}

fn is_null_or_undefined(expr: &Expression<'_>) -> bool {
    match unwrap_expr(expr) {
        Expression::NullLiteral(_) => true,
        Expression::Identifier(id) if id.name == "undefined" => true,
        _ => false,
    }
}

fn is_primitive_param_type(ptype: &str) -> bool {
    matches!(
        ptype.to_lowercase().as_str(),
        "string" | "number" | "boolean"
    )
}

fn prop_key_str(k: &PropertyKey<'_>) -> Option<String> {
    match k {
        PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
        PropertyKey::StringLiteral(s) => s.value.as_str().map(|v| v.to_string()),
        _ => None,
    }
}

fn expr_short_name(expr: &Expression<'_>) -> String {
    match unwrap_expr(expr) {
        Expression::Identifier(id) => id.name.to_string(),
        Expression::ThisExpression(_) => "this".to_string(),
        Expression::StaticMemberExpression(s) => s.property.name.to_string(),
        _ => "obj".to_string(),
    }
}

fn push_unique(vec: &mut Vec<String>, val: String) {
    if !val.is_empty() && !vec.contains(&val) {
        vec.push(val);
    }
}

fn push_unique_limit(vec: &mut Vec<String>, val: String, max: usize) {
    if vec.len() < max && !val.is_empty() && !vec.contains(&val) {
        vec.push(val);
    }
}

fn push_unmockable(effects: &mut Vec<DetectedSideEffect>, target: &str) {
    if !effects.iter().any(|e| !e.mockable && e.target == target) {
        effects.push(DetectedSideEffect {
            effect_type: "unmockable_side_effect".to_string(),
            target: target.to_string(),
            mockable: false,
        });
    }
}

fn push_mockable(effects: &mut Vec<DetectedSideEffect>, effect_type: &str, target: &str) {
    if !effects
        .iter()
        .any(|e| e.effect_type == effect_type && e.target == target)
    {
        effects.push(DetectedSideEffect {
            effect_type: effect_type.to_string(),
            target: target.to_string(),
            mockable: true,
        });
    }
}

fn push_rng(effects: &mut Vec<DetectedSideEffect>) {
    push_mockable(effects, "rng", "random");
}
