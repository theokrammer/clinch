use std::collections::{BTreeMap, HashMap};

use autotest_core::{DetectedSideEffect, FactorySignature, ParameterDefinition};
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_semantic::Semantic;
use oxc_span::GetSpan;

use crate::metadata::eval_literal_expr;
use crate::oxc_parse::{apply_jsdoc_param_types, parse_with_oxc, LineIndex};
use crate::semantic_constraints::{
    analyze_constructor_body, analyze_statements_with_semantic, collect_module_context,
    collect_relational_and_struct_extras, unwrap_expr, ExtractedParam, ModuleContext,
};
use crate::{TsClassMetadata, TsExtractorError, TsFunctionMetadata, TsMethodMetadata};

pub struct ExtractedProgram {
    pub classes: Vec<TsClassMetadata>,
    pub interfaces: Vec<String>,
    pub functions: Vec<TsFunctionMetadata>,
    pub non_node_global: bool,
}

pub fn extract_program(
    file_path: Option<&str>,
    source: &str,
) -> Result<ExtractedProgram, TsExtractorError> {
    let allocator = Allocator::default();
    let parsed = parse_with_oxc(&allocator, file_path, source)?;
    let module_ctx = collect_module_context(&parsed.program, &parsed.semantic, source);

    let mut interfaces = Vec::new();
    let mut classes = Vec::new();
    let mut functions = Vec::new();

    for stmt in &parsed.program.body {
        match stmt {
            Statement::TSInterfaceDeclaration(iface) => {
                interfaces.push(iface.id.name.to_string());
            }
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::TSInterfaceDeclaration(iface) => {
                    interfaces.push(iface.id.name.to_string());
                }
                Declaration::ClassDeclaration(cls) => {
                    if let Some(c) = extract_class(
                        cls,
                        true,
                        source,
                        &parsed.semantic,
                        &module_ctx,
                        &parsed.line_index,
                        &parsed.jsdoc_by_end_line,
                    ) {
                        classes.push(c);
                    }
                }
                Declaration::FunctionDeclaration(func) => {
                    if let Some(f) = extract_function_decl(
                        func,
                        None,
                        true,
                        source,
                        &parsed.semantic,
                        &module_ctx,
                        &parsed.line_index,
                        &parsed.jsdoc_by_end_line,
                    ) {
                        upsert_func(&mut functions, f);
                    }
                }
                Declaration::VariableDeclaration(var_decl) => {
                    extract_var_functions(
                        var_decl,
                        true,
                        source,
                        &parsed.semantic,
                        &module_ctx,
                        &parsed.line_index,
                        &parsed.jsdoc_by_end_line,
                        &mut functions,
                    );
                }
                _ => {}
            },
            Statement::ExportDefaultDeclaration(exp) => match &exp.declaration {
                ExportDefaultDeclarationKind::ClassDeclaration(cls) => {
                    if let Some(mut c) = extract_class(
                        cls,
                        true,
                        source,
                        &parsed.semantic,
                        &module_ctx,
                        &parsed.line_index,
                        &parsed.jsdoc_by_end_line,
                    ) {
                        if c.class_name.is_empty() {
                            c.class_name = "default".to_string();
                        }
                        classes.push(c);
                    }
                }
                ExportDefaultDeclarationKind::FunctionDeclaration(func) => {
                    if let Some(f) = extract_function_decl(
                        func,
                        Some("default"),
                        true,
                        source,
                        &parsed.semantic,
                        &module_ctx,
                        &parsed.line_index,
                        &parsed.jsdoc_by_end_line,
                    ) {
                        upsert_func(&mut functions, f);
                    }
                }
                _ => {
                    if let Some(expr) = exp.declaration.as_expression() {
                        if let Some(f) = extract_expr_function(
                            "default",
                            true,
                            None,
                            expr,
                            exp.span.start,
                            source,
                            &parsed.semantic,
                            &module_ctx,
                            &parsed.line_index,
                            &parsed.jsdoc_by_end_line,
                        ) {
                            upsert_func(&mut functions, f);
                        }
                    }
                }
            },
            Statement::ClassDeclaration(cls) => {
                if let Some(c) = extract_class(
                    cls,
                    false,
                    source,
                    &parsed.semantic,
                    &module_ctx,
                    &parsed.line_index,
                    &parsed.jsdoc_by_end_line,
                ) {
                    classes.push(c);
                }
            }
            Statement::FunctionDeclaration(func) => {
                if let Some(f) = extract_function_decl(
                    func,
                    None,
                    false,
                    source,
                    &parsed.semantic,
                    &module_ctx,
                    &parsed.line_index,
                    &parsed.jsdoc_by_end_line,
                ) {
                    upsert_func(&mut functions, f);
                }
            }
            Statement::VariableDeclaration(var_decl) => {
                extract_var_functions(
                    var_decl,
                    false,
                    source,
                    &parsed.semantic,
                    &module_ctx,
                    &parsed.line_index,
                    &parsed.jsdoc_by_end_line,
                    &mut functions,
                );
            }
            _ => {}
        }
    }

    // Export promotion: `export { Local [as Alias] }` & CommonJS `module.exports = ...` / `exports.X = ...`
    apply_export_promotions(
        &parsed.program,
        &mut classes,
        &mut functions,
        source,
        &parsed.semantic,
        &module_ctx,
        &parsed.line_index,
        &parsed.jsdoc_by_end_line,
    );

    Ok(ExtractedProgram {
        classes,
        interfaces,
        functions,
        non_node_global: module_ctx.non_node_global,
    })
}

fn upsert_func(list: &mut Vec<TsFunctionMetadata>, meta: TsFunctionMetadata) {
    if let Some(existing) = list.iter_mut().find(|f| f.name == meta.name) {
        *existing = meta;
    } else {
        list.push(meta);
    }
}

