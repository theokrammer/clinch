use std::collections::{BTreeMap, BTreeSet};

use clinch_core::{
    FactorySignature, ParameterDefinition, ScenarioDocument, SignatureDefinition, SourceMetadata,
    TargetDefinition, TargetKind,
};
use mago_allocator::LocalArena;
use mago_span::HasSpan;
use mago_syntax::cst::cst::class_like::constant::ClassLikeConstant;
use mago_syntax::cst::cst::class_like::member::ClassLikeMember;
use mago_syntax::cst::cst::class_like::method::{Method, MethodBody};
use mago_syntax::cst::cst::class_like::property::{Property, PropertyItem};
use mago_syntax::cst::cst::class_like::Class;
use mago_syntax::cst::cst::expression::Expression;
use mago_syntax::cst::cst::function_like::function::Function;
use mago_syntax::cst::cst::function_like::parameter::FunctionLikeParameter;
use mago_syntax::cst::cst::literal::Literal;
use mago_syntax::cst::cst::modifier::Modifier;
use mago_syntax::cst::cst::statement::Statement;
use mago_syntax::cst::cst::unary::UnaryPrefixOperator;
use sha2::{Digest, Sha256};

use crate::constraints::{
    ClassAnalysisContext, HelperSummary, analyze_method_body, apply_body_analysis,
    scan_expr_for_env_and_constants,
};
use crate::mago_parse::{
    ImportScope, ParsedPhp, bytes_str, docblock_for, format_hint_cst, line_range_of, node_text,
    parse_docblock_info, parse_with_mago, resolve_identifier_cst,
};
use crate::metadata::eval_php_string_literal;
use crate::{ExtractorError, PhpClassMetadata, PhpMethodMetadata};

/// Parses all PHP classes in source text via Mago CST + semantics.
pub fn parse_php_with_mago(content: &str) -> Result<Vec<PhpClassMetadata>, ExtractorError> {
    let arena = LocalArena::new();
    let parsed = parse_with_mago(&arena, "source.php", content);
    let mut classes = Vec::new();
    let mut scope = ImportScope::default();
    collect_classes_in_stmts(
        parsed.program.statements.as_slice(),
        &parsed,
        &mut scope,
        &mut classes,
    );

    if parsed.program.has_errors() && classes.is_empty() && parsed.program.has_script() {
        let has_top_fn = has_top_level_functions(parsed.program.statements.as_slice());
        if !has_top_fn {
            let msg = parsed
                .program
                .errors
                .iter()
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
                .join("; ");
            return Err(ExtractorError::ParseError(msg));
        }
    }

    Ok(classes)
}

/// Parses standalone top-level and namespaced PHP functions via Mago CST.
pub fn parse_php_functions_with_mago(content: &str) -> Vec<(String, PhpMethodMetadata)> {
    let arena = LocalArena::new();
    let parsed = parse_with_mago(&arena, "source.php", content);
    let mut out = Vec::new();
    let mut scope = ImportScope::default();
    collect_functions_in_stmts(
        parsed.program.statements.as_slice(),
        &parsed,
        &mut scope,
        &mut out,
    );
    out
}

