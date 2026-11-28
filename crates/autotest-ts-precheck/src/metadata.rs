use std::collections::BTreeMap;

use autotest_core::{EnumCaseEntry, ProjectIndex};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    BindingPattern, Class, Declaration, Expression, ObjectPropertyKind, PropertyKey, Statement,
    TSEnumDeclaration, TSEnumMemberName, TSInterfaceDeclaration, TSLiteral, TSMethodSignatureKind,
    TSSignature, TSType, TSTypeAliasDeclaration, TSTypeName, TSTypeOperatorOperator,
    UnaryOperator,
};

use crate::ast_extract::format_ts_type;
use crate::oxc_parse::parse_with_oxc;

/// Populate `ProjectIndex` metadata directly from an Oxc AST for any TS/JS source file.
pub fn index_ts_project_metadata(index: &mut ProjectIndex, source_file: &str, content: &str) {
    let norm_file = source_file.replace('\\', "/");
    let allocator = Allocator::default();
    let Ok(parsed) = parse_with_oxc(&allocator, Some(source_file), content) else {
        return;
    };

    let mut pending_const_refs: Vec<(String, String, bool)> = Vec::new();

    for stmt in &parsed.program.body {
        match stmt {
            Statement::ExportDeclaration(exp) => {
                visit_decl(
                    index,
                    &norm_file,
                    content,
                    &exp.declaration,
                    true,
                    &mut pending_const_refs,
                );
            }
            Statement::ExportDefaultDeclaration(exp) => {
                if let oxc_ast::ast::ExportDefaultDeclarationKind::ClassDeclaration(cls) =
                    &exp.declaration
                {
                    index_class_extends(index, cls, content);
                }
            }
            _ => {
                if let Some(decl) = stmt.as_declaration() {
                    visit_decl(
                        index,
                        &norm_file,
                        content,
                        decl,
                        false,
                        &mut pending_const_refs,
                    );
                }
            }
        }
    }

    for (alias_name, obj_name, is_keyof) in pending_const_refs {
        index
            .const_union_refs
            .insert(alias_name.clone(), (obj_name.clone(), is_keyof));
        let map = if is_keyof {
            &index.const_object_keys
        } else {
            &index.const_object_values
        };
        if let Some(vals) = map.get(&obj_name) {
            index.literal_type_aliases.insert(alias_name, vals.clone());
        }
    }
}

fn visit_decl(
    index: &mut ProjectIndex,
    norm_file: &str,
    source: &str,
    decl: &Declaration<'_>,
    is_exported: bool,
    pending_const_refs: &mut Vec<(String, String, bool)>,
) {
    match decl {
        Declaration::TSEnumDeclaration(en) => index_enum(index, en),
        Declaration::TSTypeAliasDeclaration(alias) => {
            index_type_alias(index, alias, pending_const_refs);
        }
        Declaration::TSInterfaceDeclaration(iface) => index_interface(index, iface, source),
        Declaration::ClassDeclaration(cls) => index_class_extends(index, cls, source),
        Declaration::VariableDeclaration(var_decl) => {
            for d in &var_decl.declarations {
                let BindingPattern::BindingIdentifier(id) = &d.id else {
                    continue;
                };
                let name = id.name.as_str();
                let Some(init) = &d.init else {
                    continue;
                };
                index_variable_init(index, norm_file, name, init, is_exported);
            }
        }
        _ => {}
    }
}

fn index_enum(index: &mut ProjectIndex, en: &TSEnumDeclaration<'_>) {
    let enum_name = en.id.name.to_string();
    let mut entries = Vec::new();
    let mut next_num: i64 = 0;

    for member in &en.body.members {
        let case_name = match &member.id {
            TSEnumMemberName::Identifier(id) => id.name.to_string(),
            TSEnumMemberName::String(s) | TSEnumMemberName::ComputedString(s) => {
                s.value.as_str().unwrap_or("").to_string()
            }
            TSEnumMemberName::ComputedTemplateString(_) => continue,
        };
        let value = match &member.initializer {
            Some(expr) => match eval_literal_expr(expr) {
                Some(serde_json::Value::Number(n)) => {
                    if let Some(i) = n.as_i64() {
                        next_num = i + 1;
                    }
                    serde_json::Value::Number(n)
                }
                Some(v) => v,
                None => {
                    let v = serde_json::json!(next_num);
                    next_num += 1;
                    v
                }
            },
            None => {
                let v = serde_json::json!(next_num);
                next_num += 1;
                v
            }
        };
        entries.push(EnumCaseEntry {
            case_name,
            value: Some(value),
            is_php_enum: false,
        });
        if entries.len() >= 6 {
            break;
        }
    }

    if !entries.is_empty() {
        index.enum_cases.insert(enum_name, entries);
    }
}