fn extract_class<'a>(
    cls: &Class<'a>,
    is_exported: bool,
    source: &str,
    semantic: &Semantic<'a>,
    module_ctx: &ModuleContext,
    line_index: &LineIndex,
    jsdoc_by_end_line: &BTreeMap<usize, BTreeMap<String, String>>,
) -> Option<TsClassMetadata> {
    if cls.declare {
        return None;
    }
    let class_name = cls
        .id
        .as_ref()
        .map(|id| id.name.to_string())
        .unwrap_or_default();
    if class_name.is_empty() && !is_exported {
        return None;
    }

    let is_abstract = cls.r#abstract;
    let mut implements = Vec::new();
    if let Some(heritage) = &cls.heritage {
        let name = expr_heritage_name(&heritage.expression);
        if !name.is_empty() {
            implements.push(name);
        }
    }
    for imp in &cls.implements {
        let name = ts_type_name_short(&imp.expression);
        if !name.is_empty() && !implements.contains(&name) {
            implements.push(name);
        }
    }

    let class_src = cls.body.span.source_text(source);
    let requires_fallback = class_src.contains("extends infer")
        || (class_src.contains("keyof") && class_src.contains("typeof"));
    let class_has_random_gen = class_src.contains("randomStringGenerator(");
    let class_has_new_promise = class_src.contains("new Promise");

    let mut public_properties = Vec::new();
    let mut private_properties = Vec::new();
    let mut ctor_params_extracted: Vec<ExtractedParam> = Vec::new();
    let mut private_constructor = false;
    let mut ctor_prop_aliases: HashMap<String, String> = HashMap::new();

    // Pass 1 over class elements: properties and constructor
    for elem in &cls.body.body {
        match elem {
            ClassElement::PropertyDefinition(p) => {
                // Skip arrow-valued properties when categorizing pure fields vs methods? Keep behavior consistent:
                let prop_name = match &p.key {
                    PropertyKey::StaticIdentifier(id) => id.name.to_string(),
                    PropertyKey::PrivateIdentifier(id) => format!("#{}", id.name.as_str()),
                    _ => String::new(),
                };
                if !prop_name.is_empty() {
                    if prop_name.starts_with('#')
                        || matches!(p.accessibility, Some(TSAccessibility::Private))
                    {
                        private_properties.push(prop_name);
                    } else if !matches!(p.accessibility, Some(TSAccessibility::Protected))
                        && !prop_name.starts_with('_')
                    {
                        public_properties.push(prop_name);
                    }
                }
            }
            ClassElement::MethodDefinition(m)
                if m.kind == MethodDefinitionKind::Constructor =>
            {
                if m.value.body.is_none() {
                    continue;
                }
                if matches!(
                    m.accessibility,
                    Some(TSAccessibility::Private | TSAccessibility::Protected)
                ) {
                    private_constructor = true;
                }
                ctor_params_extracted = extract_formal_params(&m.value.params, source);
                for cp in &ctor_params_extracted {
                    if cp.is_public_prop && !cp.def.name.is_empty() {
                        if !public_properties.contains(&cp.def.name) {
                            public_properties.push(cp.def.name.clone());
                        }
                    } else if cp.is_private_prop && !cp.def.name.is_empty() {
                        private_properties.push(cp.def.name.clone());
                    }
                }
                if let Some(body) = &m.value.body {
                    ctor_prop_aliases = analyze_constructor_body(
                        &body.statements,
                        &mut ctor_params_extracted,
                        semantic,
                        module_ctx,
                    );
                }
            }
            _ => {}
        }
    }

    let mut static_factories: Vec<FactorySignature> = Vec::new();
    let mut methods: Vec<TsMethodMetadata> = Vec::new();

    // Pass 2 over class elements: methods and arrow fields
    for elem in &cls.body.body {
        match elem {
            ClassElement::MethodDefinition(m) => {
                if m.kind != MethodDefinitionKind::Method
                    || m.r#type == MethodDefinitionType::TSAbstractMethodDefinition
                    || m.value.body.is_none()
                {
                    continue;
                }
                let Some(method_name) = property_key_ident(&m.key) else {
                    continue;
                };
                let is_static = m.r#static;
                let is_async = m.value.r#async;
                let is_public = !matches!(
                    m.accessibility,
                    Some(TSAccessibility::Private | TSAccessibility::Protected)
                );
                let decl_start = elem.span().start;
                let decl_end = elem.span().end;
                let line_start = line_index.line_at(m.key.span().start);
                let line_end = line_index.line_at(decl_end);

                let mut params = extract_formal_params(&m.value.params, source);
                apply_jsdoc_to_extracted(&mut params, line_start, jsdoc_by_end_line);
                let mut ret_type = m
                    .value
                    .return_type
                    .as_ref()
                    .map(|rt| format_ts_type(&rt.type_annotation, source));

                let body_stmts = m
                    .value
                    .body
                    .as_ref()
                    .map(|b| b.statements.as_slice())
                    .unwrap_or(&[]);

                let meta = build_method_meta(
                    &method_name,
                    is_static,
                    is_public,
                    is_async,
                    &mut params,
                    &mut ret_type,
                    body_stmts,
                    None,
                    &ctor_params_extracted,
                    &ctor_prop_aliases,
                    semantic,
                    module_ctx,
                    source,
                    [line_index.line_at(decl_start).min(line_start), line_end],
                    class_has_random_gen,
                    class_has_new_promise,
                );

                if is_public && is_static {
                    let is_factory_ret = meta
                        .return_type
                        .as_deref()
                        .map(|rt| rt == class_name || rt == "Self" || rt == "this")
                        .unwrap_or(false)
                        || matches!(
                            method_name.as_str(),
                            "create"
                                | "from"
                                | "of"
                                | "fromISO"
                                | "fromSQL"
                                | "fromHTTP"
                                | "fromRFC2822"
                        );
                    if is_factory_ret {
                        upsert_factory(&mut static_factories, &method_name, &meta.parameters);
                    }
                }

                if let Some(existing) = methods
                    .iter_mut()
                    .find(|em| em.name == meta.name && em.is_static == meta.is_static)
                {
                    *existing = meta;
                } else {
                    methods.push(meta);
                }
            }
            ClassElement::PropertyDefinition(p) => {
                let Some(val) = &p.value else {
                    continue;
                };
                let Some(method_name) = property_key_ident(&p.key) else {
                    continue;
                };
                let is_static = p.r#static;
                let is_public = !matches!(
                    p.accessibility,
                    Some(TSAccessibility::Private | TSAccessibility::Protected)
                );
                let decl_end = p.span.end;
                let line_start = line_index.line_at(p.key.span().start);
                let line_end = line_index.line_at(decl_end);

                let (is_async, f_params, f_ret, body_stmts, concise_expr) = match unwrap_expr(val)
                {
                    Expression::ArrowFunctionExpression(arrow) => {
                        let stmts = arrow
                            .get_function_body()
                            .map(|fb| fb.statements.as_slice())
                            .unwrap_or(&[]);
                        let cexpr = arrow.get_expression();
                        (
                            arrow.r#async,
                            extract_formal_params(&arrow.params, source),
                            arrow
                                .return_type
                                .as_ref()
                                .map(|rt| format_ts_type(&rt.type_annotation, source)),
                            stmts,
                            cexpr,
                        )
                    }
                    Expression::FunctionExpression(f) if f.body.is_some() => {
                        let stmts = f
                            .body
                            .as_ref()
                            .map(|b| b.statements.as_slice())
                            .unwrap_or(&[]);
                        (
                            f.r#async,
                            extract_formal_params(&f.params, source),
                            f.return_type
                                .as_ref()
                                .map(|rt| format_ts_type(&rt.type_annotation, source)),
                            stmts,
                            None,
                        )
                    }
                    _ => continue,
                };

                let mut params = f_params;
                apply_jsdoc_to_extracted(&mut params, line_start, jsdoc_by_end_line);
                let mut ret_type = f_ret;
                let meta = build_method_meta(
                    &method_name,
                    is_static,
                    is_public,
                    is_async,
                    &mut params,
                    &mut ret_type,
                    body_stmts,
                    concise_expr,
                    &ctor_params_extracted,
                    &ctor_prop_aliases,
                    semantic,
                    module_ctx,
                    source,
                    [line_start, line_end],
                    class_has_random_gen,
                    class_has_new_promise,
                );
                if let Some(existing) = methods
                    .iter_mut()
                    .find(|em| em.name == meta.name && em.is_static == meta.is_static)
                {
                    *existing = meta;
                } else {
                    methods.push(meta);
                }
            }
            _ => {}
        }
    }

    for _ in 0..3 {
        let side_effect_snapshot: Vec<(String, Vec<DetectedSideEffect>)> = methods
            .iter()
            .map(|m| (m.name.clone(), m.detected_side_effects.clone()))
            .collect();
        for m in &mut methods {
            let called = m.called_this_methods.clone();
            for callee_name in called {
                if let Some((_, callee_effs)) = side_effect_snapshot.iter().find(|(n, _)| *n == callee_name) {
                    for eff in callee_effs {
                        if !eff.mockable
                            && !m
                                .detected_side_effects
                                .iter()
                                .any(|e| e.effect_type == eff.effect_type && e.target == eff.target)
                        {
                            m.detected_side_effects.push(eff.clone());
                        }
                    }
                }
            }
        }
    }

    let ctor_defs: Vec<ParameterDefinition> =
        ctor_params_extracted.into_iter().map(|p| p.def).collect();

    Some(TsClassMetadata {
        class_name: if class_name.is_empty() {
            "default".to_string()
        } else {
            class_name
        },
        is_exported,
        is_abstract,
        implements,
        private_constructor,
        constructor_params: ctor_defs,
        static_factories,
        public_properties,
        private_properties,
        methods,
        requires_fallback,
    })
}

