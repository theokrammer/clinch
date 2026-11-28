use std::collections::BTreeMap;
use std::path::Path;

use autotest_core::project_index::{EnumCaseEntry, ProjectIndex};
use mago_allocator::LocalArena;
use mago_syntax::cst::cst::array::ArrayElement;
use mago_syntax::cst::cst::binary::BinaryOperator;
use mago_syntax::cst::cst::class_like::constant::ClassLikeConstant;
use mago_syntax::cst::cst::class_like::enum_case::EnumCaseItem;
use mago_syntax::cst::cst::class_like::member::ClassLikeMember;
use mago_syntax::cst::cst::class_like::property::Property;
use mago_syntax::cst::cst::class_like::property::PropertyItem;
use mago_syntax::cst::cst::control_flow::r#if::IfBody;
use mago_syntax::cst::cst::expression::Expression;
use mago_syntax::cst::cst::literal::Literal;
use mago_syntax::cst::cst::statement::Statement;
use mago_syntax::cst::cst::unary::UnaryPrefixOperator;

use crate::mago_parse::{
    ImportScope, ParsedPhp, bytes_str, docblock_for, format_hint_cst, parse_docblock_info,
    parse_with_mago, resolve_identifier_cst,
};

/// Indexes PHP interfaces, enums, class inheritance, constants, lookup tables,
/// and `define(...)` bootstrap defaults into `ProjectIndex` using Mago's CST.
pub fn index_php_project_metadata(
    index: &mut ProjectIndex,
    project_dir: Option<&Path>,
    source_file: &str,
    content: &str,
) {
    let arena = LocalArena::new();
    let file_label = if source_file.is_empty() {
        "source.php"
    } else {
        source_file
    };
    let parsed = parse_with_mago(&arena, file_label, content);
    let mut scope = ImportScope::default();
    index_statements(
        parsed.program.statements.as_slice(),
        &parsed,
        &mut scope,
        index,
        project_dir,
        source_file,
    );
}

/// Harvests top-level and conditional `define(...)` constants via Mago CST.
pub fn harvest_php_defines_ast(
    index: &mut ProjectIndex,
    content: &str,
    project_dir: Option<&Path>,
) {
    let arena = LocalArena::new();
    let parsed = parse_with_mago(&arena, "bootstrap.php", content);
    let mut scope = ImportScope::default();
    let mut local_vars = BTreeMap::new();
    harvest_defines_in_stmts(
        parsed.program.statements.as_slice(),
        &parsed,
        &mut scope,
        &mut local_vars,
        index,
        project_dir,
    );
}