fn index_type_alias(
    index: &mut ProjectIndex,
    alias: &TSTypeAliasDeclaration<'_>,
    pending_const_refs: &mut Vec<(String, String, bool)>,
) {
    let alias_name = alias.id.name.to_string();
    match &alias.type_annotation {
        TSType::TSTypeOperatorType(op) if op.operator == TSTypeOperatorOperator::Keyof => {
            if let TSType::TSTypeQuery(q) = unwrap_paren_type(&op.type_annotation) {
                if let Some(obj_name) = ts_type_query_name(&q.expr_name) {
                    pending_const_refs.push((alias_name, obj_name, true));
                }
            }
        }
        TSType::TSIndexedAccessType(acc) => {
            if let TSType::TSTypeQuery(obj_q) = unwrap_paren_type(&acc.object_type) {
                if let TSType::TSTypeOperatorType(idx_op) = unwrap_paren_type(&acc.index_type) {
                    if idx_op.operator == TSTypeOperatorOperator::Keyof {
                        if let TSType::TSTypeQuery(idx_q) = unwrap_paren_type(&idx_op.type_annotation)
                        {
                            let o1 = ts_type_query_name(&obj_q.expr_name);
                            let o2 = ts_type_query_name(&idx_q.expr_name);
                            if let (Some(n1), Some(n2)) = (o1, o2) {
                                if n1 == n2 {
                                    pending_const_refs.push((alias_name, n1, false));
                                }
                            }
                        }
                    }
                }
            }
        }
        TSType::TSUnionType(u) => {
            let mut literal_vals = Vec::new();
            let mut all_lits = true;
            for arm in &u.types {
                if let Some(v) = eval_ts_literal_type(unwrap_paren_type(arm)) {
                    literal_vals.push(v);
                } else {
                    all_lits = false;
                    break;
                }
            }
            if all_lits && literal_vals.len() >= 2 {
                literal_vals.truncate(6);
                index.literal_type_aliases.insert(alias_name, literal_vals);
                return;
            }

            let mut arms: Vec<serde_json::Map<String, serde_json::Value>> = Vec::new();
            for arm in &u.types {
                if let TSType::TSTypeLiteral(lit) = unwrap_paren_type(arm) {
                    let mut obj = serde_json::Map::new();
                    for sig in &lit.members {
                        if let TSSignature::TSPropertySignature(prop) = sig {
                            let Some(key) = property_key_name(&prop.key) else {
                                continue;
                            };
                            if let Some(ann) = &prop.type_annotation {
                                if let Some(val) =
                                    eval_ts_literal_type(unwrap_paren_type(&ann.type_annotation))
                                {
                                    obj.insert(key, val);
                                } else {
                                    let mapped = synth_placeholder_for_tstype(&ann.type_annotation);
                                    if !prop.optional || obj.len() < 4 {
                                        obj.insert(key, mapped);
                                    }
                                }
                            }
                        }
                    }
                    if !obj.is_empty() {
                        arms.push(obj);
                    }
                }
            }
            if arms.len() >= 2 {
                arms.truncate(6);
                index.discriminated_unions.insert(alias_name, arms);
            }
        }
        _ => {}
    }
}

fn index_interface(index: &mut ProjectIndex, iface: &TSInterfaceDeclaration<'_>, source: &str) {
    let iface_name = iface.id.name.to_string();
    let mut methods = BTreeMap::new();
    for sig in &iface.body.body {
        if let TSSignature::TSMethodSignature(m) = sig {
            if m.kind != TSMethodSignatureKind::Method {
                continue;
            }
            let Some(m_name) = property_key_name(&m.key) else {
                continue;
            };
            if let Some(rt) = &m.return_type {
                methods.insert(m_name, format_ts_type(&rt.type_annotation, source));
            }
        }
    }
    if !methods.is_empty() {
        index.interface_methods.insert(iface_name, methods);
    }
}

fn index_class_extends(index: &mut ProjectIndex, cls: &Class<'_>, source: &str) {
    let Some(id) = &cls.id else {
        return;
    };
    let Some(heritage) = cls.heritage.as_ref() else {
        return;
    };
    let parent = match &heritage.expression {
        Expression::Identifier(r) => r.name.to_string(),
        Expression::StaticMemberExpression(s) => s.span.source_text(source).to_string(),
        _ => return,
    };
    if !parent.is_empty() {
        index.class_extends.insert(id.name.to_string(), parent);
    }
}