fn upsert_factory(
    static_factories: &mut Vec<FactorySignature>,
    name: &str,
    parameters: &[ParameterDefinition],
) {
    if let Some(existing) = static_factories.iter_mut().find(|f| f.name == name) {
        existing.parameters = parameters.to_vec();
    } else {
        static_factories.push(FactorySignature {
            name: name.to_string(),
            parameters: parameters.to_vec(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn build_method_meta<'a>(
    method_name: &str,
    is_static: bool,
    is_public: bool,
    is_async: bool,
    params: &mut Vec<ExtractedParam>,
    ret_type: &mut Option<String>,
    body_stmts: &[Statement<'a>],
    concise_expr: Option<&Expression<'a>>,
    ctor_params: &[ExtractedParam],
    ctor_prop_aliases: &HashMap<String, String>,
    semantic: &Semantic<'a>,
    module_ctx: &ModuleContext,
    source: &str,
    line_range: [usize; 2],
    class_has_random_gen: bool,
    class_has_new_promise: bool,
) -> TsMethodMetadata {
    let mut analysis = analyze_statements_with_semantic(
        body_stmts,
        concise_expr,
        params,
        ctor_params,
        ctor_prop_aliases,
        semantic,
        module_ctx,
    );

    let mut relational_constraints = std::mem::take(&mut analysis.relational_constraints);
    collect_relational_and_struct_extras(
        body_stmts,
        concise_expr,
        params,
        semantic,
        &mut relational_constraints,
    );

    if ret_type.is_none() {
        *ret_type = analysis.inferred_return_type.clone();
    }

    let returned_callable_params = extract_returned_callable(
        body_stmts,
        concise_expr,
        ret_type.as_deref(),
        ctor_params,
        ctor_prop_aliases,
        semantic,
        module_ctx,
        source,
    );

    if class_has_random_gen
        && !analysis
            .detected_side_effects
            .iter()
            .any(|e| e.effect_type == "rng")
    {
        analysis.detected_side_effects.push(DetectedSideEffect {
            effect_type: "rng".to_string(),
            target: "random".to_string(),
            mockable: true,
        });
    }
    let body_src_check = |stmts: &[Statement<'a>]| {
        stmts.iter().any(|s| {
            let t = s.span().source_text(source);
            t.contains("return this.promise")
                || t.contains("return this.settledPromise")
                || t.contains("return this.wait()")
        })
    };
    if class_has_new_promise && body_src_check(body_stmts) {
        analysis.detected_side_effects.push(DetectedSideEffect {
            effect_type: "unmockable_side_effect".to_string(),
            target: "async.deferred_promise".to_string(),
            mockable: false,
        });
    }

    TsMethodMetadata {
        name: method_name.to_string(),
        is_static,
        is_public,
        is_async,
        parameters: params.iter().map(|p| p.def.clone()).collect(),
        return_type: ret_type.clone(),
        returned_callable_params,
        detected_side_effects: analysis.detected_side_effects,
        metadata_keys: analysis.metadata_keys,
        throws: analysis.throws,
        relational_constraints,
        sequential_mock_targets: analysis.sequential_mock_targets,
        has_catch_block: analysis.has_catch_block,
        emitted_events: analysis.emitted_events,
        ctor_constraints: analysis.ctor_constraints,
        reads_props: analysis.reads_props,
        writes_props: analysis.writes_props,
        mock_call_hints: analysis.mock_call_hints,
        line_range: Some(line_range),
        required_env_vars: analysis.required_env_vars,
        called_this_methods: analysis.called_this_methods,
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_function_decl<'a>(
    func: &Function<'a>,
    override_name: Option<&str>,
    is_exported: bool,
    source: &str,
    semantic: &Semantic<'a>,
    module_ctx: &ModuleContext,
    line_index: &LineIndex,
    jsdoc_by_end_line: &BTreeMap<usize, BTreeMap<String, String>>,
) -> Option<TsFunctionMetadata> {
    if func.declare || func.body.is_none() {
        return None;
    }
    let name = override_name
        .map(|s| s.to_string())
        .or_else(|| func.id.as_ref().map(|id| id.name.to_string()))
        .unwrap_or_else(|| "default".to_string());

    let line_start = line_index.line_at(func.span.start);
    let line_end = line_index.line_at(func.span.end);
    let mut params = extract_formal_params(&func.params, source);
    apply_jsdoc_to_extracted(&mut params, line_start, jsdoc_by_end_line);
    let mut ret_type = func
        .return_type
        .as_ref()
        .map(|rt| format_ts_type(&rt.type_annotation, source));

    let stmts = func
        .body
        .as_ref()
        .map(|b| b.statements.as_slice())
        .unwrap_or(&[]);

    Some(build_fn_meta(
        &name,
        is_exported,
        func.r#async,
        &mut params,
        &mut ret_type,
        stmts,
        None,
        semantic,
        module_ctx,
        source,
        [line_start, line_end],
    ))
}

#[allow(clippy::too_many_arguments)]
fn extract_var_functions<'a>(
    var_decl: &VariableDeclaration<'a>,
    is_exported: bool,
    source: &str,
    semantic: &Semantic<'a>,
    module_ctx: &ModuleContext,
    line_index: &LineIndex,
    jsdoc_by_end_line: &BTreeMap<usize, BTreeMap<String, String>>,
    out: &mut Vec<TsFunctionMetadata>,
) {
    if var_decl.declare {
        return;
    }
    for d in &var_decl.declarations {
        let BindingPattern::BindingIdentifier(bi) = &d.id else {
            continue;
        };
        let Some(init) = &d.init else {
            continue;
        };
        let var_ty = d
            .type_annotation
            .as_ref()
            .map(|t| &t.type_annotation);
        if let Some(meta) = extract_expr_function(
            bi.name.as_str(),
            is_exported,
            var_ty,
            init,
            var_decl.span.start,
            source,
            semantic,
            module_ctx,
            line_index,
            jsdoc_by_end_line,
        ) {
            upsert_func(out, meta);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_expr_function<'a>(
    name: &str,
    is_exported: bool,
    var_type: Option<&TSType<'a>>,
    init: &Expression<'a>,
    decl_start_byte: u32,
    source: &str,
    semantic: &Semantic<'a>,
    module_ctx: &ModuleContext,
    line_index: &LineIndex,
    jsdoc_by_end_line: &BTreeMap<usize, BTreeMap<String, String>>,
) -> Option<TsFunctionMetadata> {
    let decl_line = line_index.line_at(decl_start_byte);
    match unwrap_expr(init) {
        Expression::ArrowFunctionExpression(arrow) => {
            let mut params = extract_formal_params(&arrow.params, source);
            apply_var_fn_type_if_untyped(&mut params, var_type, source);
            apply_jsdoc_to_extracted(&mut params, decl_line, jsdoc_by_end_line);
            let mut ret_type = arrow
                .return_type
                .as_ref()
                .map(|rt| format_ts_type(&rt.type_annotation, source))
                .or_else(|| var_fn_return_type(var_type, source));
            let stmts = arrow
                .get_function_body()
                .map(|b| b.statements.as_slice())
                .unwrap_or(&[]);
            let cexpr = arrow.get_expression();
            Some(build_fn_meta(
                name,
                is_exported,
                arrow.r#async,
                &mut params,
                &mut ret_type,
                stmts,
                cexpr,
                semantic,
                module_ctx,
                source,
                [decl_line, line_index.line_at(arrow.span.end)],
            ))
        }
        Expression::FunctionExpression(f) if f.body.is_some() => {
            let mut params = extract_formal_params(&f.params, source);
            apply_var_fn_type_if_untyped(&mut params, var_type, source);
            apply_jsdoc_to_extracted(&mut params, decl_line, jsdoc_by_end_line);
            let mut ret_type = f
                .return_type
                .as_ref()
                .map(|rt| format_ts_type(&rt.type_annotation, source))
                .or_else(|| var_fn_return_type(var_type, source));
            let stmts = f
                .body
                .as_ref()
                .map(|b| b.statements.as_slice())
                .unwrap_or(&[]);
            Some(build_fn_meta(
                name,
                is_exported,
                f.r#async,
                &mut params,
                &mut ret_type,
                stmts,
                None,
                semantic,
                module_ctx,
                source,
                [decl_line, line_index.line_at(f.span.end)],
            ))
        }
        _ => None,
    }
}

fn unwrap_ts_paren<'a>(mut ty: &'a TSType<'a>) -> &'a TSType<'a> {
    while let TSType::TSParenthesizedType(p) = ty {
        ty = &p.type_annotation;
    }
    ty
}

fn var_fn_return_type<'a>(var_type: Option<&TSType<'a>>, source: &str) -> Option<String> {
    let vt = unwrap_ts_paren(var_type?);
    if let TSType::TSFunctionType(ft) = vt {
        let formatted = format_ts_type(&ft.return_type.type_annotation, source);
        if !formatted.is_empty() {
            return Some(formatted);
        }
    }
    None
}

fn apply_var_fn_type_if_untyped<'a>(
    params: &mut [ExtractedParam],
    var_type: Option<&TSType<'a>>,
    source: &str,
) {
    let Some(vt) = var_type else {
        return;
    };
    if let TSType::TSFunctionType(ft) = unwrap_ts_paren(vt) {
        let typed = extract_formal_params(&ft.params, source);
        for (p, tp) in params.iter_mut().zip(typed.iter()) {
            if p.def.param_type == "any" && tp.def.param_type != "any" {
                p.def.param_type = tp.def.param_type.clone();
                if p.def.param_type == "number" && !p.def.constraints.contains(&"finite".to_string()) {
                    p.def.constraints.push("finite".to_string());
                } else if p.def.param_type == "string"
                    && !p.def.constraints.contains(&"non-empty".to_string())
                {
                    p.def.constraints.push("non-empty".to_string());
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_fn_meta<'a>(
    name: &str,
    is_exported: bool,
    is_async: bool,
    params: &mut Vec<ExtractedParam>,
    ret_type: &mut Option<String>,
    stmts: &[Statement<'a>],
    concise_expr: Option<&Expression<'a>>,
    semantic: &Semantic<'a>,
    module_ctx: &ModuleContext,
    source: &str,
    line_range: [usize; 2],
) -> TsFunctionMetadata {
    let mut analysis = analyze_statements_with_semantic(
        stmts,
        concise_expr,
        params,
        &[],
        &HashMap::new(),
        semantic,
        module_ctx,
    );

    let mut relational_constraints = std::mem::take(&mut analysis.relational_constraints);
    collect_relational_and_struct_extras(
        stmts,
        concise_expr,
        params,
        semantic,
        &mut relational_constraints,
    );

    if ret_type.is_none() {
        *ret_type = analysis.inferred_return_type.clone();
    }

    let returned_callable_params = extract_returned_callable(
        stmts,
        concise_expr,
        ret_type.as_deref(),
        &[],
        &HashMap::new(),
        semantic,
        module_ctx,
        source,
    );

    if name.to_lowercase().contains("random")
        && !analysis
            .detected_side_effects
            .iter()
            .any(|e| e.effect_type == "rng")
    {
        analysis.detected_side_effects.push(DetectedSideEffect {
            effect_type: "rng".to_string(),
            target: "random".to_string(),
            mockable: true,
        });
    }

    TsFunctionMetadata {
        name: name.to_string(),
        is_exported,
        is_async,
        parameters: params.iter().map(|p| p.def.clone()).collect(),
        return_type: ret_type.clone(),
        returned_callable_params,
        detected_side_effects: analysis.detected_side_effects,
        metadata_keys: analysis.metadata_keys,
        throws: analysis.throws,
        relational_constraints,
        sequential_mock_targets: analysis.sequential_mock_targets,
        has_catch_block: analysis.has_catch_block,
        emitted_events: analysis.emitted_events,
        mock_call_hints: Vec::new(),
        line_range: Some(line_range),
        required_env_vars: analysis.required_env_vars,
        called_this_methods: analysis.called_this_methods,
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_returned_callable<'a>(
    stmts: &[Statement<'a>],
    concise_expr: Option<&Expression<'a>>,
    outer_ret_type: Option<&str>,
    ctor_params: &[ExtractedParam],
    ctor_prop_aliases: &HashMap<String, String>,
    semantic: &Semantic<'a>,
    module_ctx: &ModuleContext,
    source: &str,
) -> Vec<ParameterDefinition> {
    let candidate_expr = concise_expr.or_else(|| {
        stmts.iter().find_map(|s| match s {
            Statement::ReturnStatement(r) => r.argument.as_ref(),
            _ => None,
        })
    });

    if let Some(expr) = candidate_expr {
        match unwrap_expr(expr) {
            Expression::ArrowFunctionExpression(arrow) => {
                let mut inner_params = extract_formal_params(&arrow.params, source);
                let inner_stmts = arrow
                    .get_function_body()
                    .map(|b| b.statements.as_slice())
                    .unwrap_or(&[]);
                let inner_cexpr = arrow.get_expression();
                let mut inner_analysis = analyze_statements_with_semantic(
                    inner_stmts,
                    inner_cexpr,
                    &mut inner_params,
                    ctor_params,
                    ctor_prop_aliases,
                    semantic,
                    module_ctx,
                );
                let mut rel = Vec::new();
                collect_relational_and_struct_extras(
                    inner_stmts,
                    inner_cexpr,
                    &mut inner_params,
                    semantic,
                    &mut rel,
                );
                let _ = &mut inner_analysis;
                let defs: Vec<ParameterDefinition> =
                    inner_params.into_iter().map(|p| p.def).collect();
                return enrich_returned_callable_from_type(defs, outer_ret_type);
            }
            Expression::FunctionExpression(f) => {
                let mut inner_params = extract_formal_params(&f.params, source);
                let inner_stmts = f
                    .body
                    .as_ref()
                    .map(|b| b.statements.as_slice())
                    .unwrap_or(&[]);
                let _ = analyze_statements_with_semantic(
                    inner_stmts,
                    None,
                    &mut inner_params,
                    ctor_params,
                    ctor_prop_aliases,
                    semantic,
                    module_ctx,
                );
                let mut rel = Vec::new();
                collect_relational_and_struct_extras(
                    inner_stmts,
                    None,
                    &mut inner_params,
                    semantic,
                    &mut rel,
                );
                let defs: Vec<ParameterDefinition> =
                    inner_params.into_iter().map(|p| p.def).collect();
                return enrich_returned_callable_from_type(defs, outer_ret_type);
            }
            _ => {}
        }
    }

    extract_returned_callable_from_type(outer_ret_type)
}

#[allow(clippy::too_many_arguments)]
fn apply_export_promotions<'a>(
    program: &Program<'a>,
    classes: &mut Vec<TsClassMetadata>,
    functions: &mut Vec<TsFunctionMetadata>,
    source: &str,
    semantic: &Semantic<'a>,
    module_ctx: &ModuleContext,
    line_index: &LineIndex,
    jsdoc_by_end_line: &BTreeMap<usize, BTreeMap<String, String>>,
) {
    for stmt in &program.body {
        match stmt {
            Statement::ExportDefaultDeclaration(exp) => {
                if let Some(Expression::Identifier(id)) = exp.declaration.as_expression().map(unwrap_expr) {
                    let local = id.name.as_str();
                    if let Some(c) = classes.iter_mut().find(|c| c.class_name == local) {
                        c.is_exported = true;
                    } else if let Some(f) = functions.iter_mut().find(|f| f.name == local) {
                        f.is_exported = true;
                    }
                }
            }
            Statement::ExportNamedDeclaration(exp) => {
                if exp.export_kind == ImportOrExportKind::Type {
                    continue;
                }
                for spec in &exp.specifiers {
                    if spec.export_kind == ImportOrExportKind::Type {
                        continue;
                    }
                    let local = module_export_name_str(&spec.local);
                    let exported = module_export_name_str(&spec.exported);
                    if exported.is_empty() {
                        continue;
                    }
                    if let Some(c) = classes.iter_mut().find(|c| c.class_name == local) {
                        if exported != "default" {
                            c.class_name = exported;
                        }
                        c.is_exported = true;
                    } else if let Some(f) = functions.iter_mut().find(|f| f.name == local) {
                        if exported != "default" {
                            f.name = exported;
                        }
                        f.is_exported = true;
                    }
                }
            }
            // CommonJS: `module.exports = Foo`, `module.exports = { a, b }`, `exports.foo = ...`
            Statement::ExpressionStatement(es) => {
                if let Expression::AssignmentExpression(asgn) = &es.expression {
                    let Some((is_root_exports, export_prop)) = parse_commonjs_lhs(&asgn.left) else {
                        continue;
                    };
                    if is_root_exports {
                        match unwrap_expr(&asgn.right) {
                            Expression::Identifier(id) => {
                                let name = id.name.as_str();
                                if let Some(c) = classes.iter_mut().find(|c| c.class_name == name) {
                                    c.is_exported = true;
                                } else if let Some(f) = functions.iter_mut().find(|f| f.name == name)
                                {
                                    f.is_exported = true;
                                }
                            }
                            Expression::ClassExpression(cls) => {
                                if let Some(c) = extract_class(
                                    cls,
                                    true,
                                    source,
                                    semantic,
                                    module_ctx,
                                    line_index,
                                    jsdoc_by_end_line,
                                ) {
                                    classes.push(c);
                                }
                            }
                            Expression::ObjectExpression(obj) => {
                                for prop in &obj.properties {
                                    if let ObjectPropertyKind::ObjectProperty(p) = prop {
                                        if let Some(k) = property_key_ident(&p.key) {
                                            if let Expression::Identifier(id) = unwrap_expr(&p.value)
                                            {
                                                let local = id.name.as_str();
                                                if let Some(c) =
                                                    classes.iter_mut().find(|c| c.class_name == local)
                                                {
                                                    c.class_name = k;
                                                    c.is_exported = true;
                                                } else if let Some(f) =
                                                    functions.iter_mut().find(|f| f.name == local)
                                                {
                                                    f.name = k;
                                                    f.is_exported = true;
                                                }
                                            } else if let Some(f) = extract_expr_function(
                                                &k,
                                                true,
                                                None,
                                                &p.value,
                                                es.span.start,
                                                source,
                                                semantic,
                                                module_ctx,
                                                line_index,
                                                jsdoc_by_end_line,
                                            ) {
                                                upsert_func(functions, f);
                                            }
                                        }
                                    }
                                }
                            }
                            other => {
                                if let Some(f) = extract_expr_function(
                                    "default",
                                    true,
                                    None,
                                    other,
                                    es.span.start,
                                    source,
                                    semantic,
                                    module_ctx,
                                    line_index,
                                    jsdoc_by_end_line,
                                ) {
                                    upsert_func(functions, f);
                                }
                            }
                        }
                    } else if let Some(prop_name) = export_prop {
                        match unwrap_expr(&asgn.right) {
                            Expression::Identifier(id) => {
                                let local = id.name.as_str();
                                if let Some(c) = classes.iter_mut().find(|c| c.class_name == local) {
                                    c.class_name = prop_name;
                                    c.is_exported = true;
                                } else if let Some(f) =
                                    functions.iter_mut().find(|f| f.name == local)
                                {
                                    f.name = prop_name;
                                    f.is_exported = true;
                                }
                            }
                            Expression::ClassExpression(cls) => {
                                if let Some(mut c) = extract_class(
                                    cls,
                                    true,
                                    source,
                                    semantic,
                                    module_ctx,
                                    line_index,
                                    jsdoc_by_end_line,
                                ) {
                                    c.class_name = prop_name;
                                    classes.push(c);
                                }
                            }
                            other => {
                                if let Some(f) = extract_expr_function(
                                    &prop_name,
                                    true,
                                    None,
                                    other,
                                    es.span.start,
                                    source,
                                    semantic,
                                    module_ctx,
                                    line_index,
                                    jsdoc_by_end_line,
                                ) {
                                    upsert_func(functions, f);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn parse_commonjs_lhs(left: &AssignmentTarget<'_>) -> Option<(bool, Option<String>)> {
    match left {
        AssignmentTarget::StaticMemberExpression(s) => {
            if let Expression::Identifier(id) = &s.object {
                if id.name == "module" && s.property.name == "exports" {
                    return Some((true, None));
                }
                if id.name == "exports" {
                    return Some((false, Some(s.property.name.to_string())));
                }
            } else if let Expression::StaticMemberExpression(inner) = &s.object {
                if let Expression::Identifier(id) = &inner.object {
                    if id.name == "module" && inner.property.name == "exports" {
                        return Some((false, Some(s.property.name.to_string())));
                    }
                }
            }
            None
        }
        _ => None,
    }
}

pub fn extract_formal_params(params: &FormalParameters<'_>, source: &str) -> Vec<ExtractedParam> {
    let mut out = Vec::new();
    for (idx, item) in params.items.iter().enumerate() {
        out.push(convert_formal_param(item, idx, false, source));
    }
    if let Some(rest) = &params.rest {
        out.push(convert_rest_param(rest, out.len(), source));
    }
    out
}

fn convert_formal_param(
    item: &FormalParameter<'_>,
    idx: usize,
    is_variadic: bool,
    source: &str,
) -> ExtractedParam {
    let is_public_prop = matches!(item.accessibility, Some(TSAccessibility::Public))
        || (item.readonly
            && !matches!(
                item.accessibility,
                Some(TSAccessibility::Private | TSAccessibility::Protected)
            ));
    let is_private_prop = matches!(item.accessibility, Some(TSAccessibility::Private));

    let param_type = item
        .type_annotation
        .as_ref()
        .map(|ta| format_ts_type(&ta.type_annotation, source))
        .unwrap_or_else(|| "any".to_string());

    let default_value = item
        .initializer
        .as_ref()
        .and_then(|e| eval_literal_expr(e));
    let is_optional = item.optional || item.initializer.is_some();

    let (name, symbol_id, destructured_props) = extract_binding_info(&item.pattern, idx);

    let mut constraints = Vec::new();
    if is_variadic {
        constraints.push("variadic".to_string());
    }
    if param_type == "number" {
        constraints.push("finite".to_string());
    } else if param_type == "string" && !is_optional {
        constraints.push("non-empty".to_string());
    }
    if let Some(cb_ret) = extract_cb_return_from_type(&param_type) {
        constraints.push(format!("cb_return:{}", cb_ret));
    }
    for (_, prop_name) in &destructured_props {
        let c = format!("prop:{}", prop_name);
        if !constraints.contains(&c) {
            constraints.push(c);
        }
    }

    ExtractedParam {
        def: ParameterDefinition {
            name,
            param_type,
            constraints,
            default_value,
        },
        symbol_id,
        destructured_props,
        is_public_prop,
        is_private_prop,
    }
}

fn convert_rest_param(rest: &FormalParameterRest<'_>, idx: usize, source: &str) -> ExtractedParam {
    let (name, symbol_id, destructured_props) = extract_binding_info(&rest.rest.argument, idx);
    let param_type = rest
        .type_annotation
        .as_ref()
        .map(|ta| format_ts_type(&ta.type_annotation, source))
        .unwrap_or_else(|| "any".to_string());

    let mut constraints = vec!["variadic".to_string()];
    if let Some(cb_ret) = extract_cb_return_from_type(&param_type) {
        constraints.push(format!("cb_return:{}", cb_ret));
    }
    ExtractedParam {
        def: ParameterDefinition {
            name,
            param_type,
            constraints,
            default_value: None,
        },
        symbol_id,
        destructured_props,
        is_public_prop: false,
        is_private_prop: false,
    }
}

fn extract_binding_info(
    pat: &BindingPattern<'_>,
    idx: usize,
) -> (String, Option<oxc_semantic::SymbolId>, Vec<(oxc_semantic::SymbolId, String)>) {
    match pat {
        BindingPattern::BindingIdentifier(bi) => (bi.name.to_string(), bi.symbol_id.get(), vec![]),
        BindingPattern::AssignmentPattern(ap) => extract_binding_info(&ap.left, idx),
        BindingPattern::ObjectPattern(op) => {
            let mut props = Vec::new();
            for p in &op.properties {
                if let Some(k) = property_key_ident(&p.key) {
                    let mut val_pat = &p.value;
                    while let BindingPattern::AssignmentPattern(ap) = val_pat {
                        val_pat = &ap.left;
                    }
                    if let BindingPattern::BindingIdentifier(bi) = val_pat {
                        if let Some(sym) = bi.symbol_id.get() {
                            props.push((sym, k));
                        }
                    }
                }
            }
            (format!("options{}", if idx == 0 { String::new() } else { idx.to_string() }), None, props)
        }
        BindingPattern::ArrayPattern(_) => (format!("items{}", idx), None, vec![]),
    }
}

fn apply_jsdoc_to_extracted(
    params: &mut [ExtractedParam],
    decl_start_line: usize,
    jsdoc_by_end_line: &BTreeMap<usize, BTreeMap<String, String>>,
) {
    let mut defs: Vec<ParameterDefinition> = params.iter().map(|p| p.def.clone()).collect();
    apply_jsdoc_param_types(&mut defs, decl_start_line, jsdoc_by_end_line);
    for (ep, def) in params.iter_mut().zip(defs.into_iter()) {
        ep.def = def;
    }
}

pub fn format_ts_type(ty: &TSType<'_>, source: &str) -> String {
    match ty {
        TSType::TSAnyKeyword(_) => "any".to_string(),
        TSType::TSStringKeyword(_) => "string".to_string(),
        TSType::TSNumberKeyword(_) => "number".to_string(),
        TSType::TSBooleanKeyword(_) => "boolean".to_string(),
        TSType::TSVoidKeyword(_) => "void".to_string(),
        TSType::TSNeverKeyword(_) => "never".to_string(),
        TSType::TSNullKeyword(_) => "null".to_string(),
        TSType::TSUndefinedKeyword(_) => "undefined".to_string(),
        TSType::TSUnknownKeyword(_) => "unknown".to_string(),
        TSType::TSObjectKeyword(_) => "object".to_string(),
        TSType::TSSymbolKeyword(_) => "symbol".to_string(),
        TSType::TSBigIntKeyword(_) => "bigint".to_string(),
        TSType::TSThisType(_) => "this".to_string(),
        TSType::TSArrayType(a) => format!("{}[]", format_ts_type(&a.element_type, source)),
        TSType::TSParenthesizedType(p) => format!("({})", format_ts_type(&p.type_annotation, source)),
        _ => ty
            .span()
            .source_text(source)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn extract_cb_return_from_type(param_type: &str) -> Option<String> {
    let (_, raw_ret) = split_top_level_arrow(param_type)?;
    let ret = unwrap_promise_type(raw_ret).trim();
    if ret.is_empty()
        || matches!(
            ret.to_lowercase().as_str(),
            "void" | "never" | "any" | "unknown"
        )
    {
        return None;
    }
    Some(ret.to_string())
}

fn extract_returned_callable_from_type(return_type: Option<&str>) -> Vec<ParameterDefinition> {
    let Some(rt) = return_type else {
        return Vec::new();
    };
    let Some((lhs, _)) = split_top_level_arrow(rt) else {
        return Vec::new();
    };
    let trimmed = lhs.trim();
    if trimmed.starts_with('(') && trimmed.ends_with(')') {
        // Parse `(a: string, b: number) => boolean` synthetically through Oxc so types parse uniformly
        let snippet = format!("type __F = {};", rt);
        let allocator = Allocator::default();
        if let Ok(parsed) = parse_with_oxc(&allocator, None, &snippet) {
            if let Some(Statement::TSTypeAliasDeclaration(alias)) = parsed.program.body.first() {
                if let TSType::TSFunctionType(ft) = unwrap_ts_paren(&alias.type_annotation) {
                    return extract_formal_params(&ft.params, &snippet)
                        .into_iter()
                        .map(|p| p.def)
                        .collect();
                }
            }
        }
    }
    Vec::new()
}

fn enrich_returned_callable_from_type(
    mut params: Vec<ParameterDefinition>,
    return_type: Option<&str>,
) -> Vec<ParameterDefinition> {
    let fallback = extract_returned_callable_from_type(return_type);
    if params.is_empty() {
        return fallback;
    }
    if params.len() == fallback.len() {
        for (p, fb) in params.iter_mut().zip(fallback.iter()) {
            if p.param_type == "any" && fb.param_type != "any" {
                p.param_type = fb.param_type.clone();
                if p.param_type == "number" && !p.constraints.contains(&"finite".to_string()) {
                    p.constraints.push("finite".to_string());
                } else if p.param_type == "string"
                    && !p.constraints.contains(&"non-empty".to_string())
                {
                    p.constraints.push("non-empty".to_string());
                }
                for c in &fb.constraints {
                    if c.starts_with("cb_return:") && !p.constraints.contains(c) {
                        p.constraints.push(c.clone());
                    }
                }
            }
        }
    }
    params
}

fn strip_wrapping_parens(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim();
        if !(trimmed.starts_with('(') && trimmed.ends_with(')')) {
            return trimmed;
        }
        let mut depth = 0usize;
        let mut wraps_all = true;
        let bytes = trimmed.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 && i + 1 < bytes.len() {
                        wraps_all = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if wraps_all {
            s = &trimmed[1..trimmed.len() - 1];
        } else {
            return trimmed;
        }
    }
}

fn split_top_level_arrow(s: &str) -> Option<(&str, &str)> {
    let s = strip_wrapping_parens(s);
    let mut depth_angle = 0usize;
    let mut depth_paren = 0usize;
    let mut depth_brace = 0usize;
    let mut depth_bracket = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_bs = false;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if prev_bs {
            prev_bs = false;
            i += 1;
            continue;
        }
        if (in_single || in_double) && b == b'\\' {
            prev_bs = true;
            i += 1;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = !in_single;
        } else if !in_single && b == b'"' {
            in_double = !in_double;
        } else if !in_single && !in_double {
            if b == b'='
                && i + 1 < bytes.len()
                && bytes[i + 1] == b'>'
                && depth_angle == 0
                && depth_paren == 0
                && depth_brace == 0
                && depth_bracket == 0
            {
                return Some((&s[..i], &s[i + 2..]));
            }
            match b {
                b'<' => depth_angle += 1,
                b'>' => {
                    if i > 0 && bytes[i - 1] != b'=' {
                        depth_angle = depth_angle.saturating_sub(1);
                    }
                }
                b'(' => depth_paren += 1,
                b')' => depth_paren = depth_paren.saturating_sub(1),
                b'{' => depth_brace += 1,
                b'}' => depth_brace = depth_brace.saturating_sub(1),
                b'[' => depth_bracket += 1,
                b']' => depth_bracket = depth_bracket.saturating_sub(1),
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn unwrap_promise_type(t: &str) -> &str {
    let trimmed = t.trim();
    if let Some(rest) = trimmed.strip_prefix("Promise<") {
        let mut depth = 1usize;
        for (idx, b) in rest.bytes().enumerate() {
            match b {
                b'<' => depth += 1,
                b'>' => {
                    depth -= 1;
                    if depth == 0 {
                        if idx + 1 == rest.len() {
                            return rest[..idx].trim();
                        }
                        return trimmed;
                    }
                }
                _ => {}
            }
        }
    }
    trimmed
}

fn expr_heritage_name(expr: &Expression<'_>) -> String {
    match expr {
        Expression::Identifier(id) => id.name.to_string(),
        Expression::StaticMemberExpression(s) => s.property.name.to_string(),
        _ => String::new(),
    }
}

fn ts_type_name_short(tn: &TSTypeName<'_>) -> String {
    match tn {
        TSTypeName::IdentifierReference(id) => id.name.to_string(),
        TSTypeName::QualifiedName(q) => q.right.name.to_string(),
        TSTypeName::ThisExpression(_) => "this".to_string(),
    }
}

fn property_key_ident(k: &PropertyKey<'_>) -> Option<String> {
    match k {
        PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
        PropertyKey::StringLiteral(s) => s.value.as_str().map(|v| v.to_string()),
        _ => None,
    }
}

fn module_export_name_str(m: &ModuleExportName<'_>) -> String {
    match m {
        ModuleExportName::IdentifierName(id) => id.name.to_string(),
        ModuleExportName::IdentifierReference(id) => id.name.to_string(),
        ModuleExportName::StringLiteral(s) => s.value.as_str().unwrap_or("").to_string(),
    }
}