fn index_statements<'arena>(
    stmts: &[Statement<'arena>],
    parsed: &ParsedPhp<'arena>,
    scope: &mut ImportScope,
    index: &mut ProjectIndex,
    project_dir: Option<&Path>,
    source_file: &str,
) {
    let mut local_vars: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    for stmt in stmts {
        match stmt {
            Statement::Namespace(ns) => {
                let ns_name = ns
                    .name
                    .as_ref()
                    .map(|id| bytes_str(id.value()).trim_matches('\\').to_string())
                    .unwrap_or_default();
                let mut child_scope = ImportScope::with_namespace(ns_name);
                index_statements(
                    ns.statements().as_slice(),
                    parsed,
                    &mut child_scope,
                    index,
                    project_dir,
                    source_file,
                );
            }
            Statement::Use(u) => scope.ingest_use(u),
            Statement::Interface(iface) => {
                let name = bytes_str(iface.name.value);
                let fqcn = scope.qualify_decl(name);
                let mut methods = BTreeMap::new();
                for member in iface.members.iter() {
                    match member {
                        ClassLikeMember::Method(m) => {
                            let m_name = bytes_str(m.name.value).to_string();
                            let ret = m
                                .return_type_hint
                                .as_ref()
                                .map(|r| format_hint_cst(&r.hint, scope, &parsed.names))
                                .or_else(|| {
                                    parse_docblock_info(docblock_for(parsed, m), scope).return_type
                                });
                            if let Some(rt) = ret {
                                if !rt.is_empty() && rt != "void" {
                                    methods.insert(m_name, rt);
                                }
                            }
                        }
                        ClassLikeMember::Constant(c) => {
                            collect_class_constants(c, &fqcn, name, index, source_file);
                        }
                        _ => {}
                    }
                }
                if !methods.is_empty() {
                    let entry = index.interface_methods.entry(fqcn.clone()).or_default();
                    for (k, v) in &methods {
                        entry.insert(k.clone(), v.clone());
                    }
                    if name != fqcn {
                        let short_entry = index.interface_methods.entry(name.to_string()).or_default();
                        for (k, v) in &methods {
                            short_entry.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                }
            }
            Statement::Enum(en) => {
                let name = bytes_str(en.name.value);
                let fqcn = scope.qualify_decl(name);
                let mut cases = Vec::new();
                for member in en.members.iter() {
                    match member {
                        ClassLikeMember::EnumCase(ec) => match &ec.item {
                            EnumCaseItem::Unit(u) => {
                                let case_name = bytes_str(u.name.value).to_string();
                                cases.push(EnumCaseEntry {
                                    case_name,
                                    value: None,
                                    is_php_enum: true,
                                });
                            }
                            EnumCaseItem::Backed(b) => {
                                let case_name = bytes_str(b.name.value).to_string();
                                let value = eval_php_expr_simple(b.value, &index.constant_defaults);
                                cases.push(EnumCaseEntry {
                                    case_name,
                                    value,
                                    is_php_enum: true,
                                });
                            }
                        },
                        ClassLikeMember::Constant(c) => {
                            collect_class_constants(c, &fqcn, name, index, source_file);
                        }
                        _ => {}
                    }
                }
                if !cases.is_empty() {
                    index.enum_cases.insert(fqcn.clone(), cases.clone());
                    if name != fqcn {
                        index.enum_cases.entry(name.to_string()).or_insert(cases);
                    }
                }
            }
            Statement::Class(cls) => {
                let name = bytes_str(cls.name.value);
                let fqcn = scope.qualify_decl(name);
                if let Some(ext) = &cls.extends {
                    if let Some(parent_ident) = ext.types.first() {
                        let parent_fqcn = resolve_identifier_cst(parent_ident, scope, &parsed.names, false);
                        if !parent_fqcn.is_empty() {
                            index.class_extends.insert(fqcn.clone(), parent_fqcn.clone());
                            if name != fqcn {
                                index.class_extends.entry(name.to_string()).or_insert(parent_fqcn);
                            }
                        }
                    }
                }

                for member in cls.members.iter() {
                    match member {
                        ClassLikeMember::Constant(c) => {
                            collect_class_constants(c, &fqcn, name, index, source_file);
                        }
                        ClassLikeMember::Property(prop) => {
                            collect_property_lookup_tables(prop, index, source_file);
                        }
                        ClassLikeMember::Method(m) => {
                            if let mago_syntax::cst::cst::class_like::method::MethodBody::Concrete(block) = &m.body {
                                collect_lookup_tables_in_stmts(
                                    block.statements.as_slice(),
                                    index,
                                    project_dir,
                                    source_file,
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            Statement::Constant(c) => {
                for item in c.items.iter() {
                    let cname = bytes_str(item.name.value).to_string();
                    let fqn = scope.qualify_decl(&cname);
                    if let Some(val) = eval_php_expr_simple(item.value, &index.constant_defaults) {
                        if let Some(s) = val.as_str() {
                            index.string_constants.insert(fqn, s.to_string());
                            index.string_constants.insert(cname.clone(), s.to_string());
                        }
                        index.constant_defaults.entry(cname).or_insert(val);
                    }
                }
            }
            _ => {
                harvest_defines_in_stmt(
                    stmt,
                    parsed,
                    scope,
                    &mut local_vars,
                    index,
                    project_dir,
                );
                collect_lookup_tables_in_stmts(
                    std::slice::from_ref(stmt),
                    index,
                    project_dir,
                    source_file,
                );
            }
        }
    }
}

fn eval_const_concat_str(
    expr: &Expression<'_>,
    local_strs: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(s) = eval_php_string_literal(expr) {
        return Some(s);
    }
    match expr.unparenthesized() {
        Expression::Binary(bin) if matches!(bin.operator, BinaryOperator::StringConcat(_)) => {
            let l = eval_const_concat_str(bin.lhs, local_strs)?;
            let r = eval_const_concat_str(bin.rhs, local_strs)?;
            Some(format!("{}{}", l, r))
        }
        Expression::Access(mago_syntax::cst::cst::access::Access::ClassConstant(cc)) => {
            if let mago_syntax::cst::cst::class_like::member::ClassLikeConstantSelector::Identifier(
                cid,
            ) = cc.constant
            {
                let cname = bytes_str(cid.value);
                local_strs.get(cname).cloned()
            } else {
                None
            }
        }
        _ => None,
    }
}

fn collect_class_constants(
    c: &ClassLikeConstant<'_>,
    fqcn: &str,
    short: &str,
    index: &mut ProjectIndex,
    source_file: &str,
) {
    let mut local_strs = BTreeMap::new();
    for item in c.items.iter() {
        let name = bytes_str(item.name.value);
        if let Some(s) = eval_const_concat_str(item.value, &local_strs)
            .or_else(|| {
                // Also try resolving against previously indexed constants from same/other files
                if let Expression::Binary(bin) = item.value.unparenthesized() {
                    if matches!(bin.operator, BinaryOperator::StringConcat(_)) {
                        return eval_const_concat_str(item.value, &index.string_constants);
                    }
                }
                None
            })
        {
            local_strs.insert(name.to_string(), s.clone());
            index.string_constants.insert(format!("{}::{}", fqcn, name), s.clone());
            index.string_constants.insert(format!("self::{}", name), s.clone());
            index.string_constants.insert(format!("static::{}", name), s.clone());
            if short != fqcn {
                index.string_constants.insert(format!("{}::{}", short, name), s.clone());
            }
            index.string_constants.insert(name.to_string(), s);
        }
        let keys = extract_array_keys_from_expr(item.value, 4);
        if !keys.is_empty() {
            record_lookup_keys(index, source_file, name, keys);
        }
    }
}

fn collect_property_lookup_tables(prop: &Property<'_>, index: &mut ProjectIndex, source_file: &str) {
    match prop {
        Property::Plain(p) => {
            for item in p.items.iter() {
                if let PropertyItem::Concrete(c) = item {
                    let pname = bytes_str(c.variable.name).trim_start_matches('$');
                    let keys = extract_array_keys_from_expr(c.value, 4);
                    if !keys.is_empty() {
                        record_lookup_keys(index, source_file, pname, keys);
                    }
                }
            }
        }
        Property::Hooked(h) => {
            if let PropertyItem::Concrete(c) = &h.item {
                let pname = bytes_str(c.variable.name).trim_start_matches('$');
                let keys = extract_array_keys_from_expr(c.value, 4);
                if !keys.is_empty() {
                    record_lookup_keys(index, source_file, pname, keys);
                }
            }
        }
    }
}

fn collect_lookup_tables_in_stmts<'arena>(
    stmts: &[Statement<'arena>],
    index: &mut ProjectIndex,
    project_dir: Option<&Path>,
    source_file: &str,
) {
    let mut var_keys: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for stmt in stmts {
        scan_stmt_for_lookups(stmt, index, project_dir, source_file, &mut var_keys);
    }
}

fn scan_stmt_for_lookups<'arena>(
    stmt: &Statement<'arena>,
    index: &mut ProjectIndex,
    project_dir: Option<&Path>,
    source_file: &str,
    var_keys: &mut BTreeMap<String, Vec<String>>,
) {
    match stmt {
        Statement::Block(b) => {
            for s in b.statements.iter() {
                scan_stmt_for_lookups(s, index, project_dir, source_file, var_keys);
            }
        }
        Statement::If(i) => match &i.body {
            IfBody::Statement(body) => {
                scan_stmt_for_lookups(body.statement, index, project_dir, source_file, var_keys);
                for ei in body.else_if_clauses.iter() {
                    scan_stmt_for_lookups(ei.statement, index, project_dir, source_file, var_keys);
                }
                if let Some(el) = &body.else_clause {
                    scan_stmt_for_lookups(el.statement, index, project_dir, source_file, var_keys);
                }
            }
            IfBody::ColonDelimited(body) => {
                for s in body.statements.iter() {
                    scan_stmt_for_lookups(s, index, project_dir, source_file, var_keys);
                }
                for ei in body.else_if_clauses.iter() {
                    for s in ei.statements.iter() {
                        scan_stmt_for_lookups(s, index, project_dir, source_file, var_keys);
                    }
                }
                if let Some(el) = &body.else_clause {
                    for s in el.statements.iter() {
                        scan_stmt_for_lookups(s, index, project_dir, source_file, var_keys);
                    }
                }
            }
        },
        Statement::Try(t) => {
            for s in t.block.statements.iter() {
                scan_stmt_for_lookups(s, index, project_dir, source_file, var_keys);
            }
            for c in t.catch_clauses.iter() {
                for s in c.block.statements.iter() {
                    scan_stmt_for_lookups(s, index, project_dir, source_file, var_keys);
                }
            }
            if let Some(fin) = &t.finally_clause {
                for s in fin.block.statements.iter() {
                    scan_stmt_for_lookups(s, index, project_dir, source_file, var_keys);
                }
            }
        }
        Statement::Expression(es) => {
            if let Expression::Assignment(assign) = es.expression {
                if let Expression::Variable(mago_syntax::cst::cst::variable::Variable::Direct(dv)) = assign.lhs {
                    let vname = bytes_str(dv.name).trim_start_matches('$').to_string();
                    let mut keys = extract_array_keys_from_expr(assign.rhs, 4);
                    if keys.is_empty() {
                        if let Some(req_rel) = extract_require_dir_relative(assign.rhs) {
                            keys = load_php_array_keys_from_require(project_dir, source_file, &req_rel);
                        }
                    }
                    if !keys.is_empty() {
                        record_lookup_keys(index, source_file, &vname, keys.clone());
                        var_keys.insert(vname, keys);
                    }
                } else if let Expression::Access(mago_syntax::cst::cst::access::Access::Property(pa)) = assign.lhs {
                    if let Expression::Variable(mago_syntax::cst::cst::variable::Variable::Direct(obj)) = pa.object {
                        if bytes_str(obj.name) == "$this" {
                            if let mago_syntax::cst::cst::class_like::member::ClassLikeMemberSelector::Identifier(id) = pa.property {
                                let prop_name = bytes_str(id.value);
                                if let Expression::Variable(mago_syntax::cst::cst::variable::Variable::Direct(rhs_v)) = assign.rhs {
                                    let rname = bytes_str(rhs_v.name).trim_start_matches('$');
                                    if let Some(keys) = var_keys.get(rname).cloned() {
                                        record_lookup_keys(index, source_file, prop_name, keys);
                                    }
                                } else {
                                    let mut keys = extract_array_keys_from_expr(assign.rhs, 4);
                                    if keys.is_empty() {
                                        if let Some(req_rel) = extract_require_dir_relative(assign.rhs) {
                                            keys = load_php_array_keys_from_require(project_dir, source_file, &req_rel);
                                        }
                                    }
                                    if !keys.is_empty() {
                                        record_lookup_keys(index, source_file, prop_name, keys);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn record_lookup_keys(index: &mut ProjectIndex, source_file: &str, name: &str, keys: Vec<String>) {
    if name.is_empty() || keys.is_empty() {
        return;
    }
    let norm = source_file.replace('\\', "/");
    let scoped = index.scoped_lookup_table_keys.entry((norm, name.to_string())).or_default();
    for k in &keys {
        if !scoped.contains(k) {
            scoped.push(k.clone());
        }
    }
    let global = index.lookup_table_keys.entry(name.to_string()).or_default();
    for k in keys {
        if !global.contains(&k) {
            global.push(k);
        }
    }
}

fn extract_require_dir_relative(expr: &Expression<'_>) -> Option<String> {
    let target = match expr {
        Expression::Construct(mago_syntax::cst::cst::construct::Construct::Require(r)) => r.value,
        Expression::Construct(mago_syntax::cst::cst::construct::Construct::RequireOnce(r)) => r.value,
        _ => return None,
    };
    if let Expression::Binary(bin) = target.unparenthesized() {
        if matches!(bin.operator, BinaryOperator::StringConcat(_))
            && matches!(bin.lhs.unparenthesized(), Expression::MagicConstant(mago_syntax::cst::cst::magic_constant::MagicConstant::Directory(_)))
        {
            return eval_php_string_literal(bin.rhs);
        }
    }
    None
}

fn load_php_array_keys_from_require(
    project_dir: Option<&Path>,
    source_file: &str,
    rel_req: &str,
) -> Vec<String> {
    let Some(root_dir) = project_dir else {
        return Vec::new();
    };
    let rel = rel_req.trim_start_matches('/');
    let base_dir = root_dir
        .join(source_file)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| root_dir.to_path_buf());
    let req_path = base_dir.join(rel);
    let Ok(req_content) = std::fs::read_to_string(&req_path) else {
        return Vec::new();
    };
    let arena = LocalArena::new();
    let parsed = parse_with_mago(&arena, &req_path.to_string_lossy(), &req_content);
    let mut keys = Vec::new();
    for stmt in parsed.program.statements.iter() {
        if let Statement::Return(ret) = stmt {
            if let Some(val) = ret.value {
                for k in extract_array_keys_from_expr(val, 4) {
                    if !keys.contains(&k) {
                        keys.push(k);
                        if keys.len() >= 4 {
                            break;
                        }
                    }
                }
            }
        }
    }
    keys
}

fn extract_array_keys_from_expr(expr: &Expression<'_>, limit: usize) -> Vec<String> {
    let elements = match expr.unparenthesized() {
        Expression::Array(a) => Some(a.elements.iter()),
        Expression::LegacyArray(a) => Some(a.elements.iter()),
        _ => None,
    };
    let Some(elems) = elements else {
        return Vec::new();
    };
    let items: Vec<&ArrayElement<'_>> = elems.collect();
    let mut keys = Vec::new();
    let mut has_kv = false;
    for elem in &items {
        if let ArrayElement::KeyValue(kv) = elem {
            has_kv = true;
            let k_opt = eval_php_string_literal(kv.key).or_else(|| {
                if let Expression::Literal(mago_syntax::cst::cst::literal::Literal::Integer(i)) =
                    kv.key.unparenthesized()
                {
                    i.value.map(|u| u.to_string())
                } else {
                    None
                }
            });
            if let Some(k) = k_opt {
                if !k.is_empty() && k.len() <= 32 && !keys.contains(&k) {
                    keys.push(k);
                    if keys.len() >= limit {
                        break;
                    }
                }
            }
        }
    }
    if !has_kv && keys.is_empty() {
        for elem in &items {
            if let ArrayElement::Value(v) = elem {
                let val_opt = eval_php_string_literal(v.value).or_else(|| {
                    if let Expression::Literal(mago_syntax::cst::cst::literal::Literal::Integer(
                        i,
                    )) = v.value.unparenthesized()
                    {
                        i.value.map(|u| u.to_string())
                    } else {
                        None
                    }
                });
                if let Some(val) = val_opt {
                    if !val.is_empty() && val.len() <= 32 && !keys.contains(&val) {
                        keys.push(val);
                        if keys.len() >= limit {
                            break;
                        }
                    }
                }
            }
        }
    }
    keys
}

fn harvest_defines_in_stmts<'arena>(
    stmts: &[Statement<'arena>],
    parsed: &ParsedPhp<'arena>,
    scope: &mut ImportScope,
    local_vars: &mut BTreeMap<String, serde_json::Value>,
    index: &mut ProjectIndex,
    project_dir: Option<&Path>,
) {
    for stmt in stmts {
        harvest_defines_in_stmt(stmt, parsed, scope, local_vars, index, project_dir);
    }
}

fn harvest_defines_in_stmt<'arena>(
    stmt: &Statement<'arena>,
    parsed: &ParsedPhp<'arena>,
    scope: &mut ImportScope,
    local_vars: &mut BTreeMap<String, serde_json::Value>,
    index: &mut ProjectIndex,
    project_dir: Option<&Path>,
) {
    match stmt {
        Statement::Namespace(ns) => {
            let ns_name = ns
                .name
                .as_ref()
                .map(|id| bytes_str(id.value()).trim_matches('\\').to_string())
                .unwrap_or_default();
            let mut child = ImportScope::with_namespace(ns_name);
            harvest_defines_in_stmts(
                ns.statements().as_slice(),
                parsed,
                &mut child,
                local_vars,
                index,
                project_dir,
            );
        }
        Statement::Use(u) => scope.ingest_use(u),
        Statement::Block(b) => harvest_defines_in_stmts(
            b.statements.as_slice(),
            parsed,
            scope,
            local_vars,
            index,
            project_dir,
        ),
        Statement::If(i) => match &i.body {
            IfBody::Statement(b) => {
                harvest_defines_in_stmt(b.statement, parsed, scope, local_vars, index, project_dir);
                for ei in b.else_if_clauses.iter() {
                    harvest_defines_in_stmt(ei.statement, parsed, scope, local_vars, index, project_dir);
                }
                if let Some(el) = &b.else_clause {
                    harvest_defines_in_stmt(el.statement, parsed, scope, local_vars, index, project_dir);
                }
            }
            IfBody::ColonDelimited(b) => {
                harvest_defines_in_stmts(b.statements.as_slice(), parsed, scope, local_vars, index, project_dir);
                for ei in b.else_if_clauses.iter() {
                    harvest_defines_in_stmts(ei.statements.as_slice(), parsed, scope, local_vars, index, project_dir);
                }
                if let Some(el) = &b.else_clause {
                    harvest_defines_in_stmts(el.statements.as_slice(), parsed, scope, local_vars, index, project_dir);
                }
            }
        },
        Statement::Expression(es) => {
            if let Expression::Assignment(assign) = es.expression {
                if let Expression::Variable(mago_syntax::cst::cst::variable::Variable::Direct(dv)) = assign.lhs {
                    let vname = bytes_str(dv.name).trim_start_matches('$').to_string();
                    if let Some(v) = eval_define_expr_cst(assign.rhs, &index.constant_defaults, local_vars, project_dir) {
                        local_vars.insert(vname, v);
                    }
                }
            }
            scan_expr_for_define(es.expression, parsed, &mut index.constant_defaults, local_vars, project_dir);
        }
        _ => {}
    }
}

fn scan_expr_for_define<'arena>(
    expr: &Expression<'arena>,
    parsed: &ParsedPhp<'arena>,
    known: &mut BTreeMap<String, serde_json::Value>,
    local_vars: &BTreeMap<String, serde_json::Value>,
    project_dir: Option<&Path>,
) {
    match expr.unparenthesized() {
        Expression::Call(mago_syntax::cst::cst::call::Call::Function(fc)) => {
            if let Expression::Identifier(id) = fc.function.unparenthesized() {
                if bytes_str(id.last_segment()).eq_ignore_ascii_case("define") {
                    let args: Vec<_> = fc.argument_list.arguments.iter().collect();
                    if args.len() >= 2 {
                        let name_expr = match args[0] {
                            mago_syntax::cst::cst::argument::Argument::Positional(p) => p.value,
                            mago_syntax::cst::cst::argument::Argument::Named(n) => n.value,
                        };
                        let val_expr = match args[1] {
                            mago_syntax::cst::cst::argument::Argument::Positional(p) => p.value,
                            mago_syntax::cst::cst::argument::Argument::Named(n) => n.value,
                        };
                        if let Some(cname) = eval_php_string_literal(name_expr) {
                            if is_valid_define_name(&cname) {
                                if let Some(val) = eval_define_expr_cst(val_expr, known, local_vars, project_dir) {
                                    known.entry(cname).or_insert(val);
                                }
                            }
                        }
                    }
                }
            }
        }
        Expression::Conditional(c) => {
            scan_expr_for_define(c.condition, parsed, known, local_vars, project_dir);
            if let Some(t) = c.then {
                scan_expr_for_define(t, parsed, known, local_vars, project_dir);
            }
            scan_expr_for_define(c.r#else, parsed, known, local_vars, project_dir);
        }
        Expression::Binary(b) => {
            scan_expr_for_define(b.lhs, parsed, known, local_vars, project_dir);
            scan_expr_for_define(b.rhs, parsed, known, local_vars, project_dir);
        }
        _ => {}
    }
}

fn is_valid_define_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    (2..=65).contains(&bytes.len())
        && bytes[0].is_ascii_uppercase()
        && bytes.iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

pub fn eval_php_string_literal(expr: &Expression<'_>) -> Option<String> {
    match expr.unparenthesized() {
        Expression::Literal(Literal::String(s)) => {
            if let Some(val) = s.value {
                return Some(bytes_str(val).to_string());
            }
            let raw = bytes_str(s.raw);
            if raw.len() >= 2 {
                Some(raw[1..raw.len() - 1].replace("\\\\", "\\"))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn eval_php_expr_simple(
    expr: &Expression<'_>,
    known: &BTreeMap<String, serde_json::Value>,
) -> Option<serde_json::Value> {
    eval_define_expr_cst(expr, known, &BTreeMap::new(), None)
}

fn eval_define_expr_cst(
    expr: &Expression<'_>,
    known: &BTreeMap<String, serde_json::Value>,
    local_vars: &BTreeMap<String, serde_json::Value>,
    project_dir: Option<&Path>,
) -> Option<serde_json::Value> {
    match expr.unparenthesized() {
        Expression::Literal(lit) => match lit {
            Literal::String(_) => eval_php_string_literal(expr).map(serde_json::Value::String),
            Literal::Integer(i) => i
                .value
                .and_then(|u| i64::try_from(u).ok())
                .map(|n| serde_json::json!(n)),
            Literal::Float(f) => f
                .value
                .into_inner()
                .is_finite()
                .then(|| serde_json::json!(f.value.into_inner())),
            Literal::True(_) => Some(serde_json::Value::Bool(true)),
            Literal::False(_) => Some(serde_json::Value::Bool(false)),
            Literal::Null(_) => Some(serde_json::Value::Null),
        },
        Expression::UnaryPrefix(u) => {
            let inner = eval_define_expr_cst(u.operand, known, local_vars, project_dir)?;
            match u.operator {
                UnaryPrefixOperator::Negation(_) => {
                    if let Some(i) = inner.as_i64() {
                        Some(serde_json::json!(-i))
                    } else if let Some(f) = inner.as_f64() {
                        Some(serde_json::json!(-f))
                    } else {
                        None
                    }
                }
                UnaryPrefixOperator::Plus(_) => Some(inner),
                _ => None,
            }
        }
        Expression::ConstantAccess(ca) => {
            let name = bytes_str(ca.name.value()).trim_start_matches('\\');
            if name == "DIRECTORY_SEPARATOR" {
                Some(serde_json::Value::String("/".to_string()))
            } else {
                known.get(name).cloned()
            }
        }
        Expression::MagicConstant(mc) => match mc {
            mago_syntax::cst::cst::magic_constant::MagicConstant::Directory(_) => {
                let base = project_dir
                    .map(|p| p.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string())
                    .unwrap_or_else(|| "/tmp/autotest".to_string());
                Some(serde_json::Value::String(base))
            }
            _ => None,
        },
        Expression::Variable(mago_syntax::cst::cst::variable::Variable::Direct(dv)) => {
            let vname = bytes_str(dv.name).trim_start_matches('$');
            local_vars.get(vname).cloned()
        }
        Expression::Call(mago_syntax::cst::cst::call::Call::Function(fc)) => {
            if let Expression::Identifier(id) = fc.function.unparenthesized() {
                let fname = bytes_str(id.last_segment());
                if fname.eq_ignore_ascii_case("microtime") {
                    return Some(serde_json::json!(1700000000.0));
                }
                if fname.eq_ignore_ascii_case("dirname") {
                    let base = project_dir
                        .map(|p| p.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string())
                        .unwrap_or_else(|| "/tmp/autotest".to_string());
                    return Some(serde_json::Value::String(base));
                }
            }
            None
        }
        Expression::Binary(bin) => {
            if matches!(bin.operator, BinaryOperator::StringConcat(_)) {
                let lhs = eval_define_expr_cst(bin.lhs, known, local_vars, project_dir);
                let rhs = eval_define_expr_cst(bin.rhs, known, local_vars, project_dir);
                if let (Some(l), Some(r)) = (lhs, rhs) {
                    let ls = value_as_concat_str(&l)?;
                    let rs = value_as_concat_str(&r)?;
                    return Some(serde_json::Value::String(format!("{}{}", ls, rs)));
                }
            }
            None
        }
        Expression::Array(arr) => eval_array_elements_cst(arr.elements.iter(), known, local_vars, project_dir),
        Expression::LegacyArray(arr) => eval_array_elements_cst(arr.elements.iter(), known, local_vars, project_dir),
        _ => None,
    }
}

fn value_as_concat_str(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn eval_array_elements_cst<'a, I>(
    elems: I,
    known: &BTreeMap<String, serde_json::Value>,
    local_vars: &BTreeMap<String, serde_json::Value>,
    project_dir: Option<&Path>,
) -> Option<serde_json::Value>
where
    I: Iterator<Item = &'a ArrayElement<'a>>,
{
    let items: Vec<&ArrayElement<'a>> = elems.collect();
    if items.is_empty() {
        return Some(serde_json::json!([]));
    }
    let has_kv = items.iter().any(|e| matches!(e, ArrayElement::KeyValue(_)));
    if has_kv {
        let mut map = serde_json::Map::new();
        for elem in items {
            if let ArrayElement::KeyValue(kv) = elem {
                if let Some(k) = eval_php_string_literal(kv.key) {
                    let v = eval_define_expr_cst(kv.value, known, local_vars, project_dir)
                        .unwrap_or(serde_json::Value::String("test".to_string()));
                    map.insert(k, v);
                }
            }
        }
        Some(serde_json::Value::Object(map))
    } else {
        let mut arr = Vec::new();
        for elem in items {
            if let ArrayElement::Value(v) = elem {
                if let Some(val) = eval_define_expr_cst(v.value, known, local_vars, project_dir) {
                    arr.push(val);
                }
            }
        }
        Some(serde_json::Value::Array(arr))
    }
}
