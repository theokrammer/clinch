use std::collections::BTreeMap;
use regex::Regex;
use sha2::{Digest, Sha256};
use autotest_core::{
    DetectedSideEffect, FactorySignature, MockCallHint, ParameterDefinition, ScenarioDocument,
    SignatureDefinition, SourceMetadata, TargetDefinition, TargetKind,
};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum TsExtractorError {
    #[error("Parse error: {0}")]
    ParseError(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct TsClassMetadata {
    pub class_name: String,
    pub is_exported: bool,
    pub is_abstract: bool,
    pub implements: Vec<String>,
    pub private_constructor: bool,
    pub constructor_params: Vec<ParameterDefinition>,
    pub static_factories: Vec<FactorySignature>,
    pub public_properties: Vec<String>,
    pub private_properties: Vec<String>,
    pub methods: Vec<TsMethodMetadata>,
    pub requires_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct TsMethodMetadata {
    pub name: String,
    pub is_static: bool,
    pub is_public: bool,
    pub is_async: bool,
    pub parameters: Vec<ParameterDefinition>,
    pub return_type: Option<String>,
    pub returned_callable_params: Vec<ParameterDefinition>,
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
    pub line_range: Option<[usize; 2]>,
    pub required_env_vars: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TsFunctionMetadata {
    pub name: String,
    pub is_exported: bool,
    pub is_async: bool,
    pub parameters: Vec<ParameterDefinition>,
    pub return_type: Option<String>,
    pub returned_callable_params: Vec<ParameterDefinition>,
    pub detected_side_effects: Vec<DetectedSideEffect>,
    pub metadata_keys: Vec<String>,
    pub throws: Vec<String>,
    pub relational_constraints: Vec<String>,
    pub sequential_mock_targets: Vec<String>,
    pub has_catch_block: bool,
    pub emitted_events: Vec<String>,
    pub mock_call_hints: Vec<MockCallHint>,
    pub line_range: Option<[usize; 2]>,
    pub required_env_vars: Vec<String>,
}

pub struct TsPrecheckExtractor;

impl TsPrecheckExtractor {
    pub fn extract_source(file_path: &str, content: &str) -> Result<ScenarioDocument, TsExtractorError> {
        let (classes, interfaces, functions) = Self::parse_typescript(content)?;
        let (impl_hash, _public_contract_hash) = Self::compute_hashes(content, &classes, &interfaces, &functions);
        let clean_for_globals = Self::strip_decorators(&Self::strip_comments(content));
        let non_node_global = Self::has_top_level_non_node_global(&clean_for_globals);

        let mut targets = Vec::new();
        let mut dependencies = BTreeMap::new();

        for class in &classes {
            if !class.is_exported {
                continue;
            }

            for method in &class.methods {
                if !method.is_public || method.name.starts_with('_') {
                    continue;
                }

                let target_id = format!("{}.{}", class.class_name, method.name);
                let kind = if method.is_static {
                    TargetKind::Function
                } else {
                    TargetKind::Method
                };

                // Track injected dependencies as type contracts
                for dep in &class.constructor_params {
                    let type_name = dep.param_type.trim();
                    if !type_name.is_empty()
                        && !["string", "number", "boolean", "any", "unknown", "object"].contains(&type_name)
                    {
                        dependencies.insert(
                            type_name.to_string(),
                            "contract_sha256:discovered".to_string(),
                        );
                    }
                }

                let mut ctor_args_for_target = class.constructor_params.clone();
                for ctor_p in &mut ctor_args_for_target {
                    if let Some(extra) = method.ctor_constraints.get(&ctor_p.name) {
                        for c in extra {
                            if !ctor_p.constraints.contains(c) {
                                ctor_p.constraints.push(c.clone());
                            }
                        }
                    }
                }

                targets.push(TargetDefinition {
                    id: target_id,
                    kind,
                    signature: SignatureDefinition {
                        constructor_args: ctor_args_for_target,
                        parameters: method.parameters.clone(),
                        return_type: method.return_type.clone(),
                        static_factories: class.static_factories.clone(),
                        implements: class.implements.clone(),
                        private_constructor: class.private_constructor,
                        is_abstract: class.is_abstract,
                        returned_callable_params: method.returned_callable_params.clone(),
                    },
                    detected_side_effects: method.detected_side_effects.clone(),
                    metadata_keys: method.metadata_keys.clone(),
                    relational_constraints: method.relational_constraints.clone(),
                    sequential_mock_targets: method.sequential_mock_targets.clone(),
                    has_catch_block: method.has_catch_block,
                    emitted_events: method.emitted_events.clone(),
                    reads_props: method.reads_props.clone(),
                    writes_props: method.writes_props.clone(),
                    mock_call_hints: method.mock_call_hints.clone(),
                    line_range: method.line_range,
                    required_env_vars: method.required_env_vars.clone(),
                    required_constants: Vec::new(),
                    scenarios: Vec::new(),
                });
            }
        }

        // Top-level standalone functions (only exported functions can be imported by test runners)
        for func in &functions {
            if !func.is_exported {
                continue;
            }

            targets.push(TargetDefinition {
                id: func.name.clone(),
                kind: TargetKind::Function,
                signature: SignatureDefinition {
                    constructor_args: Vec::new(),
                    parameters: func.parameters.clone(),
                    return_type: func.return_type.clone(),
                    static_factories: Vec::new(),
                    implements: Vec::new(),
                    private_constructor: false,
                    is_abstract: false,
                    returned_callable_params: func.returned_callable_params.clone(),
                },
                detected_side_effects: func.detected_side_effects.clone(),
                metadata_keys: func.metadata_keys.clone(),
                relational_constraints: func.relational_constraints.clone(),
                sequential_mock_targets: func.sequential_mock_targets.clone(),
                has_catch_block: func.has_catch_block,
                emitted_events: func.emitted_events.clone(),
                reads_props: Vec::new(),
                writes_props: Vec::new(),
                mock_call_hints: func.mock_call_hints.clone(),
                line_range: func.line_range,
                required_env_vars: func.required_env_vars.clone(),
                required_constants: Vec::new(),
                scenarios: Vec::new(),
            });
        }

        let analyzer_name = if classes.iter().any(|c| c.requires_fallback) {
            "oxc-parser+ts-compiler-fallback@1.0.0"
        } else {
            "oxc-parser@1.0.0"
        };

        if non_node_global {
            for target in &mut targets {
                if !target
                    .detected_side_effects
                    .iter()
                    .any(|e| e.target == "runtime.non_node_global")
                {
                    target.detected_side_effects.push(DetectedSideEffect {
                        effect_type: "unmockable_side_effect".to_string(),
                        target: "runtime.non_node_global".to_string(),
                        mockable: false,
                    });
                }
            }
        }

        Ok(ScenarioDocument {
            schema: Some("https://autotest.dev/schema/scenario.v1.schema.json".to_string()),
            schema_version: "1.0".to_string(),
            source: SourceMetadata {
                file: file_path.to_string(),
                content_hash: impl_hash,
                analyzer: analyzer_name.to_string(),
                dependencies,
            },
            fixtures: BTreeMap::new(),
            targets,
        })
    }

    pub fn compute_hashes(
        content: &str,
        classes: &[TsClassMetadata],
        interfaces: &[String],
        functions: &[TsFunctionMetadata],
    ) -> (String, String) {
        let mut hasher_impl = Sha256::new();
        hasher_impl.update(content.as_bytes());
        let impl_hash = format!("sha256:{:x}", hasher_impl.finalize());

        let mut hasher_contract = Sha256::new();
        for iface in interfaces {
            hasher_contract.update(iface.as_bytes());
            hasher_contract.update(b";");
        }

        for class in classes {
            if !class.is_exported {
                continue;
            }
            hasher_contract.update(class.class_name.as_bytes());
            for ctor_p in &class.constructor_params {
                hasher_contract.update(ctor_p.name.as_bytes());
                hasher_contract.update(ctor_p.param_type.as_bytes());
            }
            for prop in &class.public_properties {
                hasher_contract.update(prop.as_bytes());
            }
            for method in &class.methods {
                if method.is_public {
                    hasher_contract.update(method.name.as_bytes());
                    for p in &method.parameters {
                        hasher_contract.update(p.name.as_bytes());
                        hasher_contract.update(p.param_type.as_bytes());
                    }
                    if let Some(ret) = &method.return_type {
                        hasher_contract.update(ret.as_bytes());
                    }
                }
            }
        }

        for func in functions {
            if !func.is_exported && !classes.is_empty() {
                continue;
            }
            hasher_contract.update(func.name.as_bytes());
            for p in &func.parameters {
                hasher_contract.update(p.name.as_bytes());
                hasher_contract.update(p.param_type.as_bytes());
            }
            if let Some(ret) = &func.return_type {
                hasher_contract.update(ret.as_bytes());
            }
        }

        let public_contract_hash = format!("sha256:{:x}", hasher_contract.finalize());
        (impl_hash, public_contract_hash)
    }

    pub fn parse_typescript(
        source: &str,
    ) -> Result<(Vec<TsClassMetadata>, Vec<String>, Vec<TsFunctionMetadata>), TsExtractorError> {
        let jsdoc_by_end_line = Self::collect_jsdoc_param_types_by_line(source);
        let clean_source = Self::strip_decorators(&Self::strip_comments(source));
        let regex_consts = Self::harvest_ts_regex_consts(&clean_source);

        let mut interfaces = Vec::new();
        let iface_re = Regex::new(r"export\s+interface\s+(\w+)").unwrap();
        for cap in iface_re.captures_iter(&clean_source) {
            interfaces.push(cap[1].to_string());
        }

        let mut classes = Vec::new();
        let class_re = Regex::new(
            r"(?m)(?:@\w+(?:\([^)]*\))?\s*)*(export\s+(?:default\s+)?)?(abstract\s+)?class\s+(\w+)(?:<[^>]+>)?(?:\s+extends\s+([\w.<>]+))?(?:\s+implements\s+([\w,\s.<>]+))?\s*\{"
        )
        .unwrap();

        for cap in class_re.captures_iter(&clean_source) {
            if Self::brace_depth_at(&clean_source, cap.get(0).unwrap().start()) != 0 {
                continue;
            }
            let is_exported = cap.get(1).is_some();
            let is_abstract = cap.get(2).is_some();
            let class_name = cap[3].to_string();
            let mut implements = Vec::new();
            if let Some(ext) = cap.get(4) {
                let name = ext.as_str().split('<').next().unwrap_or("").trim();
                if !name.is_empty() {
                    implements.push(name.to_string());
                }
            }
            if let Some(imp) = cap.get(5) {
                for iface in imp.as_str().split(',') {
                    let name = iface.split('<').next().unwrap_or("").trim();
                    if !name.is_empty() {
                        implements.push(name.to_string());
                    }
                }
            }
            let class_start = cap.get(0).unwrap().end();

            let class_body = Self::extract_braced_block(&clean_source[class_start - 1..])
                .unwrap_or_default();

            let mut constructor_params = Vec::new();
            let mut private_constructor = false;
            let mut static_factories: Vec<FactorySignature> = Vec::new();
            let mut public_properties = Vec::new();
            let mut private_properties = Vec::new();
            let mut methods: Vec<TsMethodMetadata> = Vec::new();
            let mut requires_fallback = false;

            // Check for complex TypeScript types requiring fallback to Compiler API
            if class_body.contains("extends infer") || (class_body.contains("keyof") && class_body.contains("typeof")) {
                requires_fallback = true;
            }

            // Detect #private properties and public properties
            let prop_re = Regex::new(
                r"(?m)^\s*(public\s+|private\s+|protected\s+|readonly\s+)*(#?\w+)(?:\s*:\s*([^;=]+))?(?:\s*=[^;]+)?;"
            ).unwrap();

            for p_cap in prop_re.captures_iter(&class_body) {
                let modifiers = p_cap.get(1).map_or("", |m| m.as_str());
                let prop_name = p_cap[2].to_string();

                if prop_name.starts_with('#') || modifiers.contains("private") {
                    private_properties.push(prop_name);
                } else if !modifiers.contains("protected") && !prop_name.starts_with('_') {
                    public_properties.push(prop_name);
                }
            }

            // Extract Constructor (balanced parens so default values like `= new ApplicationConfig()` work)
            let ctor_re = Regex::new(r"(?m)^\s*(public\s+|protected\s+|private\s+)?constructor\s*\(").unwrap();
            if let Some(ctor_match) = ctor_re.captures(&class_body) {
                let full = ctor_match.get(0).unwrap();
                if Self::brace_depth_at(&class_body, full.start()) == 0 {
                    if let Some(vis) = ctor_match.get(1) {
                        let v = vis.as_str().trim();
                        if v == "private" || v == "protected" {
                            private_constructor = true;
                        }
                    }
                    if let Some(params_str) = Self::extract_balanced_parens(&class_body[full.end() - 1..]) {
                        constructor_params = Self::parse_parameters(&params_str);
                        let after_ctor_parens = (full.end() - 1) + params_str.len() + 2;
                        if after_ctor_parens <= class_body.len() {
                            if let Some(ctor_body) = Self::extract_braced_block(&class_body[after_ctor_parens..]) {
                                Self::extract_branch_constraints_with_regex(&ctor_body, &mut constructor_params, &regex_consts);
                            }
                        }

                        // Parameter properties (e.g. constructor(public name: string, private id: number))
                        for raw_param in Self::split_top_level_commas(&params_str) {
                            let trimmed = raw_param.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if trimmed.starts_with("public ") || (trimmed.contains("readonly ") && !trimmed.contains("private ") && !trimmed.contains("protected ")) {
                                let name_part = trimmed.split(':').next().unwrap_or("").trim();
                                let p_name = name_part.split_whitespace().last().unwrap_or("");
                                if !p_name.is_empty() && !public_properties.contains(&p_name.to_string()) {
                                    public_properties.push(p_name.to_string());
                                }
                            } else if trimmed.starts_with("private ") {
                                let name_part = trimmed.split(':').next().unwrap_or("").trim();
                                let p_name = name_part.split_whitespace().last().unwrap_or("");
                                if !p_name.is_empty() {
                                    private_properties.push(p_name.to_string());
                                }
                            }
                        }
                    }
                }
            }

            // Extract Static Factory Methods
            let factory_re = Regex::new(
                r"(?m)^\s*(?:public\s+)?static\s+(\w+)\s*\(([^)]*)\)\s*:\s*(\w+)"
            ).unwrap();
            for f_cap in factory_re.captures_iter(&class_body) {
                let fn_name = f_cap[1].to_string();
                let f_params = Self::parse_parameters(&f_cap[2]);
                let ret_type = &f_cap[3];
                if ret_type == &class_name || ret_type == "Self" || ret_type == "this" {
                    if !static_factories.iter().any(|f| f.name == fn_name) {
                        static_factories.push(FactorySignature {
                            name: fn_name,
                            parameters: f_params,
                        });
                    }
                }
            }
            if static_factories.is_empty() {
                let simple_factory_re = Regex::new(r"(?m)^\s*(?:public\s+)?static\s+(create|from|of)\s*\(([^)]*)\)").unwrap();
                for f_cap in simple_factory_re.captures_iter(&class_body) {
                    let fn_name = f_cap[1].to_string();
                    let f_params = Self::parse_parameters(&f_cap[2]);
                    if !static_factories.iter().any(|f| f.name == fn_name) {
                        static_factories.push(FactorySignature {
                            name: fn_name,
                            parameters: f_params,
                        });
                    }
                }
            }

            // Extract Methods (depth-0 class members only, capturing all modifiers, with balanced parens & multi-line generics)
            let method_re = Regex::new(
                r"(?m)^\s*((?:(?:public|private|protected|static|async|readonly|override|abstract|get|set)\s+)*)(\w+)\s*(?:<[^;{]+?>)?\s*\("
            ).unwrap();

            // Candidates: (match_start, name_offset, modifiers, name, open_paren_idx, is_arrow_field)
            let mut method_cands: Vec<(usize, usize, String, String, usize, bool)> = Vec::new();
            for m_cap in method_re.captures_iter(&class_body) {
                let full_match = m_cap.get(0).unwrap();
                let lead = full_match.as_str().len() - full_match.as_str().trim_start().len();
                method_cands.push((
                    full_match.start(),
                    full_match.start() + lead,
                    m_cap.get(1).map_or("", |m| m.as_str()).to_string(),
                    m_cap[2].to_string(),
                    full_match.end() - 1,
                    false,
                ));
            }
            // Class-field arrow methods: `name = (args): T => { ... }` / `name: Type = <T>(args) => { ... }`
            let field_arrow_re = Regex::new(
                r"(?m)^\s*((?:(?:public|private|protected|static|readonly|override)\s+)*)(\w+)\s*(?::\s*[^=\n]+?)?=\s*(?:async\s+)?(?:<[^()]*?>\s*)?\("
            ).unwrap();
            for m_cap in field_arrow_re.captures_iter(&class_body) {
                let full_match = m_cap.get(0).unwrap();
                let lead = full_match.as_str().len() - full_match.as_str().trim_start().len();
                method_cands.push((
                    full_match.start(),
                    full_match.start() + lead,
                    m_cap.get(1).map_or("", |m| m.as_str()).to_string(),
                    m_cap[2].to_string(),
                    full_match.end() - 1,
                    true,
                ));
            }

            for (match_start, name_off, modifiers, method_name, open_paren_idx, is_arrow_field) in method_cands {
                let modifiers = modifiers.as_str();
                if Self::brace_depth_at(&class_body, match_start) != 0 {
                    continue;
                }

                if method_name == "constructor"
                    || ["if", "while", "for", "switch", "catch", "function", "return"].contains(&method_name.as_str())
                {
                    continue;
                }

                // Skip getter/setter accessors and abstract declarations
                if modifiers.contains("get ")
                    || modifiers.contains("set ")
                    || modifiers.contains("abstract ")
                {
                    continue;
                }

                let Some((raw_params, mut return_type, body_brace_idx)) =
                    Self::extract_signature_from_paren(&class_body, open_paren_idx)
                else {
                    continue;
                };
                if is_arrow_field {
                    let after_close = open_paren_idx + raw_params.len() + 2;
                    if after_close > body_brace_idx || !class_body[after_close..body_brace_idx].trim_end().ends_with("=>") {
                        continue;
                    }
                    return_type = return_type
                        .map(|r| r.trim_end_matches("=>").trim().to_string())
                        .filter(|r| !r.is_empty());
                }

                let is_static = modifiers.contains("static");
                let is_async = modifiers.contains("async");
                let is_public = !modifiers.contains("private") && !modifiers.contains("protected");

                let mut parameters = Self::parse_parameters(&raw_params);
                Self::apply_jsdoc_param_types(
                    &mut parameters,
                    Self::line_at(&clean_source, class_start + name_off),
                    &jsdoc_by_end_line,
                );

                // Find method body to check side effects, branch literals, and throws
                let method_body = Self::extract_braced_block(&class_body[body_brace_idx..])
                    .unwrap_or_default();

                if return_type.is_none() {
                    return_type = Self::infer_new_return_type(&method_body);
                }

                let returned_callable_params = Self::extract_returned_callable_params(
                    &method_body,
                    return_type.as_deref(),
                    &regex_consts,
                );

                Self::extract_branch_constraints_with_regex(&method_body, &mut parameters, &regex_consts);

                // Sync static factory signature with full body-extracted parameter constraints
                if is_public && is_static {
                    let is_factory_ret = return_type
                        .as_deref()
                        .map(|rt| rt == class_name || rt == "Self" || rt == "this")
                        .unwrap_or(false)
                        || matches!(
                            method_name.as_str(),
                            "create" | "from" | "of" | "fromISO" | "fromSQL" | "fromHTTP" | "fromRFC2822"
                        );
                    if is_factory_ret {
                        if let Some(existing_f) = static_factories.iter_mut().find(|f| f.name == method_name) {
                            existing_f.parameters = parameters.clone();
                        } else {
                            static_factories.push(FactorySignature {
                                name: method_name.clone(),
                                parameters: parameters.clone(),
                            });
                        }
                    }
                }

                let mut detected_side_effects = Self::detect_side_effects(&method_body);
                if class_body.contains("randomStringGenerator(")
                    && !detected_side_effects.iter().any(|e| e.effect_type == "rng")
                {
                    detected_side_effects.push(DetectedSideEffect {
                        effect_type: "rng".to_string(),
                        target: "random".to_string(),
                        mockable: true,
                    });
                }
                if class_body.contains("new Promise")
                    && (method_body.contains("return this.promise")
                        || method_body.contains("return this.settledPromise")
                        || method_body.contains("return this.wait()"))
                {
                    detected_side_effects.push(DetectedSideEffect {
                        effect_type: "unmockable_side_effect".to_string(),
                        target: "async.deferred_promise".to_string(),
                        mockable: false,
                    });
                }
                let throws = Self::detect_throws(&method_body);
                let metadata_keys = Self::extract_metadata_keys(&method_body);
                let relational_constraints = Self::extract_relational_and_compound_ts(&method_body, &parameters);
                let has_catch_block = method_body.contains("catch (") || method_body.contains("catch(") || method_body.contains("catch {");
                let emitted_events = Self::extract_emitted_events_ts(&method_body);
                let ctor_constraints = Self::extract_ts_ctor_prop_constraints(&method_body, &constructor_params);
                let sequential_mock_targets = Self::detect_sequential_mocks_ts(&method_body, &detected_side_effects);
                let (reads_props, writes_props) = Self::extract_ts_prop_accesses(&method_body, &constructor_params);
                let mock_call_hints = Self::extract_ts_mock_call_hints(&method_body, &constructor_params);
                let required_env_vars = Self::extract_ts_env_vars(&clean_source, &method_body);

                let meta = TsMethodMetadata {
                    name: method_name.clone(),
                    is_static,
                    is_public,
                    is_async,
                    parameters,
                    return_type,
                    returned_callable_params,
                    detected_side_effects,
                    metadata_keys,
                    throws,
                    relational_constraints,
                    sequential_mock_targets,
                    has_catch_block,
                    emitted_events,
                    ctor_constraints,
                    reads_props,
                    writes_props,
                    mock_call_hints,
                    line_range: Some([
                        Self::line_at(&clean_source, class_start + name_off),
                        Self::line_at(
                            &clean_source,
                            class_start + body_brace_idx + if method_body.is_empty() { 0 } else { method_body.len() + 1 },
                        ),
                    ]),
                    required_env_vars,
                };
                if let Some(existing) = methods.iter_mut().find(|m| m.name == method_name && m.is_static == is_static) {
                    *existing = meta;
                } else {
                    methods.push(meta);
                }
            }

            classes.push(TsClassMetadata {
                class_name,
                is_exported,
                is_abstract,
                implements,
                private_constructor,
                constructor_params,
                static_factories,
                public_properties,
                private_properties,
                methods,
                requires_fallback,
            });
        }

        // Extract Top-Level / Standalone Functions (depth-0 only)
        let mut functions: Vec<TsFunctionMetadata> = Vec::new();

        // 1. function declarations: export (default )?(async )?function name(...)
        let fn_decl_re = Regex::new(
            r"(?m)^\s*(export\s+(?:default\s+)?)?(?:async\s+)?function(?:\s+(\w+))?\s*(?:<[^;{]+?>)?\s*\("
        ).unwrap();

        for f_cap in fn_decl_re.captures_iter(&clean_source) {
            let full_match = f_cap.get(0).unwrap();
            if Self::brace_depth_at(&clean_source, full_match.start()) != 0 {
                continue;
            }
            let open_paren_idx = full_match.end() - 1;
            let Some((raw_params, mut ret_type, body_brace_idx)) =
                Self::extract_signature_from_paren(&clean_source, open_paren_idx)
            else {
                continue;
            };
            let is_exported = f_cap.get(1).is_some();
            let fn_name = f_cap.get(2).map_or("default", |m| m.as_str()).to_string();

            let mut parameters = Self::parse_parameters(&raw_params);
            let decl_off = full_match.start() + (full_match.as_str().len() - full_match.as_str().trim_start().len());
            Self::apply_jsdoc_param_types(&mut parameters, Self::line_at(&clean_source, decl_off), &jsdoc_by_end_line);
            let fn_body = Self::extract_braced_block(&clean_source[body_brace_idx..]).unwrap_or_default();
            if ret_type.is_none() {
                ret_type = Self::infer_new_return_type(&fn_body);
            }
            let returned_callable_params = Self::extract_returned_callable_params(
                &fn_body,
                ret_type.as_deref(),
                &regex_consts,
            );
            Self::extract_branch_constraints_with_regex(&fn_body, &mut parameters, &regex_consts);
            let mut detected_side_effects = Self::detect_side_effects(&fn_body);
            if fn_name.to_lowercase().contains("random")
                && !detected_side_effects.iter().any(|e| e.effect_type == "rng")
            {
                detected_side_effects.push(DetectedSideEffect {
                    effect_type: "rng".to_string(),
                    target: "random".to_string(),
                    mockable: true,
                });
            }
            let throws = Self::detect_throws(&fn_body);
            let metadata_keys = Self::extract_metadata_keys(&fn_body);
            let relational_constraints = Self::extract_relational_and_compound_ts(&fn_body, &parameters);
            let has_catch_block = fn_body.contains("catch (") || fn_body.contains("catch(") || fn_body.contains("catch {");
            let emitted_events = Self::extract_emitted_events_ts(&fn_body);
            let sequential_mock_targets = Self::detect_sequential_mocks_ts(&fn_body, &detected_side_effects);

            let meta = TsFunctionMetadata {
                name: fn_name.clone(),
                is_exported,
                is_async: full_match.as_str().contains("async"),
                parameters,
                return_type: ret_type,
                returned_callable_params,
                detected_side_effects,
                metadata_keys,
                throws,
                relational_constraints,
                sequential_mock_targets,
                has_catch_block,
                emitted_events,
                mock_call_hints: Vec::new(),
                line_range: Some([
                    Self::line_at(&clean_source, full_match.start() + (full_match.as_str().len() - full_match.as_str().trim_start().len())),
                    Self::line_at(&clean_source, body_brace_idx + if fn_body.is_empty() { 0 } else { fn_body.len() + 1 }),
                ]),
                required_env_vars: Self::extract_ts_env_vars(&clean_source, &fn_body),
            };
            if let Some(existing) = functions.iter_mut().find(|f| f.name == fn_name) {
                *existing = meta;
            } else {
                functions.push(meta);
            }
        }

        // 2. arrow / expression assignments: export const/let/var name[: Type] = (async )?(...) => ...
        let fn_expr_re = Regex::new(
            r"(?m)^\s*(export\s+)?(?:const|let|var)\s+(\w+)(?:\s*:\s*[^=;\n]+(?:=>[^=;\n]+)*)?\s*=\s*(?:async\s+)?(?:\(([^)]*)\)|(\w+))\s*(?::\s*([^=>\{\n]+))?\s*=>\s*(\{)?"
        ).unwrap();

        // (start, name_offset, is_exported, name, raw_params, ret_type, fn_start, has_brace, is_async)
        let mut expr_cands: Vec<(usize, usize, bool, String, String, Option<String>, usize, bool, bool)> = Vec::new();
        for f_cap in fn_expr_re.captures_iter(&clean_source) {
            let whole = f_cap.get(0).unwrap();
            let lead = whole.as_str().len() - whole.as_str().trim_start().len();
            expr_cands.push((
                whole.start(),
                whole.start() + lead,
                f_cap.get(1).is_some(),
                f_cap[2].to_string(),
                f_cap.get(3).map_or_else(|| f_cap.get(4).map_or("", |m| m.as_str()), |m| m.as_str()).to_string(),
                f_cap.get(5).map(|m| m.as_str().trim().to_string()),
                whole.end(),
                f_cap.get(6).is_some(),
                whole.as_str().contains("async"),
            ));
        }
        // Generic / multi-line / typed / nested-paren arrows: `export const f[: Type] = <T>(...): R => { ... }`
        let fn_generic_re = Regex::new(
            r"(?m)^\s*(export\s+)?(?:const|let|var)\s+(\w+)(?:\s*:\s*[^=;\n]+(?:=>[^=;\n]+)*)?\s*=\s*(async\s+)?(?:<[^()]*?>\s*)?\("
        ).unwrap();
        for f_cap in fn_generic_re.captures_iter(&clean_source) {
            let whole = f_cap.get(0).unwrap();
            let name = f_cap[2].to_string();
            if expr_cands.iter().any(|c| c.3 == name) {
                continue;
            }
            let open = whole.end() - 1;
            let Some((raw_params, rt, brace_idx)) = Self::extract_signature_from_paren(&clean_source, open) else {
                continue;
            };
            let after_close = open + raw_params.len() + 2;
            if after_close > brace_idx || !clean_source[after_close..brace_idx].trim_end().ends_with("=>") {
                continue;
            }
            let rt = rt
                .map(|r| r.trim_end_matches("=>").trim().to_string())
                .filter(|r| !r.is_empty());
            let lead = whole.as_str().len() - whole.as_str().trim_start().len();
            expr_cands.push((
                whole.start(),
                whole.start() + lead,
                f_cap.get(1).is_some(),
                name,
                raw_params,
                rt,
                brace_idx + 1,
                true,
                f_cap.get(3).is_some(),
            ));
        }

        for (cand_start, name_off, is_exported, fn_name, raw_params, ret_type0, fn_start, has_brace, is_async) in expr_cands {
            if Self::brace_depth_at(&clean_source, cand_start) != 0 {
                continue;
            }
            if functions.iter().any(|f| f.name == fn_name) {
                continue;
            }
            let raw_params = raw_params.as_str();
            let mut ret_type = ret_type0;
            let mut parameters = Self::parse_parameters(raw_params);
            Self::apply_jsdoc_param_types(&mut parameters, Self::line_at(&clean_source, name_off), &jsdoc_by_end_line);

            let returned_callable_params;
            let fn_body = if has_brace {
                let body = Self::extract_braced_block(&clean_source[fn_start - 1..]).unwrap_or_default();
                returned_callable_params = Self::extract_returned_callable_params(
                    &body,
                    ret_type.as_deref(),
                    &regex_consts,
                );
                body
            } else if let Some((full_body, curried_params)) =
                Self::extract_curried_arrow_body(&clean_source[fn_start..], &regex_consts)
            {
                returned_callable_params = Self::enrich_returned_callable_from_type(
                    curried_params,
                    ret_type.as_deref(),
                );
                full_body
            } else {
                returned_callable_params = Self::extract_returned_callable_from_type(ret_type.as_deref());
                clean_source[fn_start..].lines().next().unwrap_or("").to_string()
            };
            if ret_type.is_none() {
                ret_type = Self::infer_new_return_type(&fn_body);
            }
            Self::extract_branch_constraints_with_regex(&fn_body, &mut parameters, &regex_consts);
            let mut detected_side_effects = Self::detect_side_effects(&fn_body);
            if fn_name.to_lowercase().contains("random")
                && !detected_side_effects.iter().any(|e| e.effect_type == "rng")
            {
                detected_side_effects.push(DetectedSideEffect {
                    effect_type: "rng".to_string(),
                    target: "random".to_string(),
                    mockable: true,
                });
            }
            let throws = Self::detect_throws(&fn_body);
            let metadata_keys = Self::extract_metadata_keys(&fn_body);
            let relational_constraints = Self::extract_relational_and_compound_ts(&fn_body, &parameters);
            let has_catch_block = fn_body.contains("catch (") || fn_body.contains("catch(") || fn_body.contains("catch {");
            let emitted_events = Self::extract_emitted_events_ts(&fn_body);
            let sequential_mock_targets = Self::detect_sequential_mocks_ts(&fn_body, &detected_side_effects);

            functions.push(TsFunctionMetadata {
                name: fn_name,
                is_exported,
                is_async,
                parameters,
                return_type: ret_type,
                returned_callable_params,
                detected_side_effects,
                metadata_keys,
                throws,
                relational_constraints,
                sequential_mock_targets,
                has_catch_block,
                emitted_events,
                mock_call_hints: Vec::new(),
                line_range: Some([
                    Self::line_at(&clean_source, name_off),
                    Self::line_at(
                        &clean_source,
                        fn_start + fn_body.len(),
                    ),
                ]),
                required_env_vars: Self::extract_ts_env_vars(&clean_source, &fn_body),
            });
        }

        // Bottom-of-file export promotion: `export { Local [as Alias], ... }` (not re-exports).
        let export_list_re = Regex::new(r"(?m)^\s*export\s*\{([^}]*)\}\s*(from\b)?").unwrap();
        for cap in export_list_re.captures_iter(&clean_source) {
            if cap.get(2).is_some() {
                continue;
            }
            for item in cap[1].split(',') {
                let item = item.trim();
                if item.is_empty() || item.starts_with("type ") {
                    continue;
                }
                let (local, alias) = match item.split_once(" as ") {
                    Some((l, a)) => (l.trim(), a.trim()),
                    None => (item, item),
                };
                if alias == "default" || alias.is_empty() {
                    continue;
                }
                if let Some(c) = classes.iter_mut().find(|c| c.class_name == local) {
                    c.class_name = alias.to_string();
                    c.is_exported = true;
                } else if let Some(f) = functions.iter_mut().find(|f| f.name == local) {
                    f.name = alias.to_string();
                    f.is_exported = true;
                }
            }
        }

        Ok((classes, interfaces, functions))
    }

    fn split_top_level_commas(s: &str) -> Vec<&str> {
        let mut parts = Vec::new();
        let mut depth_angle = 0usize;
        let mut depth_paren = 0usize;
        let mut depth_brace = 0usize;
        let mut depth_bracket = 0usize;
        let mut in_single = false;
        let mut in_double = false;
        let mut prev_bs = false;
        let mut start = 0usize;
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
                    b',' if depth_angle == 0 && depth_paren == 0 && depth_brace == 0 && depth_bracket == 0 => {
                        parts.push(&s[start..i]);
                        start = i + 1;
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        if start <= s.len() {
            parts.push(&s[start..]);
        }
        parts
    }

    fn split_first_top_level(s: &str, target: u8) -> Option<(&str, &str)> {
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
                    _ if b == target && depth_angle == 0 && depth_paren == 0 && depth_brace == 0 && depth_bracket == 0 => {
                        if target == b'=' && i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                            i += 2;
                            continue;
                        }
                        return Some((&s[..i], &s[i + 1..]));
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        None
    }

    fn parse_parameters(params_str: &str) -> Vec<ParameterDefinition> {
        let mut parameters = Vec::new();
        // Strip TypeScript/NestJS decorators such as @Param('id') or @Body()
        let decorator_re = Regex::new(r"@\w+(?:\([^)]*\))?\s*").unwrap();
        let clean_params_str = decorator_re.replace_all(params_str, "");

        for param in Self::split_top_level_commas(&clean_params_str) {
            let trimmed = param.trim();
            if trimmed.is_empty() {
                continue;
            }

            // Handle modifiers like `public readonly x: number`
            let mut without_modifiers = trimmed;
            loop {
                let next = without_modifiers
                    .trim_start_matches("public ")
                    .trim_start_matches("private ")
                    .trim_start_matches("protected ")
                    .trim_start_matches("readonly ")
                    .trim();
                if next.len() == without_modifiers.len() {
                    break;
                }
                without_modifiers = next;
            }

            let is_variadic = without_modifiers.starts_with("...");
            let without_rest = without_modifiers.trim_start_matches("...").trim();

            let (left_of_colon, type_and_default) = match Self::split_first_top_level(without_rest, b':') {
                Some((l, r)) => (l.trim(), Some(r.trim())),
                None => (without_rest, None),
            };

            let name_part = left_of_colon.split('=').next().unwrap_or("").trim();
            let is_optional = name_part.ends_with('?') || Self::split_first_top_level(without_rest, b'=').is_some();
            let param_name = name_part.trim_end_matches('?').trim().to_string();

            let (type_annotation, default_raw) = if let Some(td) = type_and_default {
                match Self::split_first_top_level(td, b'=') {
                    Some((t, d)) => (t.trim().to_string(), Some(d.trim())),
                    None => (td.trim().to_string(), None),
                }
            } else {
                let d = Self::split_first_top_level(without_rest, b'=').map(|(_, d)| d.trim());
                ("any".to_string(), d)
            };

            let default_val = if let Some(raw) = default_raw {
                if let Ok(n) = raw.parse::<i64>() {
                    Some(serde_json::json!(n))
                } else if let Ok(n) = raw.parse::<f64>() {
                    Some(serde_json::json!(n))
                } else if raw == "true" {
                    Some(serde_json::json!(true))
                } else if raw == "false" {
                    Some(serde_json::json!(false))
                } else if raw == "null" {
                    Some(serde_json::Value::Null)
                } else if raw == "[]" {
                    Some(serde_json::json!([]))
                } else if raw == "{}" {
                    Some(serde_json::json!({}))
                } else if (raw.starts_with('"') && raw.ends_with('"')) || (raw.starts_with('\'') && raw.ends_with('\'')) {
                    Some(serde_json::json!(&raw[1..raw.len() - 1]))
                } else {
                    None
                }
            } else {
                None
            };

            let mut constraints = Vec::new();
            if is_variadic {
                constraints.push("variadic".to_string());
            }
            if type_annotation == "number" {
                constraints.push("finite".to_string());
            } else if type_annotation == "string" && !is_optional {
                constraints.push("non-empty".to_string());
            }
            if let Some(cb_ret) = Self::extract_cb_return_from_type(&type_annotation) {
                constraints.push(format!("cb_return:{}", cb_ret));
            }

            parameters.push(ParameterDefinition {
                name: param_name,
                param_type: type_annotation,
                constraints,
                default_value: default_val,
            });
        }
        parameters
    }

    fn harvest_ts_regex_consts(source: &str) -> BTreeMap<String, (String, String)> {
        let mut map = BTreeMap::new();
        let rx_re = Regex::new(
            r#"(?m)^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z0-9_]+)\s*=\s*(?:/([^/\n\\]+(?:\\.[^/\n\\]*)*)/[gimsuy]*|(?:new\s+)?RegExp\(\s*['"`]([^'"`\n]+)['"`]\s*\))"#
        ).unwrap();
        for cap in rx_re.captures_iter(source) {
            let name = cap[1].to_string();
            let raw_pat = cap.get(2).or_else(|| cap.get(3)).map(|m| m.as_str()).unwrap_or("");
            // Skip template string interpolations `${...}` unless simple
            let cleaned_pat = if raw_pat.contains("${") {
                let re_interp = Regex::new(r"\$\{[^}]+\}").unwrap();
                re_interp.replace_all(raw_pat, "").to_string()
            } else {
                raw_pat.to_string()
            };
            if let Some(sample) = autotest_core::sample_from_regex(&cleaned_pat) {
                map.insert(name, (format!("/{}/", cleaned_pat), sample));
            }
        }
        map
    }

    #[allow(dead_code)]
    fn extract_branch_constraints(body: &str, params: &mut [ParameterDefinition]) {
        Self::extract_branch_constraints_with_regex(body, params, &BTreeMap::new());
    }

    fn extract_branch_constraints_with_regex(
        body: &str,
        params: &mut [ParameterDefinition],
        regex_consts: &BTreeMap<String, (String, String)>,
    ) {
        let builtin_props = [
            "length", "map", "filter", "forEach", "push", "pop", "slice", "splice",
            "reduce", "find", "some", "every", "includes", "indexOf", "lastIndexOf",
            "join", "concat", "flatMap", "toString", "valueOf", "hasOwnProperty",
            "constructor", "trim", "startsWith", "endsWith", "replace", "split",
            "toLowerCase", "toUpperCase", "charCodeAt", "charAt", "codePointAt",
            "substring", "substr", "repeat", "match", "search", "padStart", "padEnd",
            "at", "exec", "test", "call", "apply", "bind",
            "get", "set", "has", "delete", "keys", "values", "entries", "size",
        ];

        for param in params.iter_mut() {
            if param.name.is_empty() || param.name.contains(' ') {
                continue;
            }
            let escaped = regex::escape(&param.name);
            let mut added = 0usize;

            // Loop iteration tagging
            if let Ok(loop_re) = Regex::new(&format!(
                r"for\s*\([^)]*\bof\s+{}\b|\b{}\.(?:forEach|map|filter|reduce)\s*\(|<\s*{}\.length\b",
                escaped, escaped, escaped
            )) {
                if loop_re.is_match(body) && !param.constraints.contains(&"loop_iter".to_string()) {
                    param.constraints.push("loop_iter".to_string());
                }
            }

            // Generalized numeric comparison extraction: `param < N`, `param >= N`, etc.
            let pt_l = param.param_type.to_lowercase();
            if pt_l.contains("number") || pt_l == "any" || pt_l == "unknown" {
                if let Ok(num_re) = Regex::new(&format!(
                    r"\b{}\b\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+(?:\.\d+)?)",
                    escaped
                )) {
                    let mut cmp_count = 0usize;
                    for n_cap in num_re.captures_iter(body).take(4) {
                        let norm_op = match &n_cap[1] {
                            "===" => "==",
                            "!==" => "!=",
                            o => o,
                        };
                        let cmp_c = format!("cmp:{}:{}", norm_op, &n_cap[2]);
                        if !param.constraints.contains(&cmp_c) && cmp_count < 4 {
                            param.constraints.push(cmp_c);
                            cmp_count += 1;
                        }
                        let bn = format!("branch_num:{}", &n_cap[2]);
                        if !param.constraints.contains(&bn) {
                            param.constraints.push(bn);
                        }
                    }
                }
            }

            // 1. Generalized string/array exact-length comparison: `param.length === N` / `param.length !== N`
            if let Ok(len_re) = Regex::new(&format!(r"\b{}\.length\s*(===|!==|==|!=)\s*(\d+)", escaped)) {
                for l_cap in len_re.captures_iter(body) {
                    if let Ok(target_len) = l_cap[2].parse::<usize>() {
                        if target_len > 0 && target_len <= 1024 {
                            let c = format!("length == {}", target_len);
                            if !param.constraints.contains(&c) {
                                param.constraints.push(c);
                            }
                        }
                    }
                }
            }

            // 2. Regex constant & inline literal matching: `rx.exec(param)`, `rx.test(param)`, `param.match(rx)`
            let mut rx_count = 0usize;
            if let Ok(rx_call_re) = Regex::new(&format!(
                r"\b([A-Za-z0-9_]+)\.(?:exec|test)\s*\(\s*{}\b|\b{}\.match\s*\(\s*([A-Za-z0-9_]+)\s*\)",
                escaped, escaped
            )) {
                for r_cap in rx_call_re.captures_iter(body) {
                    if let Some(rx_name) = r_cap.get(1).or_else(|| r_cap.get(2)) {
                        if let Some((raw_pat, sample)) = regex_consts.get(rx_name.as_str()) {
                            let v = format!("valid:{}", sample);
                            let eq = format!("eq:{}", sample);
                            let rx = format!("regex:{}", raw_pat);
                            if !param.constraints.contains(&v) {
                                param.constraints.push(v);
                            }
                            if !param.constraints.contains(&eq) {
                                param.constraints.push(eq);
                                added += 1;
                            }
                            if rx_count < 2 && !param.constraints.contains(&rx) {
                                param.constraints.push(rx);
                                rx_count += 1;
                            }
                        }
                    }
                }
            }
            if let Ok(rx_lit_re) = Regex::new(&format!(
                r"/([^/\n\\]+(?:\\.[^/\n\\]*)*)/[gimsuy]*\.(?:exec|test)\s*\(\s*{}\b|\b{}\.match\s*\(\s*/([^/\n\\]+(?:\\.[^/\n\\]*)*)/",
                escaped, escaped
            )) {
                for r_cap in rx_lit_re.captures_iter(body) {
                    if let Some(pat) = r_cap.get(1).or_else(|| r_cap.get(2)) {
                        if let Some(sample) = autotest_core::sample_from_regex(pat.as_str()) {
                            let v = format!("valid:{}", sample);
                            let eq = format!("eq:{}", sample);
                            let rx = format!("regex:/{}/", pat.as_str());
                            if !param.constraints.contains(&v) {
                                param.constraints.push(v);
                            }
                            if !param.constraints.contains(&eq) {
                                param.constraints.push(eq);
                                added += 1;
                            }
                            if rx_count < 2 && !param.constraints.contains(&rx) {
                                param.constraints.push(rx);
                                rx_count += 1;
                            }
                        }
                    }
                }
            }
            // Parser table helpers like `parse(param, [isoYmdRegex, ...])`
            if !regex_consts.is_empty() && body.contains(&format!("parse({},", param.name)) {
                for (rx_name, (raw_pat, sample)) in regex_consts {
                    if body.contains(rx_name) || added == 0 {
                        let v = format!("valid:{}", sample);
                        let eq = format!("eq:{}", sample);
                        let rx = format!("regex:{}", raw_pat);
                        if !param.constraints.contains(&v) {
                            param.constraints.push(v);
                        }
                        if !param.constraints.contains(&eq) {
                            param.constraints.push(eq);
                            added += 1;
                        }
                        if rx_count < 2 && !param.constraints.contains(&rx) {
                            param.constraints.push(rx);
                            rx_count += 1;
                        }
                        if added >= 2 {
                            break;
                        }
                    }
                }
            }

            // 3. Static lookup-table key accesses: `TABLE[param]`, `TABLE.get(param)`, `param in TABLE`
            if let Ok(tbl_re) = Regex::new(&format!(
                r"\b([A-Za-z_][A-Za-z0-9_]*)\[\s*{}\s*\]|\b([A-Za-z_][A-Za-z0-9_]*)\.(?:get|has)\s*\(\s*{}\s*\)|\b{}\s+in\s+([A-Za-z_][A-Za-z0-9_]*)\b",
                escaped, escaped, escaped
            )) {
                for t_cap in tbl_re.captures_iter(body) {
                    if let Some(t_name) = t_cap.get(1).or_else(|| t_cap.get(2)).or_else(|| t_cap.get(3)) {
                        let tn = t_name.as_str();
                        if !matches!(tn, "this" | "Object" | "Array" | "Reflect" | "Math" | "JSON") {
                            let c = format!("lookup_key:{}", tn);
                            if !param.constraints.contains(&c) {
                                param.constraints.push(c);
                            }
                        }
                    }
                }
            }

            // 4. Inter-procedural call forwarding: `callee(..., param, ...)`
            if let Ok(call_re) = Regex::new(r"(?:this\.|[A-Za-z0-9_]+\.)?([A-Za-z_][A-Za-z0-9_]*)\s*\(([^()]{1,240})\)") {
                for c_cap in call_re.captures_iter(body) {
                    let callee = &c_cap[1];
                    if matches!(
                        callee,
                        "if" | "while" | "for" | "switch" | "catch" | "return" | "typeof" | "Array" | "Object" | "String" | "Number" | "Boolean" | "isNaN" | "parseInt" | "parseFloat"
                    ) {
                        continue;
                    }
                    let args_slice = &c_cap[2];
                    for (arg_idx, raw_arg) in Self::split_top_level_commas(args_slice).iter().enumerate() {
                        if raw_arg.trim() == param.name {
                            let fwd = format!("forward:{}:{}", callee, arg_idx);
                            if !param.constraints.contains(&fwd) {
                                param.constraints.push(fwd);
                            }
                        }
                    }
                }
            }

            // Match `param === 'lit'` or `param == "lit"` or `param !== 'lit'` (skip `typeof param === '...'`)
            if let Ok(eq_re) = Regex::new(&format!(r"\b{}\s*[!=]==?\s*['\x22]([A-Za-z0-9_./:-]{{1,32}})['\x22]", escaped)) {
                for cap in eq_re.captures_iter(body) {
                    let match_start = cap.get(0).unwrap().start();
                    let prefix = body[..match_start].trim_end();
                    if prefix.ends_with("typeof") {
                        continue;
                    }
                    let c = format!("eq:{}", &cap[1]);
                    if !param.constraints.contains(&c) {
                        param.constraints.push(c);
                        added += 1;
                        if added >= 8 {
                            break;
                        }
                    }
                }
            }

            // Match `switch (param)` case string literals
            if added < 8 && body.contains(&format!("switch ({})", param.name)) {
                if let Ok(case_re) = Regex::new(r"case\s+['\x22]([A-Za-z0-9_./:-]{1,32})['\x22]\s*:") {
                    for cap in case_re.captures_iter(body) {
                        let c = format!("eq:{}", &cap[1]);
                        if !param.constraints.contains(&c) {
                            param.constraints.push(c);
                            added += 1;
                            if added >= 8 {
                                break;
                            }
                        }
                    }
                }
            }

            // Match negative number branch `param < 0` or `param <= 0`
            if (body.contains(&format!("{} < 0", param.name)) || body.contains(&format!("{} <= 0", param.name)))
                && !param.constraints.iter().any(|c| c == "branch_num:-1")
            {
                param.constraints.push("branch_num:-1".to_string());
            }

            // Extract object property accesses for non-primitive params
            let pt_lower = param.param_type.to_lowercase();
            if !["string", "number", "boolean"].contains(&pt_lower.as_str()) {
                if let Ok(prop_re) = Regex::new(&format!(r"\b{}\??\.([A-Za-z_][A-Za-z0-9_]*)", escaped)) {
                    let mut prop_count = 0usize;
                    for cap in prop_re.captures_iter(body) {
                        let m = cap.get(0).unwrap();
                        let rest = body[m.end()..].trim_start();
                        if rest.starts_with('(') {
                            continue;
                        }
                        let field = &cap[1];
                        if builtin_props.contains(&field) {
                            continue;
                        }
                        let c = format!("prop:{}", field);
                        if !param.constraints.contains(&c) {
                            param.constraints.push(c);
                            prop_count += 1;
                            if prop_count >= 8 {
                                break;
                            }
                        }
                    }
                }
                if let Ok(bool_re) = Regex::new(&format!(r"\b{}\??\.([A-Za-z_][A-Za-z0-9_]*)\s*===\s*(true|false)", escaped)) {
                    for cap in bool_re.captures_iter(body) {
                        let c = format!("prop_bool:{}:{}", &cap[1], &cap[2]);
                        if !param.constraints.contains(&c) {
                            param.constraints.push(c);
                        }
                    }
                }
                if let Ok(arr_re) = Regex::new(&format!(r"Array\.isArray\(\s*{}\??\.([A-Za-z_][A-Za-z0-9_]*)\s*\)", escaped)) {
                    for cap in arr_re.captures_iter(body) {
                        let c = format!("prop_arr:{}", &cap[1]);
                        if !param.constraints.contains(&c) {
                            param.constraints.push(c);
                        }
                    }
                }
                // Truthy/falsy property checks (`if (param?.field)`, `if (!param?.field)`, `param?.field ?`, `param && param.field`)
                if let Ok(truth_re) = Regex::new(&format!(
                    r"(?:if\s*\(\s*(!\s*)?{}\??\.([A-Za-z_][A-Za-z0-9_]*)\s*(?:\)|&&|\|\|)|\b{}\??\.([A-Za-z_][A-Za-z0-9_]*)\s*\?)",
                    escaped, escaped
                )) {
                    let mut pb_count = param.constraints.iter().filter(|c| c.starts_with("prop_bool:")).count();
                    for cap in truth_re.captures_iter(body) {
                        if pb_count >= 6 {
                            break;
                        }
                        let (neg, field) = if let Some(f) = cap.get(2) {
                            (cap.get(1).is_some(), f.as_str())
                        } else if let Some(f) = cap.get(3) {
                            (false, f.as_str())
                        } else {
                            continue;
                        };
                        if builtin_props.contains(&field) {
                            continue;
                        }
                        let c = format!("prop_bool:{}:{}", field, if neg { "false" } else { "true" });
                        if !param.constraints.contains(&c) {
                            param.constraints.push(c);
                            pb_count += 1;
                        }
                    }
                }
                // Nullish / fallback property reads (`param?.field ??`, `param.field ??`, `param.field ||`)
                if let Ok(nullish_re) = Regex::new(&format!(
                    r"\b{}\??\.([A-Za-z_][A-Za-z0-9_]*)\s*(?:\?\?|\|\|)",
                    escaped
                )) {
                    let mut pn_count = 0usize;
                    for cap in nullish_re.captures_iter(body) {
                        if pn_count >= 6 {
                            break;
                        }
                        let field = &cap[1];
                        if builtin_props.contains(&field) {
                            continue;
                        }
                        let c = format!("prop_nullish:{}", field);
                        if !param.constraints.contains(&c) {
                            param.constraints.push(c);
                            pn_count += 1;
                        }
                    }
                }
            }

            // Runtime type guards (`typeof param ===/!== '...'`, `Array.isArray(param)`, `param instanceof Class`)
            if let Ok(typeof_re) = Regex::new(&format!(
                r#"typeof\s+{}\s*[!=]==?\s*['\x22](function|array|string|number|boolean|object)['\x22]"#,
                escaped
            )) {
                for cap in typeof_re.captures_iter(body) {
                    let c = format!("type_guard:{}", &cap[1]);
                    if !param.constraints.contains(&c) {
                        param.constraints.push(c);
                    }
                }
            }
            if let Ok(is_arr_re) = Regex::new(&format!(r"\bArray\.isArray\s*\(\s*{}\s*\)", escaped)) {
                if is_arr_re.is_match(body) && !param.constraints.contains(&"type_guard:array".to_string()) {
                    param.constraints.push("type_guard:array".to_string());
                }
            }
            if let Ok(inst_re) = Regex::new(&format!(r"\b{}\s+instanceof\s+([A-Za-z_][A-Za-z0-9_]*)\b", escaped)) {
                for cap in inst_re.captures_iter(body) {
                    let c = format!("instanceof:{}", &cap[1]);
                    if !param.constraints.contains(&c) {
                        param.constraints.push(c);
                    }
                }
            }

            // NaN check (`isNaN(param)` / `Number.isNaN(param)` / `isNaN(param ?? ...)`)
            if let Ok(nan_re) = Regex::new(&format!(r"\b(?:Number\.)?isNaN\s*\(\s*{}(?:\s*\?\?[^)]+)?\s*\)", escaped)) {
                if nan_re.is_match(body) && !param.constraints.contains(&"check_nan".to_string()) {
                    param.constraints.push("check_nan".to_string());
                }
            }

            // Nullable / falsy guard (`param == null`, `param === undefined`, `param ??`, `if (!param)`)
            if let Ok(null_re) = Regex::new(&format!(
                r"(?:\b{}\s*(?:[!=]==?\s*(?:null|undefined)\b|\?\?)|!\s*{}\b)",
                escaped, escaped
            )) {
                if null_re.is_match(body) && !param.constraints.contains(&"nullable_guard".to_string()) {
                    param.constraints.push("nullable_guard".to_string());
                }
            }

            // Stage 5: Callback invocation return type inference from body usage
            let is_callable_candidate = pt_lower == "any"
                || pt_lower == "unknown"
                || pt_lower == "function"
                || param.param_type.contains("=>")
                || pt_lower.contains("callback")
                || pt_lower.contains("callable")
                || pt_lower.contains("predicate")
                || pt_lower.contains("handler");
            if is_callable_candidate && !param.constraints.iter().any(|c| c.starts_with("cb_return:")) {
                if let Some(inferred) = Self::infer_cb_return_from_body(body, &escaped) {
                    param.constraints.push(format!("cb_return:{}", inferred));
                }
            }

            // Stage 6: Delimiter/affix structural string samples
            if pt_lower.contains("string") || pt_lower == "any" || pt_lower == "unknown" {
                for sample in Self::extract_struct_samples(body, &escaped) {
                    let c = format!("struct_sample:{}", sample);
                    if !param.constraints.contains(&c) {
                        param.constraints.push(c);
                    }
                }
            }
        }
    }

    fn extract_metadata_keys(body: &str) -> Vec<String> {
        let mut keys = Vec::new();
        let reflect_re = Regex::new(
            r"(?:Reflect\.get(?:Own)?Metadata|reflector\.get(?:All(?:AndMerge|AndOverride)?)?)\s*(?:<[^>]+>)?\s*\(\s*([^,)\s]+)"
        ).unwrap();
        for cap in reflect_re.captures_iter(body) {
            let key = cap[1].trim().to_string();
            if !key.is_empty() && !keys.contains(&key) {
                keys.push(key);
                if keys.len() >= 8 {
                    break;
                }
            }
        }
        keys
    }

    fn detect_side_effects(body: &str) -> Vec<DetectedSideEffect> {
        let mut effects = Vec::new();

        // 1. Unmockable process.exit / process.abort
        if body.contains("process.exit") || body.contains("process.abort") {
            effects.push(DetectedSideEffect {
                effect_type: "unmockable_side_effect".to_string(),
                target: "process.exit".to_string(),
                mockable: false,
            });
        }

        // 2. Unmockable eval() / new Function()
        if body.contains("eval(") || body.contains("new Function(") {
            effects.push(DetectedSideEffect {
                effect_type: "unmockable_side_effect".to_string(),
                target: "eval".to_string(),
                mockable: false,
            });
        }

        // 3. Raw filesystem I/O
        if body.contains("fs.writeFileSync") || body.contains("fs.unlinkSync") || body.contains("fs.rmSync") {
            effects.push(DetectedSideEffect {
                effect_type: "unmockable_side_effect".to_string(),
                target: "fs.sync".to_string(),
                mockable: false,
            });
        }

        // 3b. Raw network / socket server binding
        if body.contains("new Server(")
            || body.contains(".listen(")
            || body.contains("createIOServer(")
            || body.contains("server.close(")
            || body.contains("http.createServer(")
            || body.contains("https.createServer(")
            || body.contains("net.createServer(")
        {
            effects.push(DetectedSideEffect {
                effect_type: "unmockable_side_effect".to_string(),
                target: "net.listen".to_string(),
                mockable: false,
            });
        }

        // 3c. Non-deterministic RNG / UUID vs clock_read / HTTP calls
        if body.contains("Math.random(")
            || body.contains("getRandomValues(")
            || body.contains("randomFillSync(")
            || body.contains("randomBytes(")
            || body.contains("randomUUID(")
            || body.contains("randomStringGenerator(")
            || body.contains("createContextId(")
            || body.contains("ContextIdFactory.create(")
            || body.contains("ContextIdFactory.getByRequest(")
            || body.contains("fillRandom(")
            || body.contains("getRandom(")
            || body.contains("uuid(")
        {
            effects.push(DetectedSideEffect {
                effect_type: "rng".to_string(),
                target: "random".to_string(),
                mockable: true,
            });
        }
        if body.contains("Date.now(")
            || body.contains("new Date(")
            || body.contains("toLocaleString(")
        {
            effects.push(DetectedSideEffect {
                effect_type: "clock_read".to_string(),
                target: "clock.now".to_string(),
                mockable: true,
            });
        }
        if body.contains("fetch(") {
            effects.push(DetectedSideEffect {
                effect_type: "http_call".to_string(),
                target: "fetch".to_string(),
                mockable: true,
            });
        }
        let fs_lit_re = Regex::new(
            r#"(?:fs\.readFileSync|readFileSync|fs\.promises\.readFile|fs\.readFile|fs\.existsSync)\s*\(\s*['"]([^'"]+)['"]"#
        ).unwrap();
        if let Some(cap) = fs_lit_re.captures(body) {
            effects.push(DetectedSideEffect {
                effect_type: "fs_read".to_string(),
                target: format!("fs.read:{}", &cap[1]),
                mockable: true,
            });
        } else if body.contains("fs.readFileSync(")
            || body.contains("readFileSync(")
            || body.contains("fs.promises.readFile(")
            || body.contains("fs.readFile(")
            || body.contains("fs.existsSync(")
        {
            effects.push(DetectedSideEffect {
                effect_type: "fs_read".to_string(),
                target: "fs.read".to_string(),
                mockable: true,
            });
        }

        // 4. Mockable service calls
        if body.contains("this.") {
            let re = Regex::new(r"this\.(\w+)\.([a-zA-Z0-9_]+)\(").unwrap();
            for cap in re.captures_iter(body) {
                effects.push(DetectedSideEffect {
                    effect_type: "service_call".to_string(),
                    target: format!("{}.{}", &cap[1], &cap[2]),
                    mockable: true,
                });
            }
        }

        effects
    }

    fn detect_throws(body: &str) -> Vec<String> {
        let mut throws = Vec::new();
        let throw_re = Regex::new(r"throw\s+new\s+(\w+)\s*\(").unwrap();
        for cap in throw_re.captures_iter(body) {
            let err = cap[1].to_string();
            if !throws.contains(&err) {
                throws.push(err);
            }
        }
        let reject_re = Regex::new(r"Promise\.reject\s*\(\s*new\s+(\w+)\s*\(").unwrap();
        for cap in reject_re.captures_iter(body) {
            let err = cap[1].to_string();
            if !throws.contains(&err) {
                throws.push(err);
            }
        }
        throws
    }

    /// 1-based line number of byte offset `off` in `source`.
    fn line_at(source: &str, off: usize) -> usize {
        let off = off.min(source.len());
        source.as_bytes()[..off].iter().filter(|&&b| b == b'\n').count() + 1
    }

    /// Detects `process.env.X`, `process.env['X']`, and `env('X')` at module top-level (depth 0)
    /// and inside `fn_body`, along with literal equality branches (e.g. `=== "true"`).
    fn extract_ts_env_vars(module_clean: &str, fn_body: &str) -> Vec<String> {
        let mut envs = Vec::new();
        let push_u = |v: &mut Vec<String>, s: String| {
            if !s.is_empty() && !v.contains(&s) {
                v.push(s);
            }
        };
        let env_re = Regex::new(
            r#"(?:\bprocess\.env\.([A-Za-z_][A-Za-z0-9_]*)\b|\bprocess\.env\[\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\]|(?:^|[^.\w])env\(\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\))"#
        ).unwrap();
        let cmp_re = Regex::new(
            r#"(?:\bprocess\.env\.([A-Za-z_][A-Za-z0-9_]*)\b|\bprocess\.env\[\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\]|(?:^|[^.\w])env\(\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\))(?:\s*\?\.(?:toLowerCase|toUpperCase|trim)\(\))?\s*(?:===?|!==?)\s*['"]([^'"\n]{1,64})['"]"#
        ).unwrap();
        let local_bind_re = Regex::new(
            r#"\b(?:const|let|var)\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*[^\n;]*(?:\bprocess\.env\.([A-Za-z_][A-Za-z0-9_]*)|\bprocess\.env\[\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\]|(?:^|[^.\w])env\(\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\))([^\n;]*)"#
        ).unwrap();

        let mut scan = |src: &str, top_level_only: bool| {
            for cap in env_re.captures_iter(src) {
                let m = cap.get(0).unwrap();
                if top_level_only && Self::brace_depth_at(src, m.start()) != 0 {
                    continue;
                }
                let k = cap.get(1).or_else(|| cap.get(2)).or_else(|| cap.get(3)).map(|x| x.as_str()).unwrap_or("");
                push_u(&mut envs, k.to_string());
            }
            for cap in cmp_re.captures_iter(src) {
                let m = cap.get(0).unwrap();
                if top_level_only && Self::brace_depth_at(src, m.start()) != 0 {
                    continue;
                }
                let k = cap.get(1).or_else(|| cap.get(2)).or_else(|| cap.get(3)).map(|x| x.as_str()).unwrap_or("");
                push_u(&mut envs, format!("{}={}", k, &cap[4]));
            }
            for cap in local_bind_re.captures_iter(src) {
                let m = cap.get(0).unwrap();
                if top_level_only && Self::brace_depth_at(src, m.start()) != 0 {
                    continue;
                }
                let k = cap.get(2).or_else(|| cap.get(3)).or_else(|| cap.get(4)).map(|x| x.as_str()).unwrap_or("");
                let tail = &cap[5];
                if let Ok(t_cmp) = Regex::new(r#"===?\s*['"]([^'"\n]{1,64})['"]"#) {
                    if let Some(tc) = t_cmp.captures(tail) {
                        push_u(&mut envs, format!("{}={}", k, &tc[1]));
                    }
                }
                let local = &cap[1];
                if let Ok(local_cmp) = Regex::new(&format!(r#"\b{}\s*(?:===?|!==?)\s*['"]([^'"\n]{{1,64}})['"]"#, regex::escape(local))) {
                    for lc in local_cmp.captures_iter(fn_body) {
                        push_u(&mut envs, format!("{}={}", k, &lc[1]));
                    }
                }
            }
        };

        scan(module_clean, true);
        if !fn_body.is_empty() {
            scan(fn_body, false);
        }
        envs
    }

    /// Returns true if top-level statements reference foreign-runtime globals (`Deno` or `Bun`)
    /// outside `typeof Deno` / `typeof Bun` guards, making Node import fail at module load.
    fn has_top_level_non_node_global(clean_source: &str) -> bool {
        let re = Regex::new(
            r"(?m)^\s*(?:(?:const|let|var)\s+[^=\n]+=\s*(?:Deno|Bun)\b|(?:Deno|Bun)\.[A-Za-z_])"
        )
        .unwrap();
        for m in re.find_iter(clean_source) {
            if Self::brace_depth_at(clean_source, m.start()) == 0 {
                let line_end = clean_source[m.start()..]
                    .find('\n')
                    .map(|off| m.start() + off)
                    .unwrap_or(clean_source.len());
                let line = &clean_source[m.start()..line_end];
                if !line.contains("typeof Deno") && !line.contains("typeof Bun") {
                    return true;
                }
            }
        }
        false
    }

    fn brace_depth_at(source: &str, byte_offset: usize) -> usize {
        let mut depth = 0usize;
        let mut in_single = false;
        let mut in_double = false;
        let mut in_backtick = false;
        let mut prev_backslash = false;

        for (i, c) in source.char_indices() {
            if i >= byte_offset {
                break;
            }
            if prev_backslash {
                prev_backslash = false;
                continue;
            }
            if (in_single || in_double || in_backtick) && c == '\\' {
                prev_backslash = true;
                continue;
            }
            if !in_double && !in_backtick && c == '\'' {
                in_single = !in_single;
            } else if !in_single && !in_backtick && c == '"' {
                in_double = !in_double;
            } else if !in_single && !in_double && c == '`' {
                in_backtick = !in_backtick;
            } else if !in_single && !in_double && !in_backtick {
                if c == '{' {
                    depth += 1;
                } else if c == '}' {
                    depth = depth.saturating_sub(1);
                }
            }
        }
        depth
    }

    fn extract_balanced_parens(source: &str) -> Option<String> {
        let mut depth = 0usize;
        let mut started = false;
        let mut start_idx = 0;

        for (i, c) in source.char_indices() {
            if c == '(' {
                if !started {
                    started = true;
                    start_idx = i;
                }
                depth += 1;
            } else if c == ')' && started {
                depth -= 1;
                if depth == 0 {
                    return Some(source[start_idx + 1..i].to_string());
                }
            }
        }
        None
    }

    /// Given `source` and the byte offset of the opening `(` of a function/method parameter list,
    /// returns `(raw_params_inside_parens, optional_return_type, body_open_brace_offset)`.
    /// Returns `None` for TypeScript overload declarations that end with `;` instead of a `{ ... }` body.
    fn extract_signature_from_paren(
        source: &str,
        open_paren_offset: usize,
    ) -> Option<(String, Option<String>, usize)> {
        let params_str = Self::extract_balanced_parens(&source[open_paren_offset..])?;
        let after_close = open_paren_offset + params_str.len() + 2;
        if after_close > source.len() {
            return None;
        }
        let rest = &source[after_close..];
        let bytes = rest.as_bytes();
        let mut depth_brace = 0usize;
        let mut depth_paren = 0usize;
        let mut depth_angle = 0usize;
        let mut depth_bracket = 0usize;
        let mut last_non_ws = b')';
        let mut i = 0usize;

        while i < bytes.len() {
            let b = bytes[i];
            if depth_brace == 0 && depth_paren == 0 && depth_angle == 0 && depth_bracket == 0 {
                if b == b';' {
                    return None;
                }
                if b == b'{' {
                    // If preceded by `:`, `|`, `&`, or `=`, this `{` starts an inline object type in the return type
                    if matches!(last_non_ws, b':' | b'|' | b'&' | b'=') {
                        depth_brace += 1;
                        last_non_ws = b;
                        i += 1;
                        continue;
                    }
                    let raw_ret = rest[..i].trim();
                    let ret_type = raw_ret
                        .strip_prefix(':')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    return Some((params_str, ret_type, after_close + i));
                }
            }
            match b {
                b'{' => depth_brace += 1,
                b'}' => depth_brace = depth_brace.saturating_sub(1),
                b'(' => depth_paren += 1,
                b')' => depth_paren = depth_paren.saturating_sub(1),
                b'[' => depth_bracket += 1,
                b']' => depth_bracket = depth_bracket.saturating_sub(1),
                b'<' => depth_angle += 1,
                b'>' => {
                    if i == 0 || bytes[i - 1] != b'=' {
                        depth_angle = depth_angle.saturating_sub(1);
                    }
                }
                _ => {}
            }
            if !b.is_ascii_whitespace() {
                last_non_ws = b;
            }
            i += 1;
        }
        None
    }

    fn extract_braced_block(source: &str) -> Option<String> {
        let mut depth = 0;
        let mut started = false;
        let mut start_idx = 0;

        for (i, c) in source.char_indices() {
            if c == '{' {
                if !started {
                    started = true;
                    start_idx = i;
                }
                depth += 1;
            } else if c == '}' && started {
                depth -= 1;
                if depth == 0 {
                    return Some(source[start_idx + 1..i].to_string());
                }
            }
        }
        None
    }

    fn collect_jsdoc_param_types_by_line(source: &str) -> BTreeMap<usize, BTreeMap<String, String>> {
        let mut map = BTreeMap::new();
        let doc_re = Regex::new(r"(?s)/\*\*(.*?)\*/").unwrap();
        let param_re = Regex::new(r"@param\s+\{([^}]+)\}\s+(\[?\s*(?:\.\.\.)?[A-Za-z_$][A-Za-z0-9_$]*[^\s\]]*\]?)").unwrap();
        for cap in doc_re.captures_iter(source) {
            let body = &cap[1];
            let end_line = Self::line_at(source, cap.get(0).unwrap().end());
            let mut pmap = BTreeMap::new();
            for pcap in param_re.captures_iter(body) {
                let raw_ty = pcap[1].trim();
                let mut raw_name = pcap[2].trim();
                raw_name = raw_name.trim_start_matches('[').trim_end_matches(']').trim();
                if let Some((lhs, _)) = raw_name.split_once('=') {
                    raw_name = lhs.trim();
                }
                raw_name = raw_name.trim_start_matches("...");
                if let Some((base, _)) = raw_name.split_once('.') {
                    if !base.is_empty() {
                        pmap.entry(base.to_string()).or_insert_with(|| "object".to_string());
                    }
                    continue;
                }
                let mapped = Self::map_jsdoc_type(raw_ty);
                if !raw_name.is_empty() && !mapped.is_empty() {
                    pmap.insert(raw_name.to_string(), mapped);
                }
            }
            if !pmap.is_empty() {
                map.insert(end_line, pmap);
            }
        }
        map
    }

    fn map_jsdoc_type(raw_ty: &str) -> String {
        let mut ty = raw_ty.trim();
        if ty.starts_with('(') && ty.ends_with(')') && ty.len() >= 2 {
            ty = &ty[1..ty.len() - 1];
        }
        ty = ty.trim_start_matches('?').trim_start_matches('!').trim_end_matches('=');
        let mapped_parts: Vec<String> = ty
            .split('|')
            .map(|p| {
                let pt = p.trim().trim_start_matches('?').trim_start_matches('!');
                match pt {
                    "number" | "Number" => "number".to_string(),
                    "string" | "String" => "string".to_string(),
                    "boolean" | "Boolean" => "boolean".to_string(),
                    "Object" | "object" => "object".to_string(),
                    "Function" | "function" => "Function".to_string(),
                    "Array" | "Array.<*>" => "array".to_string(),
                    "*" => "any".to_string(),
                    other if other.starts_with("Array.<") || other.starts_with("Array<") => "array".to_string(),
                    other => other.to_string(),
                }
            })
            .filter(|s| !s.is_empty())
            .collect();
        mapped_parts.join("|")
    }

    fn apply_jsdoc_param_types(
        params: &mut [ParameterDefinition],
        decl_line: usize,
        jsdoc_map: &BTreeMap<usize, BTreeMap<String, String>>,
    ) {
        let Some(pmap) = (0..=4)
            .filter_map(|delta| decl_line.checked_sub(delta).and_then(|l| jsdoc_map.get(&l)))
            .next()
        else {
            return;
        };
        for p in params.iter_mut() {
            if p.param_type != "any" {
                continue;
            }
            let Some(js_ty) = pmap.get(&p.name) else {
                continue;
            };
            if js_ty == "any" {
                continue;
            }
            p.param_type = js_ty.clone();
            if js_ty == "number" && !p.constraints.contains(&"finite".to_string()) {
                p.constraints.push("finite".to_string());
            } else if js_ty == "string"
                && p.default_value.is_none()
                && !p.constraints.contains(&"non-empty".to_string())
            {
                p.constraints.push("non-empty".to_string());
            }
        }
    }

    fn strip_comments(source: &str) -> String {
        let mut result = String::with_capacity(source.len());
        let chars: Vec<char> = source.chars().collect();
        let mut i = 0;
        let n = chars.len();

        let mut in_single_quote = false;
        let mut in_double_quote = false;
        let mut in_backtick = false;

        while i < n {
            let c = chars[i];
            let next = if i + 1 < n { Some(chars[i + 1]) } else { None };

            if !in_single_quote && !in_double_quote && !in_backtick {
                if c == '/' && next == Some('/') {
                    // Line comment: skip until newline
                    i += 2;
                    while i < n && chars[i] != '\n' {
                        i += 1;
                    }
                    continue;
                } else if c == '/' && next == Some('*') {
                    // Block comment: skip until */
                    i += 2;
                    while i + 1 < n && !(chars[i] == '*' && chars[i + 1] == '/') {
                        if chars[i] == '\n' {
                            result.push('\n');
                        }
                        i += 1;
                    }
                    i += 2; // skip * and /
                    continue;
                } else if c == '\'' {
                    in_single_quote = true;
                    result.push(c);
                    i += 1;
                    continue;
                } else if c == '"' {
                    in_double_quote = true;
                    result.push(c);
                    i += 1;
                    continue;
                } else if c == '`' {
                    in_backtick = true;
                    result.push(c);
                    i += 1;
                    continue;
                }
            } else if c == '\\' {
                // Escaped character inside string
                result.push(c);
                if let Some(next_c) = next {
                    result.push(next_c);
                    i += 2;
                    continue;
                }
            } else if in_single_quote && c == '\'' {
                in_single_quote = false;
            } else if in_double_quote && c == '"' {
                in_double_quote = false;
            } else if in_backtick && c == '`' {
                in_backtick = false;
            }

            result.push(c);
            i += 1;
        }

        result
    }

    fn strip_decorators(source: &str) -> String {
        let mut result = String::with_capacity(source.len());
        let chars: Vec<char> = source.chars().collect();
        let n = chars.len();
        let mut i = 0;

        while i < n {
            if chars[i] == '@' && (i == 0 || chars[i - 1].is_whitespace() || chars[i - 1] == '(' || chars[i - 1] == ',') {
                let mut j = i + 1;
                while j < n && (chars[j].is_alphanumeric() || chars[j] == '_' || chars[j] == '$') {
                    j += 1;
                }
                if j > i + 1 {
                    let mut k = j;
                    while k < n && (chars[k] == ' ' || chars[k] == '\t') {
                        k += 1;
                    }
                    if k < n && chars[k] == '(' {
                        let mut depth = 0;
                        while k < n {
                            if chars[k] == '\n' {
                                result.push('\n');
                            }
                            if chars[k] == '(' {
                                depth += 1;
                            } else if chars[k] == ')' {
                                depth -= 1;
                                if depth == 0 {
                                    k += 1;
                                    break;
                                }
                            }
                            k += 1;
                        }
                    }
                    i = k;
                    continue;
                }
            }
            result.push(chars[i]);
            i += 1;
        }

        result
    }

    fn extract_relational_and_compound_ts(body: &str, params: &[ParameterDefinition]) -> Vec<String> {
        let mut out = Vec::new();
        if body.is_empty() || params.is_empty() {
            return out;
        }
        let param_names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();

        // Parameter-to-parameter relational comparisons
        let rel_re = Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*(===|!==|<=|>=|==|!=|<|>)\s*([A-Za-z_][A-Za-z0-9_]*)\b").unwrap();
        for cap in rel_re.captures_iter(body) {
            let lhs = &cap[1];
            let rhs = &cap[3];
            if lhs != rhs && param_names.contains(&lhs) && param_names.contains(&rhs) {
                let op = match &cap[2] {
                    "===" => "==",
                    "!==" => "!=",
                    other => other,
                };
                let c = format!("rel:{}{}{}", lhs, op, rhs);
                if !out.contains(&c) {
                    out.push(c);
                    if out.len() >= 4 {
                        break;
                    }
                }
            }
        }

        // Linear arithmetic comparisons: `a + b > c`, `a + b <= 10`, `2 * a + b > c`
        let arith_re = Regex::new(
            r"\b(?:(\d+)\s*\*\s*)?([A-Za-z_][A-Za-z0-9_]*)\s*([+-])\s*([A-Za-z_][A-Za-z0-9_]*)\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+|[A-Za-z_][A-Za-z0-9_]*)\b"
        ).unwrap();
        for cap in arith_re.captures_iter(body) {
            let p1 = &cap[2];
            let p2 = &cap[4];
            let rhs = &cap[6];
            if !param_names.contains(&p1) || !param_names.contains(&p2) {
                continue;
            }
            if rhs.parse::<i64>().is_err() && !param_names.contains(&rhs) {
                continue;
            }
            let op = match &cap[5] {
                "===" => "==",
                "!==" => "!=",
                other => other,
            };
            let k_prefix = cap.get(1).map(|m| format!("{}*", m.as_str())).unwrap_or_default();
            let c = format!("arith:{}{} {} {} {} {}", k_prefix, p1, &cap[3], p2, op, rhs);
            if !out.contains(&c) {
                out.push(c);
                if out.len() >= 6 {
                    break;
                }
            }
        }

        // Compound `if (...)` conditions (2..=4 clauses, nested parens, mixed `&&` / `||`)
        let if_hdr_re = Regex::new(r"\bif\s*\(").unwrap();
        let pred_re = Regex::new(
            r#"^(!?[A-Za-z_][A-Za-z0-9_]*)(?:\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+(?:\.\d+)?|['"][^'"]+['"]|true|false))?$"#
        ).unwrap();
        let mut compound_count = 0usize;
        for m in if_hdr_re.find_iter(body) {
            if compound_count >= 3 {
                break;
            }
            let open_paren = m.end() - 1;
            let Some(raw_cond) = Self::extract_balanced_parens(&body[open_paren..]) else {
                continue;
            };
            if raw_cond.len() > 300 || (!raw_cond.contains("&&") && !raw_cond.contains("||")) {
                continue;
            }
            if let Some(norm) = Self::normalize_compound_ts(&raw_cond, &param_names, &pred_re) {
                let c = format!("compound:{}", norm);
                if !out.contains(&c) {
                    out.push(c);
                    compound_count += 1;
                }
            }
        }

        out
    }

    fn normalize_compound_ts(cond: &str, param_names: &[&str], pred_re: &Regex) -> Option<String> {
        let mut norm = String::new();
        let mut i = 0usize;
        let bytes = cond.as_bytes();
        let mut clause_count = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            if b.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            if cond[i..].starts_with("&&") {
                norm.push_str("&&");
                i += 2;
                continue;
            }
            if cond[i..].starts_with("||") {
                norm.push_str("||");
                i += 2;
                continue;
            }
            if b == b'(' || b == b')' {
                norm.push(b as char);
                i += 1;
                continue;
            }
            let start = i;
            let mut in_sq = false;
            let mut in_dq = false;
            while i < bytes.len() {
                let c = bytes[i];
                if !in_dq && c == b'\'' {
                    in_sq = !in_sq;
                } else if !in_sq && c == b'"' {
                    in_dq = !in_dq;
                } else if !in_sq && !in_dq && (c == b'(' || c == b')' || cond[i..].starts_with("&&") || cond[i..].starts_with("||")) {
                    break;
                }
                i += 1;
            }
            let raw_atom = cond[start..i].trim();
            if raw_atom.is_empty() {
                return None;
            }
            let p_cap = pred_re.captures(raw_atom)?;
            let ident = p_cap[1].trim_start_matches('!');
            if !param_names.contains(&ident) {
                return None;
            }
            clause_count += 1;
            if clause_count > 4 {
                return None;
            }
            if let (Some(op_m), Some(val_m)) = (p_cap.get(2), p_cap.get(3)) {
                let op = match op_m.as_str() {
                    "===" => "==",
                    "!==" => "!=",
                    o => o,
                };
                norm.push_str(&format!("{} {} {}", ident, op, val_m.as_str()));
            } else {
                norm.push_str(&p_cap[1]);
            }
        }
        if clause_count >= 2 { Some(norm) } else { None }
    }

    fn extract_emitted_events_ts(body: &str) -> Vec<String> {
        let mut events = Vec::new();
        if body.is_empty() {
            return events;
        }
        let emit_re = Regex::new(
            r#"(?:\.(?:emit|dispatch)\s*\(\s*['"]([A-Za-z0-9_.:-]+)['"]|dispatchEvent\s*\(\s*new\s+(?:Custom)?Event\s*\(\s*['"]([A-Za-z0-9_.:-]+)['"])"#
        ).unwrap();
        for cap in emit_re.captures_iter(body) {
            if let Some(ev_m) = cap.get(1).or_else(|| cap.get(2)) {
                let ev = ev_m.as_str().to_string();
                if !events.contains(&ev) {
                    events.push(ev);
                    if events.len() >= 4 {
                        break;
                    }
                }
            }
        }
        events
    }

    fn extract_ts_ctor_prop_constraints(
        body: &str,
        ctor_params: &[ParameterDefinition],
    ) -> BTreeMap<String, Vec<String>> {
        let mut out = BTreeMap::new();
        if body.is_empty() {
            return out;
        }
        for p in ctor_params {
            let escaped = regex::escape(&p.name);
            let mut cs = Vec::new();
            if let Ok(eq_re) = Regex::new(&format!(
                r"this\.{}\s*(?:===?|!==?)\s*['\x22]([A-Za-z0-9_./:-]{{1,32}})['\x22]",
                escaped
            )) {
                for cap in eq_re.captures_iter(body).take(4) {
                    let c = format!("eq:{}", &cap[1]);
                    if !cs.contains(&c) {
                        cs.push(c);
                    }
                }
            }
            if let Ok(num_re) = Regex::new(&format!(
                r"this\.{}\b\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+(?:\.\d+)?)",
                escaped
            )) {
                for cap in num_re.captures_iter(body).take(4) {
                    let op = match &cap[1] {
                        "===" => "==",
                        "!==" => "!=",
                        o => o,
                    };
                    let c = format!("cmp:{}:{}", op, &cap[2]);
                    if !cs.contains(&c) {
                        cs.push(c);
                    }
                    let b = format!("branch_num:{}", &cap[2]);
                    if !cs.contains(&b) {
                        cs.push(b);
                    }
                }
            }
            if !cs.is_empty() {
                out.insert(p.name.clone(), cs);
            }
        }
        out
    }

    fn detect_sequential_mocks_ts(body: &str, effects: &[DetectedSideEffect]) -> Vec<String> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for eff in effects {
            if eff.mockable && (eff.effect_type == "interface_call" || eff.effect_type == "service_call") {
                *counts.entry(eff.target.clone()).or_insert(0) += 1;
            }
        }
        let has_loop = body.contains("for (")
            || body.contains("for(")
            || body.contains("while (")
            || body.contains(".forEach(")
            || body.contains(".map(");
        let mut seq = Vec::new();
        for (target, count) in counts {
            if count >= 2 || has_loop {
                seq.push(target);
                if seq.len() >= 2 {
                    break;
                }
            }
        }
        seq
    }

    fn extract_ts_prop_accesses(
        body: &str,
        ctor_params: &[ParameterDefinition],
    ) -> (Vec<String>, Vec<String>) {
        let mut reads = Vec::new();
        let mut writes = Vec::new();
        if body.is_empty() {
            return (reads, writes);
        }

        let mut excluded: Vec<String> = Vec::new();
        for cp in ctor_params {
            let t = cp.param_type.trim().to_lowercase();
            let is_prim_or_col = t.is_empty()
                || matches!(t.as_str(), "string" | "number" | "boolean" | "any" | "unknown")
                || t.ends_with("[]")
                || t.starts_with("array<")
                || t.starts_with("map<")
                || t.starts_with("set<");
            if !is_prim_or_col {
                excluded.push(cp.name.clone());
            }
        }

        let write_re = Regex::new(
            r"this\.([A-Za-z_][A-Za-z0-9_]*)\s*(?:\[[^\]]*\]\s*)?(?:=[^=>]|\+=|-=|\+\+|--)"
        ).unwrap();
        for cap in write_re.captures_iter(body) {
            let prop = cap[1].to_string();
            if !excluded.contains(&prop) && !writes.contains(&prop) {
                writes.push(prop);
                if writes.len() >= 8 {
                    break;
                }
            }
        }

        let mut_call_re = Regex::new(
            r"this\.([A-Za-z_][A-Za-z0-9_]*)\.(?:push|pop|shift|unshift|splice|set|add|delete|clear)\s*\("
        ).unwrap();
        for cap in mut_call_re.captures_iter(body) {
            let prop = cap[1].to_string();
            if !excluded.contains(&prop) && !writes.contains(&prop) && writes.len() < 8 {
                writes.push(prop);
            }
        }

        let del_re = Regex::new(r"\bdelete\s+this\.([A-Za-z_][A-Za-z0-9_]*)").unwrap();
        for cap in del_re.captures_iter(body) {
            let prop = cap[1].to_string();
            if !excluded.contains(&prop) && !writes.contains(&prop) && writes.len() < 8 {
                writes.push(prop);
            }
        }

        let assign_lhs_re = Regex::new(r"^\s*(?:\[[^\]]*\]\s*)?(?:=[^=>]|\+=|-=|\+\+|--)").unwrap();
        let read_re = Regex::new(r"this\.([A-Za-z_][A-Za-z0-9_]*)").unwrap();
        for cap in read_re.captures_iter(body) {
            let prop = cap[1].to_string();
            if excluded.contains(&prop) {
                continue;
            }
            let rest = &body[cap.get(0).unwrap().end()..];
            if rest.trim_start().starts_with('(') {
                continue;
            }
            if assign_lhs_re.is_match(rest) {
                continue;
            }
            if !reads.contains(&prop) {
                reads.push(prop);
                if reads.len() >= 8 {
                    break;
                }
            }
        }

        (reads, writes)
    }

    fn extract_ts_mock_call_hints(body: &str, ctor_params: &[ParameterDefinition]) -> Vec<MockCallHint> {
        let mut hints = Vec::new();
        if body.is_empty() || ctor_params.is_empty() {
            return hints;
        }
        for cp in ctor_params {
            let pat = format!(r"\bthis\.{}\.([A-Za-z0-9_]+)\s*\(", regex::escape(&cp.name));
            let Ok(re) = Regex::new(&pat) else {
                continue;
            };
            for cap in re.captures_iter(body) {
                let m = cap.get(0).unwrap();
                let dep_method = &cap[1];
                let open_paren = m.end() - 1;
                let Some(args_str) = Self::extract_balanced_parens(&body[open_paren..]) else {
                    continue;
                };
                let after_close = open_paren + args_str.len() + 2;
                let args = Self::split_top_level_commas(&args_str);
                let mut literal_args = Vec::new();
                let mut all_literal = !args.is_empty();
                let mut mutate_arg_index: Option<usize> = None;
                let mut mutate_prop: Option<String> = None;

                for (idx, raw_arg) in args.iter().enumerate() {
                    let a = raw_arg.trim();
                    if (a.starts_with('\'') && a.ends_with('\'') && a.len() >= 2)
                        || (a.starts_with('"') && a.ends_with('"') && a.len() >= 2)
                    {
                        literal_args.push(serde_json::json!(&a[1..a.len() - 1]));
                    } else if let Ok(n) = a.parse::<i64>() {
                        literal_args.push(serde_json::json!(n));
                    } else if a == "true" || a == "false" {
                        literal_args.push(serde_json::json!(a == "true"));
                    } else {
                        all_literal = false;
                        if a.chars().all(|c| c.is_alphanumeric() || c == '_') && !a.is_empty() {
                            let is_local_obj = Regex::new(&format!(
                                r"\b(?:const|let|var)\s+{}\s*(?::[^=]+)?=\s*\{{",
                                regex::escape(a)
                            ))
                            .map(|r| r.is_match(&body[..m.start()]))
                            .unwrap_or(false);
                            if is_local_obj && after_close <= body.len() {
                                if let Ok(prop_re) = Regex::new(&format!(
                                    r"\b{}\.([A-Za-z_][A-Za-z0-9_]*)",
                                    regex::escape(a)
                                )) {
                                    if let Some(p_cap) = prop_re.captures(&body[after_close..]) {
                                        mutate_arg_index = Some(idx);
                                        mutate_prop = Some(p_cap[1].to_string());
                                    }
                                }
                            }
                        }
                    }
                }

                let unconditional = Self::brace_depth_at(body, m.start()) == 0;
                hints.push(MockCallHint {
                    target: format!("{}.{}", cp.name, dep_method),
                    literal_args: if all_literal { literal_args } else { Vec::new() },
                    unconditional,
                    mutate_arg_index,
                    mutate_prop,
                });
                if hints.len() >= 12 {
                    return hints;
                }
            }
        }
        hints
    }

    fn infer_new_return_type(body: &str) -> Option<String> {
        if body.is_empty() {
            return None;
        }
        let re = Regex::new(r"\breturn\s+new\s+([A-Z][A-Za-z0-9_]*)\s*\(").unwrap();
        re.captures(body).map(|cap| cap[1].to_string())
    }

    fn split_top_level_arrow(s: &str) -> Option<(&str, &str)> {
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

    fn extract_cb_return_from_type(param_type: &str) -> Option<String> {
        let (_, raw_ret) = Self::split_top_level_arrow(param_type)?;
        let ret = Self::unwrap_promise_type(raw_ret).trim();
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

    fn infer_cb_return_from_body(body: &str, escaped_param: &str) -> Option<&'static str> {
        if body.is_empty() {
            return None;
        }
        if let Ok(arr_re) = Regex::new(&format!(
            r"for\s*\([^)]*\bof\s+{}\s*\(|\b{}\s*\([^)]*\)\.(?:map|filter|forEach)\s*\(",
            escaped_param, escaped_param
        )) {
            if arr_re.is_match(body) {
                return Some("array");
            }
        }
        if let Ok(str_re) = Regex::new(&format!(
            r"\b{}\s*\([^)]*\)\.(?:length|trim|split|startsWith|endsWith|toLowerCase|toUpperCase)\b",
            escaped_param
        )) {
            if str_re.is_match(body) {
                return Some("string");
            }
        }
        if let Ok(num_re) = Regex::new(&format!(
            r"\b{}\s*\([^)]*\)\s*(?:[+\-*/]|===?\s*-?\d|[<>]=?\s*-?\d)",
            escaped_param
        )) {
            if num_re.is_match(body) {
                return Some("number");
            }
        }
        if let Ok(bool_re) = Regex::new(&format!(
            r"if\s*\(\s*!?\s*\b{}\s*\([^)]*\)\s*(?:\)|&&|\|\|)|\b{}\s*\([^)]*\)\s*\?",
            escaped_param, escaped_param
        )) {
            if bool_re.is_match(body) {
                return Some("boolean");
            }
        }
        None
    }

    fn extract_returned_callable_from_type(return_type: Option<&str>) -> Vec<ParameterDefinition> {
        let Some(rt) = return_type else {
            return Vec::new();
        };
        let Some((lhs, _)) = Self::split_top_level_arrow(rt) else {
            return Vec::new();
        };
        let trimmed = lhs.trim();
        if trimmed.starts_with('(') && trimmed.ends_with(')') {
            if let Some(inner) = Self::extract_balanced_parens(trimmed) {
                if inner.len() + 2 == trimmed.len() {
                    return Self::parse_parameters(&inner);
                }
            }
        }
        Vec::new()
    }

    fn enrich_returned_callable_from_type(
        mut params: Vec<ParameterDefinition>,
        return_type: Option<&str>,
    ) -> Vec<ParameterDefinition> {
        let fallback = Self::extract_returned_callable_from_type(return_type);
        if params.is_empty() {
            return fallback;
        }
        if params.len() == fallback.len() {
            for (p, fb) in params.iter_mut().zip(fallback.iter()) {
                if p.param_type == "any" && fb.param_type != "any" {
                    p.param_type = fb.param_type.clone();
                    if p.param_type == "number" && !p.constraints.contains(&"finite".to_string()) {
                        p.constraints.push("finite".to_string());
                    } else if p.param_type == "string" && !p.constraints.contains(&"non-empty".to_string()) {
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

    fn extract_curried_arrow_body(
        rhs: &str,
        regex_consts: &BTreeMap<String, (String, String)>,
    ) -> Option<(String, Vec<ParameterDefinition>)> {
        let trimmed_async = rhs
            .strip_prefix("async")
            .filter(|s| s.starts_with(char::is_whitespace))
            .map(|s| s.trim_start())
            .unwrap_or(rhs);
        let async_prefix_len = rhs.len() - trimmed_async.len();

        let (inner_raw_params, after_params_offset) = if trimmed_async.starts_with('(') {
            let raw = Self::extract_balanced_parens(trimmed_async)?;
            (raw.clone(), async_prefix_len + raw.len() + 2)
        } else {
            let ident_re = Regex::new(r"^(\w+)").unwrap();
            let cap = ident_re.captures(trimmed_async)?;
            let ident = cap[1].to_string();
            (ident, async_prefix_len + cap.get(0).unwrap().end())
        };

        let arrow_tail_re = Regex::new(r"^\s*(?::\s*[^=>{]+)?\s*=>\s*(\{)?").unwrap();
        let tail_cap = arrow_tail_re.captures(&rhs[after_params_offset..])?;
        let tail_end = after_params_offset + tail_cap.get(0).unwrap().end();
        let has_inner_brace = tail_cap.get(1).is_some();

        let mut inner_params = Self::parse_parameters(&inner_raw_params);
        let (full_outer_body, inner_body) = if has_inner_brace {
            let brace_idx = tail_end - 1;
            let inner = Self::extract_braced_block(&rhs[brace_idx..]).unwrap_or_default();
            let outer_end = (brace_idx + 1 + inner.len() + 1).min(rhs.len());
            (rhs[..outer_end].to_string(), inner)
        } else {
            let inner = rhs[tail_end..].lines().next().unwrap_or("").to_string();
            let outer_end = (tail_end + inner.len()).min(rhs.len());
            (rhs[..outer_end].to_string(), inner)
        };

        Self::extract_branch_constraints_with_regex(&inner_body, &mut inner_params, regex_consts);
        Some((full_outer_body, inner_params))
    }

    fn extract_returned_callable_params(
        body: &str,
        return_type: Option<&str>,
        regex_consts: &BTreeMap<String, (String, String)>,
    ) -> Vec<ParameterDefinition> {
        if !body.is_empty() {
            let ret_head_re = Regex::new(r"\breturn\s+(?:async\s+)?(?:\(|function(?:\s+\w+)?\s*\()").unwrap();
            let arrow_tail_re = Regex::new(r"^\s*(?::\s*[^=>{]+)?\s*=>\s*(\{)?").unwrap();
            let fn_tail_re = Regex::new(r"^\s*(?::\s*[^{]+)?\s*\{").unwrap();

            for m in ret_head_re.find_iter(body) {
                let open_paren = m.end() - 1;
                let Some(raw_params) = Self::extract_balanced_parens(&body[open_paren..]) else {
                    continue;
                };
                let after_close = open_paren + raw_params.len() + 2;
                if after_close > body.len() {
                    continue;
                }
                let matched_text = m.as_str();
                let is_fn_kw = matched_text.contains("function");
                let inner_body = if is_fn_kw {
                    let Some(t_cap) = fn_tail_re.captures(&body[after_close..]) else {
                        continue;
                    };
                    let brace_idx = after_close + t_cap.get(0).unwrap().end() - 1;
                    Self::extract_braced_block(&body[brace_idx..]).unwrap_or_default()
                } else {
                    let Some(t_cap) = arrow_tail_re.captures(&body[after_close..]) else {
                        continue;
                    };
                    let after_arrow = after_close + t_cap.get(0).unwrap().end();
                    if t_cap.get(1).is_some() {
                        Self::extract_braced_block(&body[after_arrow - 1..]).unwrap_or_default()
                    } else {
                        body[after_arrow..].lines().next().unwrap_or("").to_string()
                    }
                };
                let mut inner_params = Self::parse_parameters(&raw_params);
                Self::extract_branch_constraints_with_regex(&inner_body, &mut inner_params, regex_consts);
                return Self::enrich_returned_callable_from_type(inner_params, return_type);
            }
        }
        Self::extract_returned_callable_from_type(return_type)
    }

    fn extract_struct_samples(body: &str, escaped_param: &str) -> Vec<String> {
        if body.is_empty() {
            return Vec::new();
        }
        let unescape_lit = |s: &str| -> String {
            s.replace("\\n", "\n").replace("\\t", "\t").replace("\\r", "\r")
        };

        let mut split_delims: Vec<String> = Vec::new();
        if let Ok(re) = Regex::new(&format!(r#"\b{}\.split\s*\(\s*['"]([^'"]{{1,8}})['"]"#, escaped_param)) {
            for cap in re.captures_iter(body) {
                let tok = unescape_lit(&cap[1]);
                if !split_delims.contains(&tok) {
                    split_delims.push(tok);
                }
            }
        }

        let mut search_tokens: Vec<String> = Vec::new();
        if let Ok(re) = Regex::new(&format!(
            r#"\b{}\.(?:indexOf|lastIndexOf|includes)\s*\(\s*['"]([^'"]{{1,16}})['"]"#,
            escaped_param
        )) {
            for cap in re.captures_iter(body) {
                if cap[1].contains("\\\\") {
                    continue;
                }
                // Skip tokens that merely guard a `throw` (they select the failing path).
                let end = cap.get(0).unwrap().end();
                let mut hi = (end + 160).min(body.len());
                while hi > end && !body.is_char_boundary(hi) {
                    hi -= 1;
                }
                let tail = &body[end..hi];
                let stmt_end = tail.find(';').unwrap_or(tail.len());
                let after_if = tail.find('{').filter(|&b| b < stmt_end + 40).map(|b| &tail[b..]).unwrap_or("");
                let throw_pos = after_if.find("throw ");
                let ret_pos = after_if.find("return ");
                if matches!((throw_pos, ret_pos), (Some(t), Some(r)) if t < r) || (throw_pos.is_some() && ret_pos.is_none()) {
                    continue;
                }
                let tok = unescape_lit(&cap[1]);
                if !search_tokens.contains(&tok) {
                    search_tokens.push(tok);
                }
            }
        }

        let mut prefixes: Vec<String> = Vec::new();
        if let Ok(re) = Regex::new(&format!(
            r#"\b{}\.startsWith\s*\(\s*['"]([^'"]{{1,16}})['"]"#,
            escaped_param
        )) {
            for cap in re.captures_iter(body) {
                let tok = unescape_lit(&cap[1]);
                if !prefixes.contains(&tok) {
                    prefixes.push(tok);
                }
            }
        }

        let mut suffixes: Vec<String> = Vec::new();
        if let Ok(re) = Regex::new(&format!(
            r#"\b{}\.endsWith\s*\(\s*['"]([^'"]{{1,16}})['"]"#,
            escaped_param
        )) {
            for cap in re.captures_iter(body) {
                let tok = unescape_lit(&cap[1]);
                if !suffixes.contains(&tok) {
                    suffixes.push(tok);
                }
            }
        }

        let mut all_delims = split_delims.clone();
        for t in &search_tokens {
            if !all_delims.contains(t) {
                all_delims.push(t.clone());
            }
        }

        if all_delims.is_empty() && prefixes.is_empty() && suffixes.is_empty() {
            return Vec::new();
        }

        let prefix = prefixes.first().map(|s| s.as_str()).unwrap_or("");
        let suffix = suffixes.first().map(|s| s.as_str()).unwrap_or("");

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

        let s2_opt = if prefixes.len() >= 2 {
            Some(format!("{}{}{}", prefixes[1], core1, suffix))
        } else if suffixes.len() >= 2 {
            Some(format!("{}{}{}", prefix, core1, suffixes[1]))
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ts_arrow_fields_generic_arrows_export_alias_and_line_ranges() {
        let src = "/* c\n c */\nexport class Hono {\n  fire = (): void => {\n    go()\n  }\n  run(a: string): string {\n    if (a.includes('\\\\')) { throw new Error('x') }\n    return a\n  }\n}\nexport const compose = <E extends Env = Env>(\n  mw: Array<(c: E) => void>,\n): ((c: E) => Promise<void>) => {\n  return async (c) => {}\n}\nexport { Hono as HonoBase }\n";
        let (classes, _i, functions) = TsPrecheckExtractor::parse_typescript(src).unwrap();
        let c = &classes[0];
        assert_eq!(c.class_name, "HonoBase");
        assert!(c.is_exported);
        let fire = c.methods.iter().find(|m| m.name == "fire").expect("fire");
        assert_eq!(fire.line_range, Some([4, 6]));
        let run = c.methods.iter().find(|m| m.name == "run").expect("run");
        assert_eq!(run.line_range, Some([7, 10]));
        assert!(!run.parameters[0].constraints.iter().any(|x| x.contains("\\\\")), "{:?}", run.parameters[0].constraints);
        let compose = functions.iter().find(|f| f.name == "compose").expect("compose");
        assert!(compose.is_exported);
        assert_eq!(compose.line_range.unwrap()[0], 12);
    }

    #[test]
    fn test_ts_typed_exported_arrow_functions() {
        let src = r#"
export const rssRequestHandler: any = async (request: IRequest, moduleOpts: RssFeedModuleOptions) => {
  return request.url;
};
export const rssFeedPluginBnn: FastifyPluginCallback<RssFeedModuleOptions> = async (
  fastify,
  _opts,
  done,
) => {
  done();
};
export const typedFn: (a: string) => number = (x) => {
  return x.length;
};
"#;
        let (_c, _i, functions) = TsPrecheckExtractor::parse_typescript(src).unwrap();
        for expected in ["rssRequestHandler", "rssFeedPluginBnn", "typedFn"] {
            let f = functions.iter().find(|f| f.name == expected).expect(expected);
            assert!(f.is_exported, "{}", expected);
        }
        assert_eq!(
            functions.iter().find(|f| f.name == "rssRequestHandler").unwrap().parameters.len(),
            2
        );
    }

    #[test]
    fn test_ts_extracts_required_env_vars_top_level_and_branches() {
        let src = r#"
import { env } from "inaf:env";
const APP_REVIEW_ENABLED = env("INAF_PAYWALL_APP_REVIEW_ENABLED")?.toLowerCase() === "true";
export function check(x: string): boolean {
  if (!APP_REVIEW_ENABLED) return false;
  return process.env.NODE_ENV === "production" || process.env["MODE"] === "strict";
}
"#;
        let doc = TsPrecheckExtractor::extract_source("lambdas/check.ts", src).unwrap();
        let t = &doc.targets[0];
        assert!(t.required_env_vars.contains(&"INAF_PAYWALL_APP_REVIEW_ENABLED".to_string()), "{:?}", t.required_env_vars);
        assert!(t.required_env_vars.contains(&"INAF_PAYWALL_APP_REVIEW_ENABLED=true".to_string()), "{:?}", t.required_env_vars);
        assert!(t.required_env_vars.contains(&"MODE=strict".to_string()), "{:?}", t.required_env_vars);
    }

    #[test]
    fn test_ts_top_level_non_node_global_side_effect() {
        let deno_top = "const { open } = Deno;\nexport const serveStatic = <E extends Env = Env>(o: E) => { return o; };\n";
        let doc_top = TsPrecheckExtractor::extract_source("src/adapter/deno/serve-static.ts", deno_top).unwrap();
        assert!(doc_top.targets[0]
            .detected_side_effects
            .iter()
            .any(|e| !e.mockable && e.target == "runtime.non_node_global"));

        let deno_fn = "export const upgrade = () => {\n  return Deno.upgradeWebSocket();\n};\n";
        let doc_fn = TsPrecheckExtractor::extract_source("src/adapter/deno/ws.ts", deno_fn).unwrap();
        assert!(!doc_fn.targets[0]
            .detected_side_effects
            .iter()
            .any(|e| e.target == "runtime.non_node_global"));
    }

    #[test]
    fn test_ts_class_extraction_with_parameter_properties() {
        let code = r#"
            export class OrderService {
                #privateKey: string;
                public status: string;

                constructor(
                    public readonly paymentGateway: IPaymentGateway,
                    private maxRetries: number,
                    public currency: string = "EUR"
                ) {
                    this.#privateKey = "secret";
                    this.status = "INIT";
                }

                public static create(gateway: IPaymentGateway): OrderService {
                    return new OrderService(gateway, 3, "EUR");
                }

                public async processOrder(orderId: string, amount: number): Promise<boolean> {
                    if (amount <= 0) {
                        throw new InvalidAmountError("Amount must be positive");
                    }
                    const res = await this.paymentGateway.charge(orderId, amount);
                    return res.success;
                }

                private internalHelper(): void {}
            }
        "#;

        let doc = TsPrecheckExtractor::extract_source("src/order.ts", code).unwrap();
        assert_eq!(doc.targets.len(), 2);

        let process_target = doc.targets.iter().find(|t| t.id == "OrderService.processOrder").unwrap();
        assert_eq!(process_target.kind, TargetKind::Method);
        assert_eq!(process_target.signature.parameters.len(), 2);

        // Constructor args check
        let ctor = &process_target.signature.constructor_args;
        assert_eq!(ctor.len(), 3);
        assert_eq!(ctor[0].name, "paymentGateway");
        assert_eq!(ctor[0].param_type, "IPaymentGateway");

        // Dependency detected
        assert!(doc.source.dependencies.contains_key("IPaymentGateway"));
    }

    #[test]
    fn test_unmockable_side_effect_detection() {
        let code = r#"
            export class FatalWorker {
                public run(action: string): void {
                    if (action === "die") {
                        process.exit(1);
                    }
                    eval("console.log('danger')");
                }
            }
        "#;

        let doc = TsPrecheckExtractor::extract_source("src/fatal.ts", code).unwrap();
        let target = &doc.targets[0];
        let unmockable = target.detected_side_effects.iter().filter(|e| !e.mockable).count();
        assert_eq!(unmockable, 2); // process.exit + eval
    }

    #[test]
    fn test_deterministic_hashes() {
        let code1 = "export class A { public run(): void {} }";
        let code2 = "export class A { public run(): void { const x = 1; } }";

        let (impl1, contract1) = TsPrecheckExtractor::compute_hashes(
            code1,
            &[TsClassMetadata {
                class_name: "A".to_string(),
                is_exported: true,
                is_abstract: false,
                implements: vec![],
                private_constructor: false,
                constructor_params: vec![],
                static_factories: vec![],
                public_properties: vec![],
                private_properties: vec![],
                methods: vec![TsMethodMetadata {
                    name: "run".to_string(),
                    is_static: false,
                    is_public: true,
                    is_async: false,
                    parameters: vec![],
                    return_type: Some("void".to_string()),
                    returned_callable_params: vec![],
                    detected_side_effects: vec![],
                    metadata_keys: vec![],
                    throws: vec![],
                    relational_constraints: vec![],
                    sequential_mock_targets: vec![],
                    has_catch_block: false,
                    emitted_events: vec![],
                    ctor_constraints: BTreeMap::new(),
                    reads_props: vec![],
                    writes_props: vec![],
                    mock_call_hints: vec![],
                    line_range: None,
                    required_env_vars: vec![],
                }],
                requires_fallback: false,
            }],
            &[],
            &[],
        );

        let (impl2, contract2) = TsPrecheckExtractor::compute_hashes(
            code2,
            &[TsClassMetadata {
                class_name: "A".to_string(),
                is_exported: true,
                is_abstract: false,
                implements: vec![],
                private_constructor: false,
                constructor_params: vec![],
                static_factories: vec![],
                public_properties: vec![],
                private_properties: vec![],
                methods: vec![TsMethodMetadata {
                    name: "run".to_string(),
                    is_static: false,
                    is_public: true,
                    is_async: false,
                    parameters: vec![],
                    return_type: Some("void".to_string()),
                    returned_callable_params: vec![],
                    detected_side_effects: vec![],
                    metadata_keys: vec![],
                    throws: vec![],
                    relational_constraints: vec![],
                    sequential_mock_targets: vec![],
                    has_catch_block: false,
                    emitted_events: vec![],
                    ctor_constraints: BTreeMap::new(),
                    reads_props: vec![],
                    writes_props: vec![],
                    mock_call_hints: vec![],
                    line_range: None,
                    required_env_vars: vec![],
                }],
                requires_fallback: false,
            }],
            &[],
            &[],
        );

        // Implementation hashes must differ because method body changed
        assert_ne!(impl1, impl2);
        // Public contract hashes must be identical because public interface didn't change
        assert_eq!(contract1, contract2);
    }

    #[test]
    fn test_standalone_functions_extraction() {
        let code = r#"
            export let nanoid = (size: number = 21): string => {
                return "123456789012345678901";
            };

            export function customAlphabet(alphabet: string, defaultSize: number = 21): (size?: number) => string {
                return (size = defaultSize) => alphabet.slice(0, size);
            }
        "#;

        let doc = TsPrecheckExtractor::extract_source("nanoid.ts", code).unwrap();
        assert_eq!(doc.targets.len(), 2);

        let nanoid_target = doc.targets.iter().find(|t| t.id == "nanoid").unwrap();
        assert_eq!(nanoid_target.kind, TargetKind::Function);
        assert_eq!(nanoid_target.signature.parameters.len(), 1);
        assert_eq!(nanoid_target.signature.parameters[0].name, "size");

        let custom_target = doc.targets.iter().find(|t| t.id == "customAlphabet").unwrap();
        assert_eq!(custom_target.kind, TargetKind::Function);
        assert_eq!(custom_target.signature.parameters.len(), 2);
    }

    #[test]
    fn test_nestjs_decorators_and_params() {
        let code = r#"
            @Injectable()
            export class CatsController {
                constructor(
                    @Inject('CAT_SERVICE') private readonly catService: CatService
                ) {}

                @Get(':id')
                public findOne(@Param('id') id: string): Cat {
                    return this.catService.findOne(id);
                }
            }
        "#;

        let doc = TsPrecheckExtractor::extract_source("src/cats.controller.ts", code).unwrap();
        assert_eq!(doc.targets.len(), 1);

        let target = &doc.targets[0];
        assert_eq!(target.id, "CatsController.findOne");
        // Constructor param should be cleaned of @Inject
        assert_eq!(target.signature.constructor_args.len(), 1);
        assert_eq!(target.signature.constructor_args[0].name, "catService");
        assert_eq!(target.signature.constructor_args[0].param_type, "CatService");

        // Method param should be cleaned of @Param
        assert_eq!(target.signature.parameters.len(), 1);
        assert_eq!(target.signature.parameters[0].name, "id");
        assert_eq!(target.signature.parameters[0].param_type, "string");
    }

    #[test]
    fn test_strip_comments_preserves_urls() {
        let code = r#"
            // Leading comment
            export class ApiClient {
                public readonly url: string = "https://api.example.com/v1"; // trailing comment
                /* block comment */
                public getEndpoint(): string {
                    return 'http://localhost:8080//test';
                }
            }
        "#;
        let stripped = TsPrecheckExtractor::strip_comments(code);
        assert!(stripped.contains("https://api.example.com/v1"));
        assert!(stripped.contains("http://localhost:8080//test"));
        assert!(!stripped.contains("Leading comment"));
        assert!(!stripped.contains("trailing comment"));
        assert!(!stripped.contains("block comment"));
    }

    #[test]
    fn test_generic_params_metadata_keys_and_prop_constraints() {
        let code = r#"
            export class RouteExplorer {
                constructor(private readonly map: Map<string, InstanceWrapper>) {}

                public explore(metadata: RoutePathMetadata, target: Type<any>): string[] {
                    const path = Reflect.getMetadata(PATH_METADATA, target);
                    if (metadata.versioningOptions?.type === 0 && Array.isArray(metadata.modulePath)) {
                        return [metadata.ctrlPath, path];
                    }
                    return [];
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/explorer.ts", code).unwrap();
        let t = &doc.targets[0];
        assert_eq!(t.signature.constructor_args.len(), 1);
        assert_eq!(t.signature.constructor_args[0].param_type, "Map<string, InstanceWrapper>");
        assert!(t.metadata_keys.contains(&"PATH_METADATA".to_string()));
        let meta_param = &t.signature.parameters[0];
        assert!(meta_param.constraints.contains(&"prop:ctrlPath".to_string()));
        assert!(meta_param.constraints.contains(&"prop_arr:modulePath".to_string()));
    }

    #[test]
    fn test_ts_overloads_and_inline_object_param_types() {
        let code = r#"
            export function partial<T extends object>(schema: T): T;
            export function partial<T extends object, M extends { [K in keyof T]?: true }>(schema: T, mask: M): T;
            export function partial(schema: any, mask?: any) {
                return schema;
            }

            export function useContainer(iocContainer: { get(someClass: any): any }, options?: UseContainerOptions): void {
                return;
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/overloads.ts", code).unwrap();
        assert_eq!(doc.targets.len(), 2);
        let partial_targets: Vec<_> = doc.targets.iter().filter(|t| t.id == "partial").collect();
        assert_eq!(partial_targets.len(), 1);
        assert_eq!(partial_targets[0].signature.parameters.len(), 2);

        let uc = doc.targets.iter().find(|t| t.id == "useContainer").unwrap();
        assert_eq!(uc.signature.parameters.len(), 2);
        assert_eq!(uc.signature.parameters[0].name, "iocContainer");
        assert_eq!(uc.signature.parameters[0].param_type, "{ get(someClass: any): any }");
    }

    #[test]
    fn test_ts_static_constraint_mechanisms_length_regex_lookup_and_forwarding() {
        let code = r#"
            const sqlYmdRegex = /(\d{4})-(\d\d)-(\d\d)/;
            const ALGORITHMS = { HS256: "sha256", RS256: "rsa" };

            export function parseSQL(text: string): object {
                if (sqlYmdRegex.exec(text)) {
                    return {};
                }
                return {};
            }

            export function fromSQL(text: string, key: string, alg: string): object {
                if (key.length !== 16) {
                    throw new Error("bad key");
                }
                const found = ALGORITHMS[alg];
                return parseSQL(text);
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/parser.ts", code).unwrap();
        let parse_sql = doc.targets.iter().find(|t| t.id == "parseSQL").unwrap();
        assert!(parse_sql.signature.parameters[0].constraints.contains(&"valid:2024-01-01".to_string()));
        assert!(parse_sql.signature.parameters[0].constraints.contains(&"eq:2024-01-01".to_string()));

        let from_sql = doc.targets.iter().find(|t| t.id == "fromSQL").unwrap();
        assert!(from_sql.signature.parameters[0].constraints.contains(&"forward:parseSQL:0".to_string()));
        assert!(from_sql.signature.parameters[1].constraints.contains(&"length == 16".to_string()));
        assert!(from_sql.signature.parameters[2].constraints.contains(&"lookup_key:ALGORITHMS".to_string()));
    }

    #[test]
    fn test_ts_relational_compound_seams_events_and_sequential_mocks() {
        let code = r#"
            export class Scheduler {
                constructor(private readonly client: HttpClient, private readonly mode: string = 'auto') {}

                public async syncWindow(start: number, end: number, items: string[]): Promise<void> {
                    if (start > 0 && end > 0) {
                        if (start >= end) {
                            throw new Error('invalid range');
                        }
                    }
                    try {
                        for (const item of items) {
                            await this.client.post(item);
                        }
                        const now = Date.now();
                        this.emitter.emit('window.synced', now);
                    } catch (err) {
                        throw err;
                    }
                    if (this.mode === 'strict') {
                        return;
                    }
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/scheduler.ts", code).unwrap();
        let t = &doc.targets[0];
        assert!(t.has_catch_block);
        assert!(t.emitted_events.contains(&"window.synced".to_string()));
        assert!(t.sequential_mock_targets.contains(&"client.post".to_string()));
        assert!(t.relational_constraints.contains(&"rel:start>=end".to_string()));
        assert!(t.relational_constraints.contains(&"compound:start > 0&&end > 0".to_string()));
        assert!(t.signature.parameters[0].constraints.contains(&"cmp:>:0".to_string()));
        assert!(t.signature.parameters[2].constraints.contains(&"loop_iter".to_string()));
        assert!(t.signature.constructor_args[1].constraints.contains(&"eq:strict".to_string()));
        assert!(t.detected_side_effects.iter().any(|e| e.effect_type == "clock_read"));
    }

    #[test]
    fn test_ts_reads_and_writes_props_excludes_deps() {
        let code = r#"
export class Channel {
    private connected = false;
    private queue: string[] = [];
    constructor(private readonly client: TransportClient) {}
    public open(): void {
        this.connected = true;
        this.queue.push("init");
        this.client.connect();
    }
    public send(msg: string): boolean {
        if (!this.connected || this.queue.length === 0) {
            return false;
        }
        return this.client.write(msg);
    }
}
"#;
        let doc = TsPrecheckExtractor::extract_source("src/Channel.ts", code).unwrap();
        let open_t = doc.targets.iter().find(|t| t.id == "Channel.open").unwrap();
        assert!(open_t.writes_props.contains(&"connected".to_string()));
        assert!(open_t.writes_props.contains(&"queue".to_string()));
        assert!(!open_t.writes_props.contains(&"client".to_string()));

        let send_t = doc.targets.iter().find(|t| t.id == "Channel.send").unwrap();
        assert!(send_t.reads_props.contains(&"connected".to_string()));
        assert!(send_t.reads_props.contains(&"queue".to_string()));
        assert!(!send_t.reads_props.contains(&"client".to_string()));
    }

    #[test]
    fn test_ts_nested_compound_arith_fs_read_and_mock_hints() {
        let code = r#"
import * as fs from 'fs';
export class OrderProcessor {
    constructor(private readonly repo: Repo, private readonly logger: Logger) {}

    public handle(a: number, b: number, c: number): boolean {
        if ((a > 0 && b > 0) || c > 10) {
            this.repo.find('A');
            this.repo.find('B');
        }
        if (a + b > c) {
            const raw = fs.readFileSync('config.json', 'utf8');
        }
        const buf: any = {};
        this.repo.fill(buf);
        const ok = buf.loaded;
        this.logger.log('done');
        return Boolean(ok);
    }
}
"#;
        let doc = TsPrecheckExtractor::extract_source("src/order.ts", code).unwrap();
        let t = &doc.targets[0];
        assert!(t.relational_constraints.iter().any(|c| c.starts_with("compound:(a > 0&&b > 0)||c > 10")));
        assert!(t.relational_constraints.iter().any(|c| c.starts_with("arith:") && c.contains("a + b > c")));
        assert!(t.detected_side_effects.iter().any(|e| e.effect_type == "fs_read" && e.target == "fs.read:config.json"));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.find" && h.literal_args == vec![serde_json::json!("A")]));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.find" && h.literal_args == vec![serde_json::json!("B")]));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "logger.log" && h.unconditional));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.fill" && h.mutate_arg_index == Some(0) && h.mutate_prop.as_deref() == Some("loaded")));
    }

    #[test]
    fn test_stage1_constructor_return_inference_and_stage2_abstract_class() {
        let code = r#"
            export abstract class BaseService<T> extends EventBus implements Disposable {
                public abstract execute(id: string): void;
                public buildResult(code: number) {
                    return new ResultBox(code);
                }
            }

            export function createSession(userId: string) {
                if (!userId) {
                    throw new Error("missing");
                }
                return new SessionToken(userId);
            }

            export function explicitRet(): CustomType {
                return new OtherType();
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/base.ts", code).unwrap();
        let build_res = doc.targets.iter().find(|t| t.id == "BaseService.buildResult").unwrap();
        assert!(build_res.signature.is_abstract);
        assert!(build_res.signature.implements.contains(&"EventBus".to_string()));
        assert!(build_res.signature.implements.contains(&"Disposable".to_string()));
        assert_eq!(build_res.signature.return_type.as_deref(), Some("ResultBox"));

        let create_sess = doc.targets.iter().find(|t| t.id == "createSession").unwrap();
        assert!(!create_sess.signature.is_abstract);
        assert_eq!(create_sess.signature.return_type.as_deref(), Some("SessionToken"));

        let explicit = doc.targets.iter().find(|t| t.id == "explicitRet").unwrap();
        assert_eq!(explicit.signature.return_type.as_deref(), Some("CustomType"));
    }

    #[test]
    fn test_stage3b_delete_this_prop_writes() {
        let code = r#"
            export class SessionStore {
                private entries: Record<string, string> = {};
                private activeToken?: string;

                public clear(key: string): void {
                    delete this.entries[key];
                    delete this.activeToken;
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/store.ts", code).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "SessionStore.clear").unwrap();
        assert!(t.writes_props.contains(&"entries".to_string()));
        assert!(t.writes_props.contains(&"activeToken".to_string()));
    }

    #[test]
    fn test_stage4_curried_and_returned_callable_params() {
        let code = r#"
            export const csrf = (opts?: CsrfOptions) => async (c: Context, next: Next) => {
                if (opts?.origin === 'strict') {
                    // checked
                }
                if (c.req.method === 'POST') {
                    return c.text('ok');
                }
                await next();
            };

            export function makeValidator(prefix: string) {
                return async function(payload: Payload, strict: boolean) {
                    if (payload.kind === 'admin' && strict) {
                        return prefix;
                    }
                    return '';
                };
            }

            export function getComparator(): (a: string, b: number) => boolean {
                return externalCompare;
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/middleware.ts", code).unwrap();

        let csrf_t = doc.targets.iter().find(|t| t.id == "csrf").unwrap();
        assert_eq!(csrf_t.signature.parameters[0].name, "opts");
        assert!(csrf_t.signature.parameters[0].constraints.contains(&"prop:origin".to_string()));
        assert_eq!(csrf_t.signature.returned_callable_params.len(), 2);
        assert_eq!(csrf_t.signature.returned_callable_params[0].name, "c");
        assert_eq!(csrf_t.signature.returned_callable_params[0].param_type, "Context");
        assert!(csrf_t.signature.returned_callable_params[0].constraints.contains(&"prop:req".to_string()));
        assert_eq!(csrf_t.signature.returned_callable_params[1].name, "next");
        assert_eq!(csrf_t.signature.returned_callable_params[1].param_type, "Next");

        let val_t = doc.targets.iter().find(|t| t.id == "makeValidator").unwrap();
        assert_eq!(val_t.signature.returned_callable_params.len(), 2);
        assert_eq!(val_t.signature.returned_callable_params[0].name, "payload");
        assert!(val_t.signature.returned_callable_params[0].constraints.contains(&"prop:kind".to_string()));
        assert_eq!(val_t.signature.returned_callable_params[1].param_type, "boolean");

        let cmp_t = doc.targets.iter().find(|t| t.id == "getComparator").unwrap();
        assert_eq!(cmp_t.signature.returned_callable_params.len(), 2);
        assert_eq!(cmp_t.signature.returned_callable_params[0].name, "a");
        assert_eq!(cmp_t.signature.returned_callable_params[0].param_type, "string");
        assert_eq!(cmp_t.signature.returned_callable_params[1].name, "b");
        assert_eq!(cmp_t.signature.returned_callable_params[1].param_type, "number");
    }

    #[test]
    fn test_stage5_cb_return_inference_from_type_and_body() {
        let code = r#"
            export function runTyped(
                pred: (x: string) => boolean,
                loader: (id: number) => Promise<User>,
                noop: (x: string) => Promise<void>,
                opaque: (x: string) => unknown
            ): void {
                if (pred('a')) {
                    loader(1);
                }
                noop('b');
                if (opaque('c').trim().length > 0) {
                    return;
                }
            }

            export function runUntyped(
                check: any,
                fmt: Function,
                calc: unknown,
                gen: any
            ): void {
                if (check(1)) {
                    const s = fmt(2).toUpperCase();
                    const n = calc(3) + 10;
                    for (const item of gen(4)) {
                        console.log(s, n, item);
                    }
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/callbacks.ts", code).unwrap();

        let typed_t = doc.targets.iter().find(|t| t.id == "runTyped").unwrap();
        assert!(typed_t.signature.parameters[0].constraints.contains(&"cb_return:boolean".to_string()));
        assert!(typed_t.signature.parameters[1].constraints.contains(&"cb_return:User".to_string()));
        assert!(!typed_t.signature.parameters[2].constraints.iter().any(|c| c.starts_with("cb_return:")));
        assert!(typed_t.signature.parameters[3].constraints.contains(&"cb_return:string".to_string()));

        let untyped_t = doc.targets.iter().find(|t| t.id == "runUntyped").unwrap();
        assert!(untyped_t.signature.parameters[0].constraints.contains(&"cb_return:boolean".to_string()));
        assert!(untyped_t.signature.parameters[1].constraints.contains(&"cb_return:string".to_string()));
        assert!(untyped_t.signature.parameters[2].constraints.contains(&"cb_return:number".to_string()));
        assert!(untyped_t.signature.parameters[3].constraints.contains(&"cb_return:array".to_string()));
    }

    #[test]
    fn test_stage6_structural_string_samples() {
        let code = r#"
            export function parseCookie(header: string): Record<string, string> {
                const out: Record<string, string> = {};
                if (!header.includes('=')) {
                    return out;
                }
                for (const part of header.split(';')) {
                    const [k, v] = part.split('=');
                    out[k] = v;
                }
                return out;
            }

            export function splitPair(raw: string): string[] {
                return raw.split(':');
            }

            export function parseBracedList(raw: string): string[] {
                if (!raw.startsWith('{') || !raw.endsWith('}')) {
                    return [];
                }
                return raw.split(',');
            }

            export function ignoreCustomMethod(item: any): void {
                item.foo('bar');
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/strings.ts", code).unwrap();

        let cookie_t = doc.targets.iter().find(|t| t.id == "parseCookie").unwrap();
        assert!(cookie_t.signature.parameters[0].constraints.contains(&"struct_sample:a=1;b=2".to_string()));

        let pair_t = doc.targets.iter().find(|t| t.id == "splitPair").unwrap();
        assert!(pair_t.signature.parameters[0].constraints.contains(&"struct_sample:a:b".to_string()));

        let braced_t = doc.targets.iter().find(|t| t.id == "parseBracedList").unwrap();
        assert!(braced_t.signature.parameters[0].constraints.contains(&"struct_sample:{a,b}".to_string()));

        let ignore_t = doc.targets.iter().find(|t| t.id == "ignoreCustomMethod").unwrap();
        assert!(!ignore_t.signature.parameters[0].constraints.iter().any(|c| c.starts_with("struct_sample:") || c == "prop:foo"));
    }

    #[test]
    fn test_branch_coverage_constraints_prop_bool_nullish_guards_and_nan() {
        let code = r#"
            export function processItem(
                val: unknown,
                opts?: { strict?: boolean; label?: string; count?: number },
                threshold?: number,
            ): string {
                if (typeof val === 'function') {
                    return 'fn';
                }
                if (Array.isArray(val) || val instanceof Date) {
                    return 'arr_or_date';
                }
                if (isNaN(threshold ?? 0)) {
                    return 'nan';
                }
                if (!opts) {
                    return 'empty_opts';
                }
                if (opts?.strict) {
                    return opts.label ?? 'default';
                }
                return opts.label || 'fallback';
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/item.ts", code).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "processItem").unwrap();
        let val_cs = &t.signature.parameters[0].constraints;
        assert!(val_cs.contains(&"type_guard:function".to_string()));
        assert!(val_cs.contains(&"type_guard:array".to_string()));
        assert!(val_cs.contains(&"instanceof:Date".to_string()));

        let opts_cs = &t.signature.parameters[1].constraints;
        assert!(opts_cs.contains(&"nullable_guard".to_string()));
        assert!(opts_cs.contains(&"prop_bool:strict:true".to_string()));
        assert!(opts_cs.contains(&"prop_nullish:label".to_string()));

        let thr_cs = &t.signature.parameters[2].constraints;
        assert!(thr_cs.contains(&"check_nan".to_string()));
        assert!(thr_cs.contains(&"nullable_guard".to_string()));
    }

    #[test]
    fn test_jsdoc_param_types_and_typeof_guard_no_eq_leak() {
        let js = r#"
            export class TimeBox {
                /**
                 * Build from epoch millis.
                 * @param {number} milliseconds - epoch ms
                 * @param {Object} options - options bag
                 * @param {string} [options.zone='local'] - nested option property
                 * @param {string} options.weekSettings - nested option property
                 */
                static fromMillis(milliseconds, options = {}) {
                    if (typeof milliseconds !== 'number') {
                        throw new Error('need number');
                    }
                    return new TimeBox(milliseconds, options);
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/datetime.js", js).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "TimeBox.fromMillis").unwrap();
        assert_eq!(t.signature.parameters[0].param_type, "number");
        assert!(t.signature.parameters[0].constraints.contains(&"type_guard:number".to_string()));
        assert!(
            !t.signature.parameters[0].constraints.contains(&"eq:number".to_string()),
            "typeof comparison must not leak eq:number: {:?}",
            t.signature.parameters[0].constraints
        );
        assert_eq!(t.signature.parameters[1].param_type, "object");
    }
}