fn index_variable_init(
    index: &mut ProjectIndex,
    norm_file: &str,
    name: &str,
    init: &Expression<'_>,
    is_exported: bool,
) {
    let (inner_expr, is_as_const) = unwrap_as_const(init);
    match inner_expr {
        Expression::StringLiteral(s) if is_exported => {
            if name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                if let Some(sv) = s.value.as_str() {
                    index
                        .string_constants
                        .insert(name.to_string(), sv.to_string());
                }
            }
        }
        Expression::ObjectExpression(obj) => {
            let mut lookup_keys = Vec::new();
            let mut const_keys = Vec::new();
            let mut const_vals = Vec::new();
            let is_upper_obj = is_exported
                && name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');

            for prop in &obj.properties {
                let ObjectPropertyKind::ObjectProperty(p) = prop else {
                    continue;
                };
                let Some(k) = property_key_name(&p.key) else {
                    continue;
                };
                if lookup_keys.len() < 4 && k.len() <= 32 && !lookup_keys.contains(&k) {
                    lookup_keys.push(k.clone());
                }
                if is_as_const {
                    if const_keys.len() < 6 {
                        const_keys.push(serde_json::json!(k));
                    }
                    if let Some(v) = eval_literal_expr(&p.value) {
                        if const_vals.len() < 6 && !const_vals.contains(&v) {
                            const_vals.push(v);
                        }
                    }
                }
                if is_upper_obj {
                    if let Expression::StringLiteral(s) = &p.value {
                        if k.chars()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                        {
                            if let Some(sv) = s.value.as_str() {
                                index
                                    .string_constants
                                    .insert(format!("{}.{}", name, k), sv.to_string());
                            }
                        }
                    }
                }
            }
            if !lookup_keys.is_empty() {
                index
                    .scoped_lookup_table_keys
                    .insert((norm_file.to_string(), name.to_string()), lookup_keys.clone());
                index.lookup_table_keys.insert(name.to_string(), lookup_keys);
            }
            if is_as_const {
                if const_vals.len() >= 2 {
                    index
                        .const_object_values
                        .insert(name.to_string(), const_vals);
                }
                if const_keys.len() >= 2 {
                    index.const_object_keys.insert(name.to_string(), const_keys);
                }
            }
        }
        Expression::NewExpression(ne) => {
            let Expression::Identifier(callee) = &ne.callee else {
                return;
            };
            let cname = callee.name.as_str();
            if (cname == "Map" || cname == "Set") && !ne.arguments.is_empty() {
                if let Some(Expression::ArrayExpression(arr)) = ne.arguments[0].as_expression() {
                    let mut keys = Vec::new();
                    for elem in &arr.elements {
                        let Some(elem_expr) = elem.as_expression() else {
                            continue;
                        };
                        let key_str = if cname == "Map" {
                            match elem_expr {
                                Expression::ArrayExpression(pair) => pair
                                    .elements
                                    .first()
                                    .and_then(|e| e.as_expression())
                                    .and_then(string_lit_of),
                                _ => None,
                            }
                        } else {
                            string_lit_of(elem_expr)
                        };
                        if let Some(ks) = key_str {
                            if !keys.contains(&ks) {
                                keys.push(ks);
                                if keys.len() >= 4 {
                                    break;
                                }
                            }
                        }
                    }
                    if !keys.is_empty() {
                        index
                            .scoped_lookup_table_keys
                            .insert((norm_file.to_string(), name.to_string()), keys.clone());
                        index.lookup_table_keys.insert(name.to_string(), keys);
                    }
                }
            }
        }
        _ => {}
    }
}

fn unwrap_as_const<'a>(expr: &'a Expression<'a>) -> (&'a Expression<'a>, bool) {
    match expr {
        Expression::TSAsExpression(a) => {
            let is_const_ref = matches!(
                &a.type_annotation,
                TSType::TSTypeReference(r)
                    if matches!(&r.type_name, TSTypeName::IdentifierReference(id) if id.name == "const")
            );
            let (inner, child_const) = unwrap_as_const(&a.expression);
            (inner, is_const_ref || child_const)
        }
        Expression::TSSatisfiesExpression(s) => {
            let is_const_ref = matches!(
                &s.type_annotation,
                TSType::TSTypeReference(r)
                    if matches!(&r.type_name, TSTypeName::IdentifierReference(id) if id.name == "const")
            );
            let (inner, child_const) = unwrap_as_const(&s.expression);
            (inner, is_const_ref || child_const)
        }
        Expression::ParenthesizedExpression(p) => unwrap_as_const(&p.expression),
        _ => (expr, false),
    }
}