/// Extracts a complete `ScenarioDocument` for a PHP source file via Mago CST.
pub fn extract_source_with_mago(
    file_path: &str,
    content: &str,
) -> Result<ScenarioDocument, ExtractorError> {
    let (classes, functions, parsed_for_errors) = {
        let arena = LocalArena::new();
        let parsed = parse_with_mago(&arena, file_path, content);
        let mut classes = Vec::new();
        let mut functions = Vec::new();
        let mut scope_c = ImportScope::default();
        collect_classes_in_stmts(
            parsed.program.statements.as_slice(),
            &parsed,
            &mut scope_c,
            &mut classes,
        );
        let mut scope_f = ImportScope::default();
        collect_functions_in_stmts(
            parsed.program.statements.as_slice(),
            &parsed,
            &mut scope_f,
            &mut functions,
        );
        crate::analyzer::enrich_with_mago_analyzer(&parsed, &mut classes, &mut functions);
        let err_msg = if parsed.program.has_errors()
            && classes.is_empty()
            && functions.is_empty()
            && parsed.program.has_script()
        {
            Some(
                parsed
                    .program
                    .errors
                    .iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        } else {
            None
        };
        (classes, functions, err_msg)
    };
    if let Some(msg) = parsed_for_errors {
        return Err(ExtractorError::ParseError(msg));
    }
    let impl_hash = compute_sha256(content);
    let mut targets = Vec::new();

    for cls in classes {
        let fqcn = if cls.namespace.is_empty() {
            cls.class_name.clone()
        } else {
            format!("{}\\{}", cls.namespace, cls.class_name)
        };

        let mut helper_constraints: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for m in &cls.methods {
            for (ctor_p, cs) in &m.ctor_constraints {
                let entry = helper_constraints.entry(ctor_p.clone()).or_default();
                for c in cs {
                    if !entry.contains(c) {
                        entry.push(c.clone());
                    }
                }
            }
        }

        let mut ctor_params = cls.constructor_params.clone();
        for cp in &mut ctor_params {
            if let Some(cs) = helper_constraints.get(&cp.name) {
                for c in cs {
                    if !cp.constraints.contains(c) {
                        cp.constraints.push(c.clone());
                    }
                }
            }
        }

        for m in cls.methods {
            if !m.is_public || is_non_target_magic_method(&m.name) {
                continue;
            }
            let target_id = format!("{}::{}", fqcn, m.name);

            targets.push(TargetDefinition {
                id: target_id,
                kind: TargetKind::Method,
                signature: SignatureDefinition {
                    constructor_args: ctor_params.clone(),
                    parameters: m.parameters,
                    return_type: m.return_type,
                    static_factories: cls.static_factories.clone(),
                    implements: cls.implements.clone(),
                    private_constructor: cls.private_constructor,
                    is_abstract: cls.is_abstract,
                    returned_callable_params: m.returned_callable_params,
                },
                detected_side_effects: m.detected_side_effects,
                metadata_keys: Vec::new(),
                relational_constraints: m.relational_constraints,
                sequential_mock_targets: m.sequential_mock_targets,
                has_catch_block: m.has_catch_block,
                emitted_events: m.emitted_events,
                reads_props: m.reads_props,
                writes_props: m.writes_props,
                mock_call_hints: m.mock_call_hints,
                line_range: m.line_range,
                required_env_vars: m.required_env_vars,
                required_constants: m.required_constants,
                process_isolation: m.calls_exit || (!m.is_static && cls.ctor_calls_exit),
                scenarios: Vec::new(),
            });
        }
    }

    for (fqn, func) in functions {
        targets.push(TargetDefinition {
            id: fqn,
            kind: TargetKind::Function,
            signature: SignatureDefinition {
                constructor_args: Vec::new(),
                parameters: func.parameters,
                return_type: func.return_type,
                static_factories: Vec::new(),
                implements: Vec::new(),
                private_constructor: false,
                is_abstract: false,
                returned_callable_params: func.returned_callable_params,
            },
            detected_side_effects: func.detected_side_effects,
            metadata_keys: Vec::new(),
            relational_constraints: func.relational_constraints,
            sequential_mock_targets: func.sequential_mock_targets,
            has_catch_block: func.has_catch_block,
            emitted_events: func.emitted_events,
            reads_props: func.reads_props,
            writes_props: func.writes_props,
            mock_call_hints: func.mock_call_hints,
            line_range: func.line_range,
            required_env_vars: func.required_env_vars,
            required_constants: func.required_constants,
            process_isolation: func.calls_exit,
            scenarios: Vec::new(),
        });
    }

    Ok(ScenarioDocument {
        schema: Some(clinch_core::SCENARIO_SCHEMA_URL.to_string()),
        schema_version: "1.0".to_string(),
        source: SourceMetadata {
            file: file_path.to_string(),
            content_hash: impl_hash,
            analyzer: "clinch-php-extractor/mago".to_string(),
            dependencies: BTreeMap::new(),
        },
        fixtures: BTreeMap::new(),
        targets,
    })
}

fn compute_sha256(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    format!("sha256:{:x}", hasher.finalize())
}

fn has_top_level_functions(stmts: &[Statement<'_>]) -> bool {
    stmts.iter().any(|s| match s {
        Statement::Function(_) => true,
        Statement::Namespace(ns) => has_top_level_functions(ns.statements().as_slice()),
        _ => false,
    })
}

fn collect_classes_in_stmts<'arena>(
    stmts: &[Statement<'arena>],
    parsed: &ParsedPhp<'arena>,
    scope: &mut ImportScope,
    classes: &mut Vec<PhpClassMetadata>,
) {
    for stmt in stmts {
        match stmt {
            Statement::Namespace(ns) => {
                let ns_name = ns
                    .name
                    .as_ref()
                    .map(|id| bytes_str(id.value()).trim_matches('\\').to_string())
                    .unwrap_or_default();
                let mut child = ImportScope::with_namespace(ns_name);
                collect_classes_in_stmts(ns.statements().as_slice(), parsed, &mut child, classes);
            }
            Statement::Use(u) => scope.ingest_use(u),
            Statement::Class(cls) => {
                classes.push(extract_class_metadata(cls, parsed, scope));
            }
            _ => {}
        }
    }
}

fn collect_functions_in_stmts<'arena>(
    stmts: &[Statement<'arena>],
    parsed: &ParsedPhp<'arena>,
    scope: &mut ImportScope,
    out: &mut Vec<(String, PhpMethodMetadata)>,
) {
    for stmt in stmts {
        match stmt {
            Statement::Namespace(ns) => {
                let ns_name = ns
                    .name
                    .as_ref()
                    .map(|id| bytes_str(id.value()).trim_matches('\\').to_string())
                    .unwrap_or_default();
                let mut child = ImportScope::with_namespace(ns_name);
                collect_functions_in_stmts(ns.statements().as_slice(), parsed, &mut child, out);
            }
            Statement::Use(u) => scope.ingest_use(u),
            Statement::Function(func) => {
                let name = bytes_str(func.name.value);
                let fqname = scope.qualify_decl(name);
                let meta = extract_standalone_function(func, parsed, scope);
                out.push((fqname, meta));
            }
            _ => {}
        }
    }
}

fn extract_class_metadata<'arena>(
    cls: &Class<'arena>,
    parsed: &ParsedPhp<'arena>,
    scope: &ImportScope,
) -> PhpClassMetadata {
    let class_name = bytes_str(cls.name.value).to_string();
    let fqcn = scope.qualify_decl(&class_name);
    let is_abstract = cls.modifiers.iter().any(Modifier::is_abstract);

    let mut implements = Vec::new();
    if let Some(ext) = &cls.extends {
        for ty in ext.types.iter() {
            let resolved = resolve_identifier_cst(ty, scope, &parsed.names, true);
            if !resolved.is_empty() && !implements.contains(&resolved) {
                implements.push(resolved);
            }
        }
    }
    if let Some(imp) = &cls.implements {
        for ty in imp.types.iter() {
            let resolved = resolve_identifier_cst(ty, scope, &parsed.names, true);
            if !resolved.is_empty() && !implements.contains(&resolved) {
                implements.push(resolved);
            }
        }
    }

    let mut requires_fallback = parse_docblock_info(docblock_for(parsed, cls), scope).requires_fallback;
    let mut public_properties = Vec::new();
    let mut string_constants = BTreeMap::new();
    let mut class_req_env = Vec::new();
    let mut class_req_consts = Vec::new();
    let mut private_constructor = false;
    let mut constructor_params = Vec::new();
    let mut static_factories = Vec::new();
    let mut raw_methods: Vec<(&Method<'arena>, PhpMethodMetadata, Option<bool>)> = Vec::new();
    let mut helper_methods: BTreeMap<String, HelperSummary> = BTreeMap::new();
    let mut all_method_names = BTreeSet::new();

    for member in cls.members.iter() {
        match member {
            ClassLikeMember::Constant(c) => {
                extract_class_constants_map(c, &mut string_constants);
            }
            ClassLikeMember::Property(prop) => {
                collect_public_properties(prop, &mut public_properties);
                collect_property_default_reqs(prop, &mut class_req_env, &mut class_req_consts);
            }
            ClassLikeMember::Method(m) => {
                if m.is_abstract() {
                    continue;
                }
                let m_name = bytes_str(m.name.value).to_string();
                all_method_names.insert(m_name.clone());
                let doc_raw = docblock_for(parsed, m);
                let doc_info = parse_docblock_info(doc_raw, scope);
                if doc_info.requires_fallback {
                    requires_fallback = true;
                }
                let is_private = m
                    .modifiers
                    .iter()
                    .any(|md| matches!(md, Modifier::Private(_) | Modifier::Protected(_)));
                let is_public = !is_private;
                let params = extract_parameters(
                    &m.parameter_list.parameters,
                    parsed,
                    scope,
                    &doc_info,
                    m_name == "__construct",
                    &mut public_properties,
                );

                if m_name == "__construct" {
                    private_constructor = is_private;
                    constructor_params = params.clone();
                }

                let return_type = m
                    .return_type_hint
                    .as_ref()
                    .map(|r| {
                        let raw = format_hint_cst(&r.hint, scope, &parsed.names);
                        resolve_self_return_type(&raw, &fqcn)
                    })
                    .or_else(|| {
                        doc_info
                            .return_type
                            .as_deref()
                            .map(|r| resolve_self_return_type(r, &fqcn))
                    });

                let returned_callable_params = doc_info.returned_callable_params;
                let candidate_factory = if is_public && m.is_static() {
                    if let Some(ref rt) = return_type {
                        let rt_clean = rt.trim_start_matches('\\');
                        let has_null = rt_clean.starts_with('?')
                            || rt_clean.split('|').any(|p| p.trim() == "null");
                        let base_rt = rt_clean
                            .trim_start_matches('?')
                            .split('|')
                            .find(|p| *p != "null")
                            .unwrap_or(rt_clean);
                        if !has_null && (base_rt == class_name || base_rt == fqcn) {
                            Some(false)
                        } else if has_null && (base_rt == class_name || base_rt == fqcn) {
                            Some(true)
                        } else {
                            None
                        }
                    } else if let MethodBody::Concrete(block) = &m.body {
                        let body_src = node_text(parsed.source, block.span());
                        if body_src.contains("new static") || body_src.contains("new self") {
                            Some(false)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };

                let line_range = Some(line_range_of(&parsed.file, m));
                let meta = PhpMethodMetadata {
                    name: m_name,
                    is_static: m.is_static(),
                    is_public,
                    parameters: params,
                    return_type,
                    returned_callable_params,
                    detected_side_effects: Vec::new(),
                    throws: doc_info.throws,
                    relational_constraints: Vec::new(),
                    sequential_mock_targets: Vec::new(),
                    has_catch_block: false,
                    calls_exit: false,
                    emitted_events: Vec::new(),
                    ctor_constraints: BTreeMap::new(),
                    reads_props: Vec::new(),
                    writes_props: Vec::new(),
                    mock_call_hints: Vec::new(),
                    line_range,
                    required_env_vars: Vec::new(),
                    required_constants: Vec::new(),
                };
                raw_methods.push((m, meta, candidate_factory));
            }
            _ => {}
        }
    }

    let ctor_param_names: Vec<String> = constructor_params.iter().map(|p| p.name.clone()).collect();
    let ctor_dep_prop_names: BTreeSet<String> = constructor_params
        .iter()
        .filter(|p| is_dependency_object_type(&p.param_type))
        .map(|p| p.name.to_ascii_lowercase())
        .collect();
    let ctx = ClassAnalysisContext {
        class_fqcn: fqcn,
        class_short: class_name.clone(),
        constructor_param_names: ctor_param_names,
        ctor_dep_prop_names,
        string_constants,
        all_method_names,
    };

    let mut ctor_calls_exit = false;
    let mut ctor_called_helpers: Vec<String> = Vec::new();
    for (m_ast, m_meta, _) in &raw_methods {
        if m_meta.name == "__construct" || !m_meta.is_public {
            if let MethodBody::Concrete(block) = &m_ast.body {
                let body_info = analyze_method_body(
                    parsed,
                    scope,
                    Some(&ctx),
                    &m_meta.name,
                    block.statements.as_slice(),
                    &m_meta.parameters,
                );
                if m_meta.name == "__construct" {
                    if body_info.calls_exit {
                        ctor_calls_exit = true;
                    }
                    for (callee, _) in &body_info.called_self_helpers {
                        if !ctor_called_helpers.contains(callee) {
                            ctor_called_helpers.push(callee.clone());
                        }
                    }
                    for cp in &mut constructor_params {
                        if let Some(cs) = body_info.param_constraints.get(&cp.name) {
                            for c in cs {
                                if !cp.constraints.contains(c) {
                                    cp.constraints.push(c.clone());
                                }
                            }
                        }
                    }
                    for env in &body_info.required_env_vars {
                        if !class_req_env.contains(env) {
                            class_req_env.push(env.clone());
                        }
                    }
                    for c in &body_info.required_constants {
                        if !class_req_consts.contains(c) {
                            class_req_consts.push(c.clone());
                        }
                    }
                }
                if !m_meta.is_public {
                    let param_cs: Vec<Vec<String>> = m_meta
                        .parameters
                        .iter()
                        .map(|p| body_info.param_constraints.get(&p.name).cloned().unwrap_or_default())
                        .collect();
                    helper_methods.insert(
                        m_meta.name.clone(),
                        HelperSummary {
                            param_constraints: param_cs,
                            side_effects: body_info.detected_side_effects,
                            throws: body_info.throws,
                            required_env_vars: body_info.required_env_vars,
                            required_constants: body_info.required_constants,
                            calls_exit: body_info.calls_exit,
                        },
                    );
                }
            }
        }
    }
    // Propagate multi-hop helper calls within helpers (e.g., render -> secretToken -> loadFromEnv)
    for _ in 0..3 {
        let helper_snapshot = helper_methods.clone();
        for (h_name, summary) in helper_methods.iter_mut() {
            if let Some((other_m, other_meta, _)) = raw_methods.iter().find(|(_, mm, _)| !mm.is_public && mm.name == *h_name) {
                if let MethodBody::Concrete(block) = &other_m.body {
                    let sub_info = analyze_method_body(
                        parsed,
                        scope,
                        Some(&ctx),
                        h_name,
                        block.statements.as_slice(),
                        &other_meta.parameters,
                    );
                    for (callee, arg_params) in &sub_info.called_self_helpers {
                        if let Some(target_h) = helper_snapshot.get(callee) {
                            if target_h.calls_exit {
                                summary.calls_exit = true;
                            }
                            for env in &target_h.required_env_vars {
                                if !summary.required_env_vars.contains(env) {
                                    summary.required_env_vars.push(env.clone());
                                }
                            }
                            for c in &target_h.required_constants {
                                if !summary.required_constants.contains(c) {
                                    summary.required_constants.push(c.clone());
                                }
                            }
                            for se in &target_h.side_effects {
                                if !summary.side_effects.iter().any(|e| e.effect_type == se.effect_type && e.target == se.target) {
                                    summary.side_effects.push(se.clone());
                                }
                            }
                            for t in &target_h.throws {
                                if !summary.throws.contains(t) {
                                    summary.throws.push(t.clone());
                                }
                            }
                            for (arg_idx, maybe_caller_p) in arg_params.iter().enumerate() {
                                if let (Some(cp_name), Some(callee_cs)) =
                                    (maybe_caller_p, target_h.param_constraints.get(arg_idx))
                                {
                                    if let Some(p_idx) = other_meta.parameters.iter().position(|p| p.name == *cp_name) {
                                        if let Some(dst) = summary.param_constraints.get_mut(p_idx) {
                                            for cs_val in callee_cs {
                                                if !dst.contains(cs_val) {
                                                    dst.push(cs_val.clone());
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if !ctor_calls_exit {
        for callee in &ctor_called_helpers {
            if helper_methods.get(callee).is_some_and(|h| h.calls_exit) {
                ctor_calls_exit = true;
                break;
            }
        }
    }

    let mut non_null_factories = Vec::new();
    let mut nullable_factories = Vec::new();
    let mut methods = Vec::with_capacity(raw_methods.len());
    let mut method_callees: Vec<Vec<String>> = Vec::with_capacity(raw_methods.len());
    for (m_ast, mut m_meta, candidate_factory) in raw_methods {
        let mut called_methods = Vec::new();
        if let MethodBody::Concrete(block) = &m_ast.body {
            let body_info = analyze_method_body(
                parsed,
                scope,
                Some(&ctx),
                &m_meta.name,
                block.statements.as_slice(),
                &m_meta.parameters,
            );
            for (callee, _) in &body_info.called_self_helpers {
                if !called_methods.contains(callee) {
                    called_methods.push(callee.clone());
                }
            }
            apply_body_analysis(&mut m_meta, body_info, &helper_methods);
        }
        method_callees.push(called_methods);
        for env in &class_req_env {
            if !m_meta.required_env_vars.contains(env) {
                m_meta.required_env_vars.push(env.clone());
            }
        }
        for c in &class_req_consts {
            if !m_meta.required_constants.contains(c) {
                m_meta.required_constants.push(c.clone());
            }
        }
        if let Some(is_nullable_factory) = candidate_factory {
            let sig = FactorySignature {
                name: m_meta.name.clone(),
                parameters: m_meta.parameters.clone(),
            };
            if is_nullable_factory {
                nullable_factories.push(sig);
            } else {
                non_null_factories.push(sig);
            }
        }
        methods.push(m_meta);
    }
    for _ in 0..methods.len().min(4) {
        let exiting_names: BTreeSet<String> = methods
            .iter()
            .filter(|m| m.calls_exit)
            .map(|m| m.name.clone())
            .collect();
        let mut changed = false;
        for (idx, m) in methods.iter_mut().enumerate() {
            if !m.calls_exit && method_callees[idx].iter().any(|c| exiting_names.contains(c)) {
                m.calls_exit = true;
                changed = true;
            }
            if m.name == "__construct" && m.calls_exit && !ctor_calls_exit {
                ctor_calls_exit = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    static_factories.extend(if !non_null_factories.is_empty() {
        non_null_factories
    } else {
        nullable_factories
    });

    PhpClassMetadata {
        namespace: scope.namespace.clone(),
        class_name,
        is_abstract,
        implements,
        private_constructor,
        constructor_params,
        static_factories,
        public_properties,
        methods,
        ctor_calls_exit,
        requires_fallback,
    }
}

fn extract_standalone_function<'arena>(
    func: &Function<'arena>,
    parsed: &ParsedPhp<'arena>,
    scope: &ImportScope,
) -> PhpMethodMetadata {
    let f_name = bytes_str(func.name.value).to_string();
    let doc_info = parse_docblock_info(docblock_for(parsed, func), scope);
    let mut dummy_props = Vec::new();
    let params = extract_parameters(
        &func.parameter_list.parameters,
        parsed,
        scope,
        &doc_info,
        false,
        &mut dummy_props,
    );
    let return_type = func
        .return_type_hint
        .as_ref()
        .map(|r| format_hint_cst(&r.hint, scope, &parsed.names))
        .or(doc_info.return_type);

    let mut meta = PhpMethodMetadata {
        name: f_name.clone(),
        is_static: false,
        is_public: true,
        parameters: params,
        return_type,
        returned_callable_params: Vec::new(),
        detected_side_effects: Vec::new(),
        throws: doc_info.throws,
        relational_constraints: Vec::new(),
        sequential_mock_targets: Vec::new(),
        has_catch_block: false,
        calls_exit: false,
        emitted_events: Vec::new(),
        ctor_constraints: BTreeMap::new(),
        reads_props: Vec::new(),
        writes_props: Vec::new(),
        mock_call_hints: Vec::new(),
        line_range: Some(line_range_of(&parsed.file, func)),
        required_env_vars: Vec::new(),
        required_constants: Vec::new(),
    };

    let body_info = analyze_method_body(
        parsed,
        scope,
        None,
        &f_name,
        func.body.statements.as_slice(),
        &meta.parameters,
    );
    apply_body_analysis(&mut meta, body_info, &BTreeMap::new());
    meta
}

fn extract_parameters<'arena>(
    params: &mago_syntax::cst::sequence::TokenSeparatedSequence<'arena, FunctionLikeParameter<'arena>>,
    parsed: &ParsedPhp<'arena>,
    scope: &ImportScope,
    doc_info: &crate::mago_parse::DocblockInfo,
    is_ctor: bool,
    public_properties: &mut Vec<String>,
) -> Vec<ParameterDefinition> {
    let mut out = Vec::new();
    for p in params.iter() {
        let name = bytes_str(p.variable.name).trim_start_matches('$').to_string();
        if is_ctor && p.modifiers.iter().any(|m| matches!(m, Modifier::Public(_))) {
            if !public_properties.contains(&name) {
                public_properties.push(name.clone());
            }
        }
        let native_ty = p
            .hint
            .as_ref()
            .map(|h| format_hint_cst(h, scope, &parsed.names));
        let doc_ty = doc_info.param_types.get(&name).cloned();
        let param_type = match (native_ty, doc_ty) {
            (Some(nt), Some(dt))
                if matches!(nt.as_str(), "array" | "mixed" | "iterable")
                    && (dt.contains("[]") || dt.contains('<') || dt.contains('\\')) =>
            {
                dt
            }
            (Some(nt), _) => nt,
            (None, Some(dt)) => dt,
            (None, None) => "mixed".to_string(),
        };

        let is_variadic = p.is_variadic();
        let mut constraints = Vec::new();
        if is_variadic {
            constraints.push("variadic".to_string());
        }
        if let Some(cb_ret) = doc_info.param_cb_returns.get(&name) {
            constraints.push(format!("cb_return:{}", cb_ret));
        }
        let default_value = p
            .default_value
            .as_ref()
            .and_then(|dv| eval_param_default(dv.value));

        out.push(ParameterDefinition {
            name,
            param_type,
            constraints,
            default_value,
        });
    }
    out
}

fn resolve_self_return_type(raw: &str, fqcn: &str) -> String {
    raw.split('|')
        .map(|part| {
            let trimmed = part.trim();
            if trimmed == "self" || trimmed == "static" {
                fqcn.to_string()
            } else {
                trimmed.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("|")
}

fn eval_class_const_str_expr(expr: &Expression<'_>, known: &BTreeMap<String, String>) -> Option<String> {
    if let Some(s) = eval_php_string_literal(expr) {
        return Some(s);
    }
    match expr.unparenthesized() {
        Expression::Binary(bin)
            if matches!(
                bin.operator,
                mago_syntax::cst::cst::binary::BinaryOperator::StringConcat(_)
            ) =>
        {
            let l = eval_class_const_str_expr(bin.lhs, known)?;
            let r = eval_class_const_str_expr(bin.rhs, known)?;
            Some(format!("{}{}", l, r))
        }
        Expression::Access(mago_syntax::cst::cst::access::Access::ClassConstant(cc)) => {
            if let mago_syntax::cst::cst::class_like::member::ClassLikeConstantSelector::Identifier(
                cid,
            ) = cc.constant
            {
                let cname = bytes_str(cid.value);
                if matches!(cc.class.unparenthesized(), Expression::Self_(_) | Expression::Static(_))
                {
                    return known.get(cname).cloned();
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_class_constants_map(c: &ClassLikeConstant<'_>, out: &mut BTreeMap<String, String>) {
    for item in c.items.iter() {
        let k = bytes_str(item.name.value).to_string();
        if let Some(v) = eval_class_const_str_expr(item.value, out) {
            out.insert(k, v);
        } else if let Some(i) = eval_int_default(item.value) {
            out.insert(k, i.to_string());
        }
    }
}

fn eval_int_default(expr: &Expression<'_>) -> Option<i64> {
    match expr.unparenthesized() {
        Expression::Literal(Literal::Integer(i)) => i.value.and_then(|u| i64::try_from(u).ok()),
        Expression::UnaryPrefix(u) if matches!(u.operator, UnaryPrefixOperator::Negation(_)) => {
            eval_int_default(u.operand).map(|v| -v)
        }
        _ => None,
    }
}

fn collect_public_properties(prop: &Property<'_>, out: &mut Vec<String>) {
    match prop {
        Property::Plain(p) => {
            let is_priv_or_prot = p
                .modifiers
                .iter()
                .any(|m| matches!(m, Modifier::Private(_) | Modifier::Protected(_)));
            if !is_priv_or_prot {
                for item in p.items.iter() {
                    let var = match item {
                        PropertyItem::Abstract(a) => &a.variable,
                        PropertyItem::Concrete(c) => &c.variable,
                    };
                    let pname = bytes_str(var.name).trim_start_matches('$').to_string();
                    if !out.contains(&pname) {
                        out.push(pname);
                    }
                }
            }
        }
        Property::Hooked(h) => {
            let is_priv_or_prot = h
                .modifiers
                .iter()
                .any(|m| matches!(m, Modifier::Private(_) | Modifier::Protected(_)));
            if !is_priv_or_prot {
                let var = match &h.item {
                    PropertyItem::Abstract(a) => &a.variable,
                    PropertyItem::Concrete(c) => &c.variable,
                };
                let pname = bytes_str(var.name).trim_start_matches('$').to_string();
                if !out.contains(&pname) {
                    out.push(pname);
                }
            }
        }
    }
}

fn is_non_target_magic_method(name: &str) -> bool {
    name.starts_with("__") && !matches!(name, "__toString" | "__debugInfo")
}

fn is_dependency_object_type(ty: &str) -> bool {
    ty.split(|c| c == '|' || c == '&').any(|part| {
        let t = part.trim().trim_start_matches('?').to_ascii_lowercase();
        if matches!(
            t.as_str(),
            "string"
                | "int"
                | "integer"
                | "float"
                | "double"
                | "bool"
                | "boolean"
                | "true"
                | "false"
                | "array"
                | "mixed"
                | "iterable"
                | "callable"
                | "null"
                | "void"
                | "never"
                | "object"
                | "resource"
                | ""
        ) {
            return false;
        }
        !t.ends_with("[]") && !t.starts_with("array<") && !t.starts_with("list<")
    })
}

fn collect_property_default_reqs(
    prop: &Property<'_>,
    req_env: &mut Vec<String>,
    req_consts: &mut Vec<String>,
) {
    match prop {
        Property::Plain(p) => {
            for item in p.items.iter() {
                if let PropertyItem::Concrete(c) = item {
                    scan_expr_for_env_and_constants(c.value, req_env, req_consts);
                }
            }
        }
        Property::Hooked(h) => {
            if let PropertyItem::Concrete(c) = &h.item {
                scan_expr_for_env_and_constants(c.value, req_env, req_consts);
            }
        }
    }
}

fn eval_param_default(expr: &Expression<'_>) -> Option<serde_json::Value> {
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
        Expression::UnaryPrefix(u) if matches!(u.operator, UnaryPrefixOperator::Negation(_)) => {
            eval_param_default(u.operand).and_then(|v| {
                if let Some(i) = v.as_i64() {
                    Some(serde_json::json!(-i))
                } else if let Some(f) = v.as_f64() {
                    Some(serde_json::json!(-f))
                } else {
                    None
                }
            })
        }
        Expression::Array(a) if a.elements.is_empty() => Some(serde_json::json!([])),
        Expression::LegacyArray(a) if a.elements.is_empty() => Some(serde_json::json!([])),
        _ => None,
    }
}