fn unwrap_paren_type<'a>(ty: &'a TSType<'a>) -> &'a TSType<'a> {
    match ty {
        TSType::TSParenthesizedType(p) => unwrap_paren_type(&p.type_annotation),
        _ => ty,
    }
}

fn ts_type_query_name(qn: &oxc_ast::ast::TSTypeQueryExprName<'_>) -> Option<String> {
    match qn {
        oxc_ast::ast::TSTypeQueryExprName::IdentifierReference(id) => Some(id.name.to_string()),
        oxc_ast::ast::TSTypeQueryExprName::QualifiedName(q) => Some(q.right.name.to_string()),
        _ => None,
    }
}

fn property_key_name(key: &PropertyKey<'_>) -> Option<String> {
    match key {
        PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
        PropertyKey::StringLiteral(s) => s.value.as_str().map(|v| v.to_string()),
        PropertyKey::NumericLiteral(n) => Some(n.raw.as_ref().map(|r| r.to_string()).unwrap_or_else(|| n.value.to_string())),
        _ => None,
    }
}

fn string_lit_of(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::StringLiteral(s) => {
            let v = s.value.as_str()?;
            if !v.is_empty() && v.len() <= 32 {
                Some(v.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(crate) fn eval_literal_expr(expr: &Expression<'_>) -> Option<serde_json::Value> {
    match expr {
        Expression::StringLiteral(s) => s.value.as_str().map(|v| serde_json::json!(v)),
        Expression::NumericLiteral(n) => {
            if n.value.fract() == 0.0 && n.value.abs() <= (i64::MAX as f64) {
                Some(serde_json::json!(n.value as i64))
            } else {
                Some(serde_json::json!(n.value))
            }
        }
        Expression::BooleanLiteral(b) => Some(serde_json::json!(b.value)),
        Expression::NullLiteral(_) => Some(serde_json::Value::Null),
        Expression::ArrayExpression(arr) if arr.elements.is_empty() => Some(serde_json::json!([])),
        Expression::ObjectExpression(obj) if obj.properties.is_empty() => {
            Some(serde_json::json!({}))
        }
        Expression::UnaryExpression(u) if u.operator == UnaryOperator::UnaryNegation => {
            if let Expression::NumericLiteral(n) = &u.argument {
                let v = -n.value;
                if v.fract() == 0.0 && v.abs() <= (i64::MAX as f64) {
                    return Some(serde_json::json!(v as i64));
                }
                return Some(serde_json::json!(v));
            }
            None
        }
        Expression::TSAsExpression(a) => eval_literal_expr(&a.expression),
        Expression::ParenthesizedExpression(p) => eval_literal_expr(&p.expression),
        _ => None,
    }
}

fn eval_ts_literal_type(ty: &TSType<'_>) -> Option<serde_json::Value> {
    match ty {
        TSType::TSLiteralType(lit) => match &lit.literal {
            TSLiteral::StringLiteral(s) => s.value.as_str().map(|v| serde_json::json!(v)),
            TSLiteral::NumericLiteral(n) => {
                if n.value.fract() == 0.0 {
                    Some(serde_json::json!(n.value as i64))
                } else {
                    Some(serde_json::json!(n.value))
                }
            }
            TSLiteral::BooleanLiteral(b) => Some(serde_json::json!(b.value)),
            TSLiteral::UnaryExpression(u) if u.operator == UnaryOperator::UnaryNegation => {
                if let Expression::NumericLiteral(n) = &u.argument {
                    if n.value.fract() == 0.0 {
                        Some(serde_json::json!((-n.value) as i64))
                    } else {
                        Some(serde_json::json!(-n.value))
                    }
                } else {
                    None
                }
            }
            _ => None,
        },
        _ => None,
    }
}

fn synth_placeholder_for_tstype(ty: &TSType<'_>) -> serde_json::Value {
    match ty {
        TSType::TSStringKeyword(_) => serde_json::json!("test_value"),
        TSType::TSNumberKeyword(_) => serde_json::json!(1),
        TSType::TSBooleanKeyword(_) => serde_json::json!(true),
        TSType::TSNullKeyword(_) => serde_json::Value::Null,
        TSType::TSArrayType(_) => serde_json::json!([]),
        TSType::TSTypeLiteral(_) => serde_json::json!({}),
        _ => serde_json::json!("test_value"),
    }
}
