use std::collections::{BTreeMap, HashMap};
use regex::Regex;
use sha2::{Digest, Sha256};
use autotest_core::{
    DetectedSideEffect, FactorySignature, MockCallHint, ParameterDefinition, ScenarioDocument,
    SignatureDefinition, SourceMetadata, TargetDefinition, TargetKind,
};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum ExtractorError {
    #[error("Parse error: {0}")]
    ParseError(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct PhpClassMetadata {
    pub namespace: String,
    pub class_name: String,
    pub is_abstract: bool,
    pub implements: Vec<String>,
    pub private_constructor: bool,
    pub constructor_params: Vec<ParameterDefinition>,
    pub static_factories: Vec<FactorySignature>,
    pub public_properties: Vec<String>,
    pub methods: Vec<PhpMethodMetadata>,
    pub requires_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct PhpMethodMetadata {
    pub name: String,
    pub is_static: bool,
    pub is_public: bool,
    pub parameters: Vec<ParameterDefinition>,
    pub return_type: Option<String>,
    pub returned_callable_params: Vec<ParameterDefinition>,
    pub detected_side_effects: Vec<DetectedSideEffect>,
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
    pub required_constants: Vec<String>,
}

pub struct PhpExtractor;

impl PhpExtractor {
    pub fn extract_source(file_path: &str, content: &str) -> Result<ScenarioDocument, ExtractorError> {
        let classes = Self::parse_php(content)?;
        let (impl_hash, _public_contract_hash) = Self::compute_hashes(content, &classes);

        let mut targets = Vec::new();
        let mut dependencies = BTreeMap::new();

        for class in &classes {
            let full_class_name = if class.namespace.is_empty() {
                class.class_name.clone()
            } else {
                format!("{}\\{}", class.namespace, class.class_name)
            };

            for method in &class.methods {
                if !method.is_public {
                    continue;
                }
                if method.name.starts_with("__")
                    && method.name != "__toString"
                    && method.name != "__debugInfo"
                {
                    continue;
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

                let target_id = format!("{}::{}", full_class_name, method.name);
                let target = TargetDefinition {
                    id: target_id,
                    kind: TargetKind::Method,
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
                    metadata_keys: Vec::new(),
                    relational_constraints: method.relational_constraints.clone(),
                    sequential_mock_targets: method.sequential_mock_targets.clone(),
                    has_catch_block: method.has_catch_block,
                    emitted_events: method.emitted_events.clone(),
                    reads_props: method.reads_props.clone(),
                    writes_props: method.writes_props.clone(),
                    mock_call_hints: method.mock_call_hints.clone(),
                    line_range: method.line_range,
                    required_env_vars: method.required_env_vars.clone(),
                    required_constants: method.required_constants.clone(),
                    scenarios: Vec::new(),
                };

                // Track injected dependencies as type contracts
                for dep in &class.constructor_params {
                    if dep.param_type.contains('\\')
                        || dep.param_type.ends_with("Interface")
                        || dep.param_type.ends_with("Repository")
                    {
                        dependencies.insert(dep.param_type.clone(), "contract_sha256:discovered".to_string());
                    }
                }

                targets.push(target);
            }
        }

        let analyzer_name = if classes.iter().any(|c| c.requires_fallback) {
            "mago-analyzer+phpstan-fallback@1.59.0"
        } else {
            "mago-analyzer@1.59.0"
        };

        // Standalone (namespaced) functions
        for (fn_id, method) in Self::parse_php_functions(content) {
            targets.push(TargetDefinition {
                id: fn_id,
                kind: TargetKind::Function,
                signature: SignatureDefinition {
                    constructor_args: Vec::new(),
                    parameters: method.parameters.clone(),
                    return_type: method.return_type.clone(),
                    static_factories: Vec::new(),
                    implements: Vec::new(),
                    private_constructor: false,
                    is_abstract: false,
                    returned_callable_params: method.returned_callable_params.clone(),
                },
                detected_side_effects: method.detected_side_effects.clone(),
                metadata_keys: Vec::new(),
                relational_constraints: method.relational_constraints.clone(),
                sequential_mock_targets: method.sequential_mock_targets.clone(),
                has_catch_block: method.has_catch_block,
                emitted_events: method.emitted_events.clone(),
                reads_props: Vec::new(),
                writes_props: Vec::new(),
                mock_call_hints: method.mock_call_hints.clone(),
                line_range: method.line_range,
                required_env_vars: method.required_env_vars.clone(),
                required_constants: method.required_constants.clone(),
                scenarios: Vec::new(),
            });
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

    fn compute_hashes(content: &str, classes: &[PhpClassMetadata]) -> (String, String) {
        let mut full_hasher = Sha256::new();
        full_hasher.update(content.as_bytes());
        let impl_hash = format!("sha256:{:x}", full_hasher.finalize());

        let mut pub_contract_str = String::new();
        for c in classes {
            pub_contract_str.push_str(&c.namespace);
            pub_contract_str.push(':');
            pub_contract_str.push_str(&c.class_name);
            pub_contract_str.push('{');
            for p in &c.constructor_params {
                pub_contract_str.push_str(&p.name);
                pub_contract_str.push(':');
                pub_contract_str.push_str(&p.param_type);
                pub_contract_str.push(';');
            }
            for m in &c.methods {
                if m.is_public {
                    pub_contract_str.push_str(&m.name);
                    pub_contract_str.push('(');
                    for param in &m.parameters {
                        pub_contract_str.push_str(&param.name);
                        pub_contract_str.push(':');
                        pub_contract_str.push_str(&param.param_type);
                        pub_contract_str.push(',');
                    }
                    pub_contract_str.push(')');
                    if let Some(ref rt) = m.return_type {
                        pub_contract_str.push(':');
                        pub_contract_str.push_str(rt);
                    }
                    pub_contract_str.push(';');
                }
            }
            pub_contract_str.push('}');
        }

        let mut contract_hasher = Sha256::new();
        contract_hasher.update(pub_contract_str.as_bytes());
        let public_contract_hash = format!("contract_sha256:{:x}", contract_hasher.finalize());

        (impl_hash, public_contract_hash)
    }

    fn parse_param_def(
        param_str: &str,
        namespace: &str,
        use_map: &HashMap<String, String>,
    ) -> (String, String, Option<serde_json::Value>, bool) {
        let parts_eq: Vec<&str> = param_str.splitn(2, '=').collect();
        let left = parts_eq[0].trim();
        let default_val = if parts_eq.len() > 1 {
            let raw_val = parts_eq[1].trim();
            if let Ok(num) = raw_val.parse::<i64>() {
                Some(serde_json::json!(num))
            } else if let Ok(num) = raw_val.parse::<f64>() {
                Some(serde_json::json!(num))
            } else if raw_val == "true" {
                Some(serde_json::json!(true))
            } else if raw_val == "false" {
                Some(serde_json::json!(false))
            } else if raw_val == "null" {
                Some(serde_json::Value::Null)
            } else if raw_val == "[]" {
                Some(serde_json::json!([]))
            } else if (raw_val.starts_with('\'') && raw_val.ends_with('\''))
                || (raw_val.starts_with('"') && raw_val.ends_with('"'))
            {
                let unquoted = raw_val.trim_matches('\'').trim_matches('"');
                Some(serde_json::json!(unquoted))
            } else {
                None
            }
        } else {
            None
        };

        let tokens: Vec<&str> = left.split_whitespace().collect();
        let (raw_type, raw_name) = if tokens.len() >= 2 {
            let name_part = tokens.last().unwrap();
            let type_part = tokens[tokens.len() - 2];
            (type_part, *name_part)
        } else if tokens.len() == 1 {
            ("mixed", tokens[0])
        } else {
            ("mixed", "unknown")
        };

        let is_variadic = raw_name.starts_with("...");
        let pname = raw_name
            .trim_start_matches("...")
            .trim_start_matches('&')
            .trim_start_matches('$')
            .to_string();
        let ptype = Self::resolve_php_type(raw_type, namespace, use_map);

        (ptype, pname, default_val, is_variadic)
    }

    fn resolve_php_type(raw: &str, _namespace: &str, use_map: &HashMap<String, String>) -> String {
        let builtins = [
            "string", "int", "float", "bool", "array", "callable", "mixed",
            "iterable", "object", "null", "void", "self", "static", "never", "true", "false",
        ];
        let parts: Vec<String> = raw
            .split('|')
            .map(|part| {
                let p = part.trim();
                let nullable = p.starts_with('?');
                let no_q = p.trim_start_matches('?');
                let is_arr = no_q.ends_with("[]");
                let base = no_q.trim_end_matches("[]").trim_start_matches('\\');
                let resolved_base = if builtins.contains(&base.to_lowercase().as_str()) || base.contains('<') {
                    base.to_string()
                } else if let Some(fqcn) = use_map.get(base) {
                    fqcn.clone()
                } else {
                    base.to_string()
                };
                format!(
                    "{}{}{}",
                    if nullable { "?" } else { "" },
                    resolved_base,
                    if is_arr { "[]" } else { "" }
                )
            })
            .collect();
        parts.join("|")
    }

    fn extract_class_body<'a>(content: &'a str, class_name: &str) -> Option<&'a str> {
        let pattern = format!(r"(?:final\s+|readonly\s+|abstract\s+)*class\s+{}\b[^{{]*\{{", regex::escape(class_name));
        let re = Regex::new(&pattern).ok()?;
        let mat = re.find(content)?;
        let start_brace = mat.end() - 1;
        Self::extract_braced_slice(content, start_brace)
    }

    fn extract_braced_slice<'a>(content: &'a str, start_brace: usize) -> Option<&'a str> {
        let mut depth = 0usize;
        let mut end = start_brace;
        for (idx, b) in content[start_brace..].bytes().enumerate() {
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
                if depth == 0 {
                    end = start_brace + idx;
                    break;
                }
            }
        }

        if depth == 0 && end > start_brace {
            Some(&content[start_brace + 1..end])
        } else {
            None
        }
    }

    fn extract_balanced_parens_slice<'a>(content: &'a str, open_paren: usize) -> Option<(&'a str, usize)> {
        let mut depth = 0usize;
        for (idx, b) in content[open_paren..].bytes().enumerate() {
            if b == b'(' {
                depth += 1;
            } else if b == b')' {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let close_pos = open_paren + idx;
                    return Some((&content[open_paren + 1..close_pos], close_pos + 1));
                }
            }
        }
        None
    }

    fn split_top_level_commas(s: &str) -> Vec<&str> {
        let mut parts = Vec::new();
        let mut depth_paren = 0usize;
        let mut depth_brace = 0usize;
        let mut depth_bracket = 0usize;
        let mut depth_angle = 0usize;
        let mut in_single = false;
        let mut in_double = false;
        let mut prev_bs = false;
        let mut start = 0usize;
        let bytes = s.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if prev_bs {
                prev_bs = false;
                continue;
            }
            if (in_single || in_double) && b == b'\\' {
                prev_bs = true;
                continue;
            }
            if !in_double && b == b'\'' {
                in_single = !in_single;
            } else if !in_single && b == b'"' {
                in_double = !in_double;
            } else if !in_single && !in_double {
                match b {
                    b'(' => depth_paren += 1,
                    b')' => depth_paren = depth_paren.saturating_sub(1),
                    b'{' => depth_brace += 1,
                    b'}' => depth_brace = depth_brace.saturating_sub(1),
                    b'[' => depth_bracket += 1,
                    b']' => depth_bracket = depth_bracket.saturating_sub(1),
                    b'<' => depth_angle += 1,
                    b'>' => depth_angle = depth_angle.saturating_sub(1),
                    b',' if depth_paren == 0 && depth_brace == 0 && depth_bracket == 0 && depth_angle == 0 => {
                        parts.push(&s[start..i]);
                        start = i + 1;
                    }
                    _ => {}
                }
            }
        }
        if start <= s.len() {
            parts.push(&s[start..]);
        }
        parts
    }

    fn harvest_php_regex_consts(content: &str) -> HashMap<String, (String, String)> {
        let mut map = HashMap::new();
        let re = Regex::new(
            r#"(?s)const\s+([A-Z0-9_]+)\s*=\s*(?:'([/#~][^']+)'|"([/#~][^"]+)")\s*;"#
        ).unwrap();
        for cap in re.captures_iter(content) {
            let name = cap[1].to_string();
            let pat = cap.get(2).or_else(|| cap.get(3)).map(|m| m.as_str()).unwrap_or("");
            if let Some(sample) = autotest_core::sample_from_regex(pat) {
                map.insert(name, (pat.to_string(), sample));
            }
        }
        map
    }

    fn extract_preceding_docblock(before: &str) -> Option<&str> {
        let trimmed = before.trim_end();
        if !trimmed.ends_with("*/") {
            return None;
        }
        let start = trimmed.rfind("/**")?;
        Some(&trimmed[start..])
    }

    fn extract_docblock_param_types(
        doc: &str,
        namespace: &str,
        use_map: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let mut map = HashMap::new();
        if let Ok(re) = Regex::new(r"@(?:psalm-)?param\s+([^\s]+)\s+\$([A-Za-z0-9_]+)") {
            for cap in re.captures_iter(doc) {
                let raw_t = cap[1].trim();
                let name = cap[2].to_string();
                let resolved = Self::resolve_php_type(raw_t, namespace, use_map);
                map.insert(name, resolved);
            }
        }
        map
    }

    fn extract_docblock_return_type(
        doc: &str,
        namespace: &str,
        use_map: &HashMap<String, String>,
    ) -> Option<String> {
        let re = Regex::new(r"@(?:psalm-)?return\s+([^\s*]+)").ok()?;
        for cap in re.captures_iter(doc) {
            let raw_t = cap[1].trim();
            if !raw_t.is_empty() && raw_t != "mixed" {
                return Some(Self::resolve_php_type(raw_t, namespace, use_map));
            }
        }
        None
    }

    fn parse_method_params(
        raw_params: &str,
        docblock: Option<&str>,
        namespace: &str,
        use_map: &HashMap<String, String>,
        method_body: &str,
        regex_consts: &HashMap<String, (String, String)>,
        owner_class: &str,
    ) -> Vec<ParameterDefinition> {
        let doc_params = docblock
            .map(|d| Self::extract_docblock_param_types(d, namespace, use_map))
            .unwrap_or_default();

        let mut params = Vec::new();
        for p in Self::split_top_level_commas(raw_params) {
            let p_trim = p.trim();
            if p_trim.is_empty() {
                continue;
            }
            let (mut ptype, pname, pdefault, is_variadic) = Self::parse_param_def(p_trim, namespace, use_map);
            if (ptype == "array" || ptype == "iterable" || ptype == "mixed") && doc_params.contains_key(&pname) {
                let doc_t = &doc_params[&pname];
                if doc_t.contains("[]") || doc_t.contains('<') || doc_t.contains('\\') {
                    ptype = doc_t.clone();
                }
            }

            let mut constraints = Vec::new();
            if is_variadic {
                constraints.push("variadic".to_string());
            }

            let scope = if method_body.is_empty() { "" } else { method_body };
            let escaped = regex::escape(&pname);

            if !scope.is_empty() {
                if let Ok(loop_re) = Regex::new(&format!(
                    r"foreach\s*\(\s*\$(?:this->)?{}\b|count\s*\(\s*\$(?:this->)?{}\s*\)",
                    escaped, escaped
                )) {
                    if loop_re.is_match(scope) && !constraints.contains(&"loop_iter".to_string()) {
                        constraints.push("loop_iter".to_string());
                    }
                }
            }

            if ptype == "float" || ptype == "int" || ptype.contains("int") || ptype.contains("float") {
                constraints.push("finite".to_string());
                if scope.contains(&format!("${} < 0", pname))
                    || scope.contains(&format!("${} <= 0", pname))
                    || scope.contains(&format!("$this->{} < 0", pname))
                    || scope.contains(&format!("$this->{} <= 0", pname))
                {
                    constraints.push(">= 0.0".to_string());
                }
                if !scope.is_empty() {
                    if let Ok(num_re) = Regex::new(&format!(
                        r"\$(?:this->)?{}\b\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+(?:\.\d+)?)",
                        escaped
                    )) {
                        let mut cmp_count = 0usize;
                        for n_cap in num_re.captures_iter(scope).take(4) {
                            let raw_op = &n_cap[1];
                            let norm_op = match raw_op {
                                "===" => "==",
                                "!==" => "!=",
                                other => other,
                            };
                            let cmp_c = format!("cmp:{}:{}", norm_op, &n_cap[2]);
                            if !constraints.contains(&cmp_c) && cmp_count < 4 {
                                constraints.push(cmp_c);
                                cmp_count += 1;
                            }
                            let c = format!("branch_num:{}", &n_cap[2]);
                            if !constraints.contains(&c) {
                                constraints.push(c);
                            }
                        }
                    }
                }
            }

            if ptype.contains("string") || ptype == "mixed" {
                let has_non_empty_guard = scope.contains(&format!("empty(${})", pname))
                    || scope.contains(&format!("${} === ''", pname))
                    || scope.contains(&format!("${} === \"\"", pname))
                    || scope.contains(&format!("'' !== ${}", pname))
                    || scope.contains(&format!("trim(${}) === ''", pname))
                    || scope.contains(&format!("strlen(${}) === 0", pname))
                    || scope.contains(&format!("non-empty-string ${}", pname));
                if has_non_empty_guard {
                    constraints.push("non-empty-string".to_string());
                }

                // 1. Generalized string exact-length comparisons: strlen($param) === N / !== N
                if !scope.is_empty() {
                    if let Ok(len_re) = Regex::new(&format!(
                        r"(?:mb_)?strlen\s*\(\s*\$(?:this->)?{}\s*\)\s*(===|!==|==|!=)\s*(\d+)",
                        escaped
                    )) {
                        for l_cap in len_re.captures_iter(scope) {
                            if let Ok(target_len) = l_cap[2].parse::<usize>() {
                                if target_len > 0 && target_len <= 1024 {
                                    let c = format!("length == {}", target_len);
                                    if !constraints.contains(&c) {
                                        constraints.push(c);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !scope.is_empty() && (ptype.contains("string") || ptype == "mixed") {
                let mut added = 0usize;

                // 2. Regex constant & literal matching: preg_match(self::CONST, $param) or preg_match('/.../', $param)
                let mut rx_count = 0usize;
                if let Ok(pm_const_re) = Regex::new(&format!(
                    r"preg_match(?:_all)?\s*\(\s*(?:self::|static::|[A-Za-z0-9_\\]+::)?([A-Z0-9_]+)\s*,\s*(?:\(string\)\s*)?\$(?:this->)?{}\b",
                    escaped
                )) {
                    for pm_cap in pm_const_re.captures_iter(scope) {
                        if let Some((raw_pat, sample)) = regex_consts.get(&pm_cap[1]) {
                            let v = format!("valid:{}", sample);
                            let eq = format!("eq:{}", sample);
                            let rx = format!("regex:{}", raw_pat);
                            if !constraints.contains(&v) {
                                constraints.push(v);
                            }
                            if !constraints.contains(&eq) {
                                constraints.push(eq);
                                added += 1;
                            }
                            if rx_count < 2 && !constraints.contains(&rx) {
                                constraints.push(rx);
                                rx_count += 1;
                            }
                        }
                    }
                }
                if let Ok(pm_lit_re) = Regex::new(&format!(
                    r#"preg_match(?:_all)?\s*\(\s*['"]([/#~][^'"]+)['"]\s*,\s*(?:\(string\)\s*)?\$(?:this->)?{}\b"#,
                    escaped
                )) {
                    for pm_cap in pm_lit_re.captures_iter(scope) {
                        if let Some(sample) = autotest_core::sample_from_regex(&pm_cap[1]) {
                            let v = format!("valid:{}", sample);
                            let eq = format!("eq:{}", sample);
                            let rx = format!("regex:{}", &pm_cap[1]);
                            if !constraints.contains(&v) {
                                constraints.push(v);
                            }
                            if !constraints.contains(&eq) {
                                constraints.push(eq);
                                added += 1;
                            }
                            if rx_count < 2 && !constraints.contains(&rx) {
                                constraints.push(rx);
                                rx_count += 1;
                            }
                        }
                    }
                }

                // 3. Static lookup-table key accesses: $this->table[$param] or self::$table[$param]
                if let Ok(tbl_re) = Regex::new(&format!(
                    r"(?:\$this->|(?:self|static)::\$?)([A-Za-z0-9_]+)\[\s*\$(?:this->)?{}\s*\]",
                    escaped
                )) {
                    for t_cap in tbl_re.captures_iter(scope) {
                        let c = format!("lookup_key:{}", &t_cap[1]);
                        if !constraints.contains(&c) {
                            constraints.push(c);
                        }
                    }
                }
                if let Ok(ak_re) = Regex::new(&format!(
                    r"array_key_exists\s*\(\s*\$(?:this->)?{}\s*,\s*(?:\$this->|(?:self|static)::\$?)([A-Za-z0-9_]+)\s*\)",
                    escaped
                )) {
                    for t_cap in ak_re.captures_iter(scope) {
                        let c = format!("lookup_key:{}", &t_cap[1]);
                        if !constraints.contains(&c) {
                            constraints.push(c);
                        }
                    }
                }

                // Direct equality checks: $param === 'lit'
                if let Ok(eq_re) = Regex::new(&format!(r"\$(?:this->)?{}\s*[!=]==?\s*['\x22]([A-Za-z0-9_./:-]{{1,32}})['\x22]", escaped)) {
                    for eq_cap in eq_re.captures_iter(scope) {
                        let c = format!("eq:{}", &eq_cap[1]);
                        if !constraints.contains(&c) {
                            constraints.push(c);
                            added += 1;
                            if added >= 12 {
                                break;
                            }
                        }
                    }
                }

                // PHP 8 match ($param) { 'lit1' => ..., 'lit2' => ... }
                if added < 12 {
                    if let Ok(match_re) = Regex::new(&format!(r"match\s*\(\s*\${}\s*\)\s*\{{", escaped)) {
                        if let Some(m_hit) = match_re.find(scope) {
                            if let Some(match_body) = Self::extract_braced_slice(scope, m_hit.end() - 1) {
                                if let Ok(arm_re) = Regex::new(r"['\x22]([A-Za-z0-9_./:-]{1,32})['\x22]\s*=>") {
                                    for arm_cap in arm_re.captures_iter(match_body) {
                                        let c = format!("eq:{}", &arm_cap[1]);
                                        if !constraints.contains(&c) {
                                            constraints.push(c);
                                            added += 1;
                                            if added >= 12 {
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // switch ($param) { case 'lit': ... }
                if added < 12 && scope.contains(&format!("switch (${})", pname)) {
                    if let Ok(case_re) = Regex::new(r"case\s+['\x22]([A-Za-z0-9_./:-]{1,32})['\x22]\s*:") {
                        for case_cap in case_re.captures_iter(scope) {
                            let c = format!("eq:{}", &case_cap[1]);
                            if !constraints.contains(&c) {
                                constraints.push(c);
                                added += 1;
                                if added >= 12 {
                                    break;
                                }
                            }
                        }
                    }
                }

                // Stage 6: Delimiter/affix structural string tokens
                for sample in Self::extract_structural_string_samples(scope, &escaped) {
                    let tag = format!("struct_sample:{}", sample);
                    if !constraints.contains(&tag) {
                        constraints.push(tag);
                    }
                }
            }

            // Stage 5: Typed callback return inference
            if Self::is_callable_like_type(&ptype) || Self::is_mixed_or_any_type(&ptype) {
                if let Some(doc) = docblock {
                    if let Ok(cb_doc_re) = Regex::new(&format!(
                        r"@(?:psalm-|phpstan-)?param\s+(?:[^\s\n]*\|)*\??\(?(?:callable|Closure|\\Closure)\s*\([^)\n]*\)\s*:\s*([^\s|)]+)\)?(?:\|[^\s\n]+)*\s+\${}\b",
                        escaped
                    )) {
                        if let Some(cb_cap) = cb_doc_re.captures(doc) {
                            let resolved_ret = Self::resolve_php_type(cb_cap[1].trim(), namespace, use_map);
                            let tag = format!("cb_return:{}", resolved_ret);
                            if !constraints.contains(&tag) {
                                constraints.push(tag);
                            }
                        }
                    }
                }
                if !scope.is_empty() && !constraints.iter().any(|c| c.starts_with("cb_return:")) {
                    if let Some(inferred) = Self::infer_callback_return_from_body(scope, &escaped) {
                        constraints.push(format!("cb_return:{}", inferred));
                    }
                }
            }

            // 4. Inter-procedural call forwarding: `->callee(..., $param, ...)` / `Cls::callee(..., $param, ...)` / `new self(..., $param, ...)`
            if !scope.is_empty() {
                if let Ok(call_re) = Regex::new(r"(?:([A-Za-z0-9_\\]+)::|(->)|(new\s+))([A-Za-z0-9_]+)\s*\(([^()]{1,240})\)") {
                    for c_cap in call_re.captures_iter(scope) {
                        let static_cls = c_cap.get(1).map(|m| m.as_str());
                        let is_new = c_cap.get(3).is_some();
                        let raw_callee = &c_cap[4];
                        if matches!(
                            raw_callee,
                            "strlen" | "mb_strlen" | "preg_match" | "preg_match_all" | "isset" | "empty" | "trim" | "strtolower" | "strtoupper" | "is_string" | "is_int" | "is_array"
                        ) {
                            continue;
                        }
                        let args_slice = &c_cap[5];
                        for (arg_idx, raw_arg) in Self::split_top_level_commas(args_slice).iter().enumerate() {
                            let cleaned_arg = raw_arg
                                .trim()
                                .trim_start_matches("(string)")
                                .trim_start_matches("(int)")
                                .trim_start_matches("(float)")
                                .trim();
                            if cleaned_arg == format!("${}", pname) || cleaned_arg == format!("$this->{}", pname) {
                                let callee_key = if is_new {
                                    if (raw_callee == "self" || raw_callee == "static") && !owner_class.is_empty() {
                                        format!("{}::__construct", owner_class)
                                    } else {
                                        let short_c = raw_callee.rsplit('\\').next().unwrap_or(raw_callee);
                                        format!("{}::__construct", short_c)
                                    }
                                } else if let Some(cls_q) = static_cls {
                                    if (cls_q == "self" || cls_q == "static" || cls_q == "parent") && !owner_class.is_empty() {
                                        format!("{}::{}", owner_class, raw_callee)
                                    } else {
                                        let short_c = cls_q.rsplit('\\').next().unwrap_or(cls_q);
                                        format!("{}::{}", short_c, raw_callee)
                                    }
                                } else {
                                    raw_callee.to_string()
                                };
                                let fwd = format!("forward:{}:{}", callee_key, arg_idx);
                                if !constraints.contains(&fwd) {
                                    constraints.push(fwd);
                                }
                            }
                        }
                    }
                }
            }

            if !scope.is_empty() && (ptype == "array" || ptype.starts_with("array<") || ptype == "mixed") {
                if let Ok(key_re) = Regex::new(&format!(r"\${}\[['\x22]([A-Za-z0-9_-]{{1,32}})['\x22]\]", escaped)) {
                    let mut prop_count = 0usize;
                    for k_cap in key_re.captures_iter(scope) {
                        let c = format!("prop:{}", &k_cap[1]);
                        if !constraints.contains(&c) {
                            constraints.push(c);
                            prop_count += 1;
                            if prop_count >= 8 {
                                break;
                            }
                        }
                    }
                }
            }

            if !scope.is_empty() {
                if let Ok(tg_re) = Regex::new(&format!(
                    r"\b(is_array|is_string|is_int|is_float|is_bool|is_callable|is_object)\s*\(\s*\${}\s*\)",
                    escaped
                )) {
                    for cap in tg_re.captures_iter(scope) {
                        let kind = &cap[1][3..];
                        let c = format!("type_guard:{}", kind);
                        if !constraints.contains(&c) {
                            constraints.push(c);
                        }
                    }
                }
                if let Ok(inst_re) = Regex::new(&format!(
                    r"\${}\s+instanceof\s+([A-Za-z0-9_\\]+)",
                    escaped
                )) {
                    for cap in inst_re.captures_iter(scope) {
                        let resolved = Self::resolve_php_type(&cap[1], namespace, use_map);
                        let c = format!("instanceof:{}", resolved.trim_start_matches('\\'));
                        if !constraints.contains(&c) {
                            constraints.push(c);
                        }
                    }
                }
                if let Ok(null_re) = Regex::new(&format!(
                    r"(?:\${}\s*(?:[!=]==?\s*null\b|\?\?)|\bnull\s*[!=]==?\s*\${}|\b(?:isset|empty)\s*\(\s*\${}\s*\))",
                    escaped, escaped, escaped
                )) {
                    if null_re.is_match(scope) && !constraints.contains(&"nullable_guard".to_string()) {
                        constraints.push("nullable_guard".to_string());
                    }
                }
            }

            params.push(ParameterDefinition {
                name: pname,
                param_type: ptype,
                constraints,
                default_value: pdefault,
            });
        }
        params
    }

    fn is_callable_like_type(ptype: &str) -> bool {
        ptype.split('|').any(|part| {
            let base = part.trim().trim_start_matches('?').trim_start_matches('\\');
            let lower = base.to_ascii_lowercase();
            lower == "callable"
                || lower == "closure"
                || lower.starts_with("callable(")
                || lower.starts_with("closure(")
        })
    }

    fn is_mixed_or_any_type(ptype: &str) -> bool {
        ptype.split('|').any(|part| {
            let lower = part.trim().trim_start_matches('?').to_ascii_lowercase();
            lower == "mixed" || lower == "any"
        })
    }

    fn infer_callback_return_from_body(scope: &str, escaped_param: &str) -> Option<&'static str> {
        let bool_if = Regex::new(&format!(r"\bif\s*\(\s*!?\s*\${}\s*\(", escaped_param))
            .map(|r| r.is_match(scope))
            .unwrap_or(false);
        let bool_tern = Regex::new(&format!(r"\${}\s*\([^)]*\)\s*\?(?:[^?]|$)", escaped_param))
            .map(|r| r.is_match(scope))
            .unwrap_or(false);
        if bool_if || bool_tern {
            return Some("bool");
        }
        let is_str = Regex::new(&format!(
            r"(?:strlen|mb_strlen|trim|strtolower|strtoupper|explode)\s*\(\s*\${}\s*\(",
            escaped_param
        ))
        .map(|r| r.is_match(scope))
        .unwrap_or(false);
        if is_str {
            return Some("string");
        }
        let is_arr = Regex::new(&format!(
            r"(?:foreach\s*\(\s*|count\s*\(\s*)\${}\s*\(",
            escaped_param
        ))
        .map(|r| r.is_match(scope))
        .unwrap_or(false);
        if is_arr {
            return Some("array");
        }
        None
    }

    /// 1-based line number of byte offset `off` in `content`.
    fn line_at(content: &str, off: usize) -> usize {
        let off = off.min(content.len());
        content.as_bytes()[..off].iter().filter(|&&b| b == b'\n').count() + 1
    }

    /// Byte offset (in `content`) just past the closing brace of `body`, a subslice of `content`.
    fn subslice_end(content: &str, body: &str) -> usize {
        let start = (body.as_ptr() as usize).saturating_sub(content.as_ptr() as usize);
        (start + body.len() + 1).min(content.len())
    }

    /// True when `body` calls standalone `func_name(...)` (not `curl_exec(` or `$pdo->exec(`).
    fn has_standalone_php_call(body: &str, func_name: &str) -> bool {
        let pat = format!("{}(", func_name);
        let bytes = body.as_bytes();
        let mut off = 0usize;
        while let Some(rel) = body[off..].find(&pat) {
            let pos = off + rel;
            let ok = if pos == 0 {
                true
            } else {
                let prev = bytes[pos - 1];
                !prev.is_ascii_alphanumeric() && prev != b'_' && prev != b'>'
            };
            if ok {
                return true;
            }
            off = pos + pat.len();
        }
        false
    }

    fn body_has_clock_read(body: &str) -> bool {
        if body.contains("new \\DateTimeImmutable()")
            || body.contains("new DateTimeImmutable()")
            || body.contains("new \\DateTime()")
            || body.contains("new DateTime()")
            || body.contains("time()")
            || body.contains("microtime(")
            || body.contains("gettimeofday(")
        {
            return true;
        }
        let one_arg_date = Regex::new(
            r#"(?:^|[^A-Za-z0-9_>])(?:date|gmdate)\s*\(\s*(?:'[^']*'|"[^"]*")\s*\)"#,
        )
        .unwrap();
        one_arg_date.is_match(body)
    }

    fn strip_php_comments(src: &str, also_strip_strings: bool) -> String {
        let mut out = String::with_capacity(src.len());
        let b = src.as_bytes();
        let n = b.len();
        let mut i = 0usize;
        while i < n {
            if b[i] == b'/' && i + 1 < n && b[i + 1] == b'/' {
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if b[i] == b'#' {
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if b[i] == b'/' && i + 1 < n && b[i + 1] == b'*' {
                i += 2;
                while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(n);
                out.push(' ');
                continue;
            }
            if b[i] == b'\'' || b[i] == b'"' {
                let q = b[i];
                if !also_strip_strings {
                    out.push(q as char);
                } else {
                    out.push(' ');
                }
                i += 1;
                while i < n {
                    let ch = b[i];
                    if !also_strip_strings {
                        out.push(ch as char);
                    }
                    if ch == b'\\' && i + 1 < n {
                        i += 1;
                        if !also_strip_strings {
                            out.push(b[i] as char);
                        }
                        i += 1;
                        continue;
                    }
                    i += 1;
                    if ch == q {
                        break;
                    }
                }
                continue;
            }
            out.push(b[i] as char);
            i += 1;
        }
        out
    }

    fn is_php_builtin_const(name: &str) -> bool {
        const EXACT: &[&str] = &[
            "TRUE", "FALSE", "NULL", "INF", "NAN", "PHP_EOL", "PHP_VERSION", "PHP_BINARY",
            "PHP_SAPI", "PHP_INT_MAX", "PHP_INT_MIN", "PHP_FLOAT_MAX", "DIRECTORY_SEPARATOR",
            "PATH_SEPARATOR", "LOCK_EX", "FILE_APPEND", "FILE_IGNORE_NEW_LINES",
            "FILE_SKIP_EMPTY_LINES", "GLOB_BRACE", "GLOB_ONLYDIR", "SORT_REGULAR",
            "SORT_NUMERIC", "SORT_STRING", "SORT_ASC", "SORT_DESC", "CASE_LOWER",
            "CASE_UPPER", "ENT_QUOTES", "ENT_HTML5", "ENT_SUBSTITUTE", "DATE_ATOM",
            "DATE_RFC3339", "STR_PAD_LEFT", "STR_PAD_RIGHT", "STR_PAD_BOTH",
            "ARRAY_FILTER_USE_BOTH", "ARRAY_FILTER_USE_KEY", "E_ALL", "E_ERROR",
            "E_WARNING", "E_NOTICE", "M_PI", "M_E", "STDERR", "STDOUT", "STDIN",
            "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS",
            "UTF", "UTF8", "ASCII", "ISO", "SQL", "PDO", "DOM", "XML", "HTML", "JSON", "CSV",
            "HTTP", "HTTPS", "URL", "URI", "UUID", "API", "JWT", "MCP", "RSS", "LLM", "PDF",
        ];
        if EXACT.contains(&name) {
            return true;
        }
        const PREFIXES: &[&str] = &[
            "CURLOPT_", "CURLINFO_", "CURLE_", "CURL_", "PREG_", "PDO_", "MYSQLI_",
            "FILTER_", "PHP_", "MB_", "OPENSSL_", "IMAGETYPE_", "IMG_", "JSON_",
            "STREAM_", "SOCKET_", "LOG_", "LC_", "DNS_", "UPLOAD_ERR_", "HTML_", "LIBXML_",
        ];
        PREFIXES.iter().any(|p| name.starts_with(p))
    }

    fn collect_bare_php_constants(scope: &str, out: &mut Vec<String>) {
        if scope.trim().is_empty() {
            return;
        }
        let bare_re = Regex::new(r"\b([A-Z][A-Z0-9_]{2,64})\b").unwrap();
        let code_only = Self::strip_php_comments(scope, true);
        for m in bare_re.find_iter(&code_only) {
            let name = m.as_str();
            if Self::is_php_builtin_const(name) {
                continue;
            }
            let prefix = &code_only[..m.start()];
            if prefix.ends_with("::") || prefix.ends_with("->") || prefix.ends_with('$') {
                continue;
            }
            let prev_word = prefix.trim_end();
            if prev_word.ends_with("const")
                || prev_word.ends_with("class")
                || prev_word.ends_with("interface")
                || prev_word.ends_with("trait")
                || prev_word.ends_with("enum")
                || prev_word.ends_with("function")
                || prev_word.ends_with("case")
                || prev_word.ends_with("new")
                || prev_word.ends_with("extends")
                || prev_word.ends_with("implements")
            {
                continue;
            }
            let after = code_only[m.end()..].trim_start();
            if after.starts_with("::") {
                continue;
            }
            let s = name.to_string();
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }

    fn extract_php_class_property_constants(class_body: &str) -> Vec<String> {
        let mut consts = Vec::new();
        let prop_re = Regex::new(
            r"(?ms)\b(?:(?:public|protected|private)\b(?:\s+(?:static|readonly)\b)*|(?:(?:static|readonly)\s+)+(?:public|protected|private)\b|\bvar\b)\s*(?:[?A-Za-z0-9_\\|&]+\s+)?\$[A-Za-z_][A-Za-z0-9_]*\s*=([^;]+);"
        ).unwrap();
        for cap in prop_re.captures_iter(class_body) {
            Self::collect_bare_php_constants(&cap[1], &mut consts);
        }
        consts
    }

    fn extract_php_env_and_constants(body: &str, ctor_body: &str) -> (Vec<String>, Vec<String>) {
        let mut envs: Vec<String> = Vec::new();
        let mut consts: Vec<String> = Vec::new();
        let push_u = |v: &mut Vec<String>, s: String| {
            if !s.is_empty() && !v.contains(&s) {
                v.push(s);
            }
        };

        let env_re = Regex::new(
            r#"(?:getenv\s*\(\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\)|\$_ENV\s*\[\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\])"#
        ).unwrap();
        let env_cmp_re = Regex::new(
            r#"(?:getenv\s*\(\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\)|\$_ENV\s*\[\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\])\s*(?:===?|!==?)\s*['"]([^'"\n]{1,64})['"]"#
        ).unwrap();
        let def_re = Regex::new(r#"\bdefined\s*\(\s*['"]([A-Z][A-Z0-9_]{1,64})['"]\s*\)"#).unwrap();
        let cmp_r_re = Regex::new(r#"\b([A-Z][A-Z0-9_]{2,64})\b\s*(?:===?|!==?)\s*['"]([^'"\n]{1,64})['"]"#).unwrap();
        let cmp_l_re = Regex::new(r#"['"]([^'"\n]{1,64})['"]\s*(?:===?|!==?)\s*\b([A-Z][A-Z0-9_]{2,64})\b"#).unwrap();

        for scope in [ctor_body, body] {
            if scope.trim().is_empty() {
                continue;
            }
            let no_comments = Self::strip_php_comments(scope, false);
            for cap in env_re.captures_iter(&no_comments) {
                let k = cap.get(1).or_else(|| cap.get(2)).map(|m| m.as_str()).unwrap_or("");
                push_u(&mut envs, k.to_string());
            }
            for cap in env_cmp_re.captures_iter(&no_comments) {
                let k = cap.get(1).or_else(|| cap.get(2)).map(|m| m.as_str()).unwrap_or("");
                push_u(&mut envs, format!("{}={}", k, &cap[3]));
            }
            for cap in def_re.captures_iter(&no_comments) {
                let name = &cap[1];
                if !Self::is_php_builtin_const(name) {
                    push_u(&mut consts, name.to_string());
                }
            }
            for cap in cmp_r_re.captures_iter(&no_comments) {
                let name = &cap[1];
                if !Self::is_php_builtin_const(name) {
                    push_u(&mut consts, format!("{}={}", name, &cap[2]));
                }
            }
            for cap in cmp_l_re.captures_iter(&no_comments) {
                let name = &cap[2];
                if !Self::is_php_builtin_const(name) {
                    push_u(&mut consts, format!("{}={}", name, &cap[1]));
                }
            }
            Self::collect_bare_php_constants(scope, &mut consts);
        }
        (envs, consts)
    }

    fn extract_structural_string_samples(scope: &str, escaped_param: &str) -> Vec<String> {
        let mut explode_delims: Vec<String> = Vec::new();
        let mut contains_tokens: Vec<String> = Vec::new();
        let mut prefixes: Vec<String> = Vec::new();
        let mut suffixes: Vec<String> = Vec::new();

        let push_unique = |vec: &mut Vec<String>, val: String| {
            if !val.is_empty()
                && !val.contains('\\')
                && !val.chars().any(|c| c.is_control())
                && !vec.contains(&val)
            {
                vec.push(val);
            }
        };

        if let Ok(re) = Regex::new(&format!(
            r#"explode\s*\(\s*(?:'([^']{{1,8}})'|"([^"]{{1,8}})")\s*,\s*\$(?:this->)?{}\b"#,
            escaped_param
        )) {
            for cap in re.captures_iter(scope) {
                if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                    push_unique(&mut explode_delims, m.as_str().to_string());
                }
            }
        }
        if let Ok(re) = Regex::new(&format!(
            r#"(?:str_contains|strpos|stripos|strstr)\s*\(\s*\$(?:this->)?{}\b\s*,\s*(?:'([^']{{1,16}})'|"([^"]{{1,16}})")"#,
            escaped_param
        )) {
            for cap in re.captures_iter(scope) {
                // Skip tokens that merely guard a `throw` (they select the failing path).
                let end = cap.get(0).unwrap().end();
                let mut hi = (end + 160).min(scope.len());
                while hi > end && !scope.is_char_boundary(hi) {
                    hi -= 1;
                }
                let tail = &scope[end..hi];
                let stmt_end = tail.find(';').unwrap_or(tail.len());
                let after_if = tail.find('{').filter(|&b| b < stmt_end + 40).map(|b| &tail[b..]).unwrap_or("");
                let throw_pos = after_if.find("throw ");
                let ret_pos = after_if.find("return ");
                let guards_throw = matches!((throw_pos, ret_pos), (Some(t), Some(r)) if t < r) || (throw_pos.is_some() && ret_pos.is_none());
                if guards_throw {
                    continue;
                }
                if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                    push_unique(&mut contains_tokens, m.as_str().to_string());
                }
            }
        }
        if let Ok(re) = Regex::new(&format!(
            r#"str_starts_with\s*\(\s*\$(?:this->)?{}\b\s*,\s*(?:'([^']{{1,16}})'|"([^"]{{1,16}})")"#,
            escaped_param
        )) {
            for cap in re.captures_iter(scope) {
                if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                    push_unique(&mut prefixes, m.as_str().to_string());
                }
            }
        }
        if let Ok(re) = Regex::new(&format!(
            r#"str_ends_with\s*\(\s*\$(?:this->)?{}\b\s*,\s*(?:'([^']{{1,16}})'|"([^"]{{1,16}})")"#,
            escaped_param
        )) {
            for cap in re.captures_iter(scope) {
                if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                    push_unique(&mut suffixes, m.as_str().to_string());
                }
            }
        }

        if explode_delims.is_empty()
            && contains_tokens.is_empty()
            && prefixes.is_empty()
            && suffixes.is_empty()
        {
            let preg = Regex::new(&format!(
                r"preg_(?:match|match_all|replace|replace_callback|split|grep)\s*\(\s*\$(?:this->)?{}\b",
                escaped_param
            ));
            let lname = escaped_param.to_ascii_lowercase();
            let is_dynamic_preg = (lname.contains("regexp") || matches!(lname.as_str(), "regex" | "pattern"))
                && scope.contains("preg_");
            if is_dynamic_preg || preg.map(|re| re.is_match(scope)).unwrap_or(false) {
                return vec!["/test/".to_string()];
            }
            return Vec::new();
        }

        let mut wrap_pair: Option<(&str, &str)> = None;
        for &(open, close) in &[("{", "}"), ("[", "]"), ("(", ")"), ("<", ">")] {
            if contains_tokens.iter().any(|t| t == open) && contains_tokens.iter().any(|t| t == close) {
                wrap_pair = Some((open, close));
                contains_tokens.retain(|t| t != open && t != close);
                break;
            }
        }

        let mut delims: Vec<String> = Vec::new();
        for d in &explode_delims {
            push_unique(&mut delims, d.clone());
        }
        for t in &contains_tokens {
            push_unique(&mut delims, t.clone());
        }

        let compose = |core: &str, pfx: &str, sfx: &str| -> String {
            let mut s = String::new();
            if !pfx.is_empty() && !core.starts_with(pfx) {
                s.push_str(pfx);
            }
            s.push_str(core);
            if !sfx.is_empty() && !s.ends_with(sfx) {
                s.push_str(sfx);
            }
            while s.len() > 64 {
                s.pop();
            }
            s
        };

        let wrap = |inner: &str| -> String {
            if let Some((wo, wc)) = wrap_pair {
                format!("{}{}{}", wo, inner, wc)
            } else {
                inner.to_string()
            }
        };

        let core1 = if delims.len() >= 2 {
            wrap(&format!("a{}1{}b{}2", delims[1], delims[0], delims[1]))
        } else if delims.len() == 1 {
            wrap(&format!("a{}b", delims[0]))
        } else {
            wrap("a")
        };

        let p0 = prefixes.first().map(String::as_str).unwrap_or("");
        let s0 = suffixes.first().map(String::as_str).unwrap_or("");

        let mut samples = Vec::new();
        let sample1 = compose(&core1, p0, s0);
        if !sample1.is_empty() {
            samples.push(sample1);
        }

        if prefixes.len() >= 2 || suffixes.len() >= 2 {
            let p1 = prefixes.get(1).map(String::as_str).unwrap_or(p0);
            let s1 = suffixes.get(1).map(String::as_str).unwrap_or(s0);
            let sample2 = compose(&core1, p1, s1);
            if !sample2.is_empty() && !samples.contains(&sample2) {
                samples.push(sample2);
            }
        } else if delims.len() >= 2 && explode_delims.is_empty() {
            let core2 = wrap(&format!("a{}b", delims[1]));
            let sample2 = compose(&core2, p0, s0);
            if !sample2.is_empty() && !samples.contains(&sample2) {
                samples.push(sample2);
            }
        } else if delims.len() >= 3 {
            let core2 = wrap(&format!("a{}b{}c", delims[1], delims[2]));
            let sample2 = compose(&core2, p0, s0);
            if !sample2.is_empty() && !samples.contains(&sample2) {
                samples.push(sample2);
            }
        }

        samples.truncate(2);
        samples
    }

    fn extract_arrow_expr_slice(content: &str, start: usize) -> &str {
        let bytes = content.as_bytes();
        let mut depth_paren = 0usize;
        let mut depth_brace = 0usize;
        let mut depth_bracket = 0usize;
        let mut in_single = false;
        let mut in_double = false;
        let mut prev_bs = false;
        for i in start..bytes.len() {
            let b = bytes[i];
            if prev_bs {
                prev_bs = false;
                continue;
            }
            if (in_single || in_double) && b == b'\\' {
                prev_bs = true;
                continue;
            }
            if !in_double && b == b'\'' {
                in_single = !in_single;
            } else if !in_single && b == b'"' {
                in_double = !in_double;
            } else if !in_single && !in_double {
                match b {
                    b'(' => depth_paren += 1,
                    b')' => depth_paren = depth_paren.saturating_sub(1),
                    b'{' => depth_brace += 1,
                    b'}' => depth_brace = depth_brace.saturating_sub(1),
                    b'[' => depth_bracket += 1,
                    b']' => depth_bracket = depth_bracket.saturating_sub(1),
                    b';' if depth_paren == 0 && depth_brace == 0 && depth_bracket == 0 => {
                        return &content[start..i];
                    }
                    _ => {}
                }
            }
        }
        &content[start..]
    }

    fn parse_docblock_callable_param(
        item: &str,
        idx: usize,
        namespace: &str,
        use_map: &HashMap<String, String>,
    ) -> Option<ParameterDefinition> {
        let trimmed = item.trim().trim_end_matches('=').trim();
        if trimmed.is_empty() {
            return None;
        }
        let left = trimmed.splitn(2, '=').next().unwrap_or(trimmed).trim();
        let (raw_type, pname, is_variadic) = if let Some(last_ws) = left.rfind(char::is_whitespace) {
            let last_tok = left[last_ws..].trim();
            if last_tok.starts_with('$') || last_tok.starts_with("...$") || last_tok.starts_with("&$") {
                let type_part = left[..last_ws].trim();
                let is_var = last_tok.starts_with("...");
                let name = last_tok
                    .trim_start_matches("...")
                    .trim_start_matches('&')
                    .trim_start_matches('$')
                    .to_string();
                (if type_part.is_empty() { "mixed" } else { type_part }, name, is_var)
            } else {
                (left, format!("p{}", idx), false)
            }
        } else if left.starts_with('$') || left.starts_with("...$") || left.starts_with("&$") {
            let is_var = left.starts_with("...");
            let name = left
                .trim_start_matches("...")
                .trim_start_matches('&')
                .trim_start_matches('$')
                .to_string();
            ("mixed", name, is_var)
        } else {
            let is_var = left.starts_with("...");
            let type_part = left.trim_start_matches("...").trim();
            (type_part, format!("p{}", idx), is_var)
        };

        let ptype = Self::resolve_php_type(raw_type, namespace, use_map);
        let mut constraints = Vec::new();
        if is_variadic {
            constraints.push("variadic".to_string());
        }
        if ptype == "float" || ptype == "int" || ptype.contains("int") || ptype.contains("float") {
            constraints.push("finite".to_string());
        }
        Some(ParameterDefinition {
            name: pname,
            param_type: ptype,
            constraints,
            default_value: None,
        })
    }

    fn extract_returned_callable_params(
        body: &str,
        docblock: Option<&str>,
        namespace: &str,
        use_map: &HashMap<String, String>,
        regex_consts: &HashMap<String, (String, String)>,
        owner_class: &str,
    ) -> Vec<ParameterDefinition> {
        if !body.is_empty() {
            let closure_re = Regex::new(r"\breturn\s+(?:static\s+)?function\s*\(").unwrap();
            let use_re = Regex::new(r"^\s*use\s*\(").unwrap();
            let brace_re = Regex::new(r"^\s*(?::\s*[^{;]+)?\{").unwrap();
            for mat in closure_re.find_iter(body) {
                let open_paren = mat.end() - 1;
                if let Some((raw_inner, mut cursor)) = Self::extract_balanced_parens_slice(body, open_paren) {
                    if let Some(use_m) = use_re.find(&body[cursor..]) {
                        if let Some((_, after_use)) = Self::extract_balanced_parens_slice(body, cursor + use_m.end() - 1) {
                            cursor = after_use;
                        }
                    }
                    let inner_body = if let Some(brace_m) = brace_re.find(&body[cursor..]) {
                        Self::extract_braced_slice(body, cursor + brace_m.end() - 1).unwrap_or("")
                    } else {
                        ""
                    };
                    let parsed = Self::parse_method_params(
                        raw_inner,
                        None,
                        namespace,
                        use_map,
                        inner_body,
                        regex_consts,
                        owner_class,
                    );
                    if !parsed.is_empty() {
                        return parsed;
                    }
                }
            }

            let arrow_re = Regex::new(r"\breturn\s+(?:static\s+)?fn\s*\(").unwrap();
            let arrow_hdr_re = Regex::new(r"^\s*(?::\s*[^=;\n]+)?=>").unwrap();
            for mat in arrow_re.find_iter(body) {
                let open_paren = mat.end() - 1;
                if let Some((raw_inner, after_close)) = Self::extract_balanced_parens_slice(body, open_paren) {
                    let inner_body = if let Some(arrow_m) = arrow_hdr_re.find(&body[after_close..]) {
                        Self::extract_arrow_expr_slice(body, after_close + arrow_m.end())
                    } else {
                        ""
                    };
                    let parsed = Self::parse_method_params(
                        raw_inner,
                        None,
                        namespace,
                        use_map,
                        inner_body,
                        regex_consts,
                        owner_class,
                    );
                    if !parsed.is_empty() {
                        return parsed;
                    }
                }
            }
        }

        if let Some(doc) = docblock {
            let doc_ret_re = Regex::new(r"@(?:psalm-|phpstan-)?return\s+\??\(?(?:callable|Closure|\\Closure)\s*\(").unwrap();
            if let Some(mat) = doc_ret_re.find(doc) {
                if let Some((inner, _)) = Self::extract_balanced_parens_slice(doc, mat.end() - 1) {
                    let mut out = Vec::new();
                    for (idx, raw_item) in Self::split_top_level_commas(inner).into_iter().enumerate() {
                        let item = raw_item.trim();
                        if item.is_empty() {
                            continue;
                        }
                        if let Some(p) = Self::parse_docblock_callable_param(item, idx, namespace, use_map) {
                            out.push(p);
                        }
                    }
                    if !out.is_empty() {
                        return out;
                    }
                }
            }
        }

        Vec::new()
    }

    /// Extracts top-level (non-class) functions; returns `(Namespace\name, metadata)` pairs.
    pub fn parse_php_functions(content: &str) -> Vec<(String, PhpMethodMetadata)> {
        let ns_regex = Regex::new(r"namespace\s+([^;{\s]+);").unwrap();
        let namespace = ns_regex
            .captures(content)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_default();

        let mut use_map: HashMap<String, String> = HashMap::new();
        let use_re = Regex::new(r"(?m)^\s*use\s+([A-Za-z0-9_\\]+)(?:\s+as\s+([A-Za-z0-9_]+))?\s*;").unwrap();
        for cap in use_re.captures_iter(content) {
            let fqcn = cap[1].trim_start_matches('\\').to_string();
            let alias = cap
                .get(2)
                .map(|m| m.as_str().to_string())
                .unwrap_or_else(|| fqcn.rsplit('\\').next().unwrap_or(&fqcn).to_string());
            use_map.insert(alias, fqcn);
        }

        let mut ranges: Vec<(usize, usize)> = Vec::new();
        let decl_re = Regex::new(
            r"(?m)^[ \t]*(?:final\s+|readonly\s+|abstract\s+)*(?:class|interface|trait|enum)\s+[A-Za-z0-9_]+[^{;]*\{"
        ).unwrap();
        for m in decl_re.find_iter(content) {
            let start = m.end() - 1;
            if let Some(body) = Self::extract_braced_slice(content, start) {
                ranges.push((start, start + body.len() + 2));
            }
        }

        let regex_consts = Self::harvest_php_regex_consts(content);
        let fn_re = Regex::new(
            r"(?m)^[ \t]*function\s+&?([A-Za-z0-9_]+)\s*\(([^)]*)\)(?:\s*:\s*([?A-Za-z0-9_\\|&]+))?\s*\{"
        ).unwrap();
        let mut out = Vec::new();
        for cap in fn_re.captures_iter(content) {
            let whole = cap.get(0).unwrap();
            if ranges.iter().any(|(a, b)| whole.start() > *a && whole.start() < *b) {
                continue;
            }
            let name = cap[1].to_string();
            let body = Self::extract_braced_slice(content, whole.end() - 1).unwrap_or("");
            let docblock = Self::extract_preceding_docblock(&content[..whole.start()]);
            let params = Self::parse_method_params(&cap[2], docblock, &namespace, &use_map, body, &regex_consts, "");
            let native_rt = cap.get(3).map(|m| Self::resolve_php_type(m.as_str().trim(), &namespace, &use_map));
            let return_type = match (
                native_rt.as_deref(),
                docblock.and_then(|d| Self::extract_docblock_return_type(d, &namespace, &use_map)),
            ) {
                (Some("array") | Some("iterable") | None, Some(doc_rt)) => Some(doc_rt),
                (Some(n), _) => Some(n.to_string()),
                (None, None) => None,
            };

            let mut side_effects = Vec::new();
            if Self::body_has_clock_read(body) {
                side_effects.push(DetectedSideEffect {
                    effect_type: "clock_read".to_string(),
                    target: "clock.now".to_string(),
                    mockable: true,
                });
            }
            let lname = name.to_lowercase();
            if body.contains("random_bytes(")
                || body.contains("random_int(")
                || body.contains("mt_rand(")
                || body.contains("uniqid(")
                || lname.contains("random")
                || lname.contains("uuid1")
                || lname.contains("uuid2")
                || lname.contains("uuid4")
                || lname.contains("uuid6")
                || lname.contains("uuid7")
                || lname.contains("fromdatetime")
            {
                side_effects.push(DetectedSideEffect {
                    effect_type: "rng".to_string(),
                    target: "random".to_string(),
                    mockable: true,
                });
            }
            if body.contains("$_ENV")
                || body.contains("$_SERVER")
                || Self::has_standalone_php_call(body, "exec")
                || Self::has_standalone_php_call(body, "system")
            {
                side_effects.push(DetectedSideEffect {
                    effect_type: "unmockable_side_effect".to_string(),
                    target: "global.state".to_string(),
                    mockable: false,
                });
            }
            Self::detect_php_http_and_fs_side_effects(body, &mut side_effects);

            let relational_constraints = Self::extract_relational_and_compound_php(body, &params);
            let emitted_events = Self::extract_emitted_events_php(body);
            let has_catch_block = body.contains("catch (") || body.contains("catch(");
            let returned_callable_params = Self::extract_returned_callable_params(
                body,
                docblock,
                &namespace,
                &use_map,
                &regex_consts,
                "",
            );

            let (required_env_vars, required_constants) = Self::extract_php_env_and_constants(body, "");
            let id = if namespace.is_empty() { name.clone() } else { format!("{}\\{}", namespace, name) };
            out.push((
                id,
                PhpMethodMetadata {
                    name,
                    is_static: false,
                    is_public: true,
                    parameters: params,
                    return_type,
                    returned_callable_params,
                    detected_side_effects: side_effects,
                    throws: Vec::new(),
                    relational_constraints,
                    sequential_mock_targets: Vec::new(),
                    has_catch_block,
                    emitted_events,
                    ctor_constraints: BTreeMap::new(),
                    reads_props: Vec::new(),
                    writes_props: Vec::new(),
                    mock_call_hints: Vec::new(),
                    line_range: Some([
                        Self::line_at(content, whole.start()),
                        Self::line_at(content, Self::subslice_end(content, body).max(whole.end())),
                    ]),
                    required_env_vars,
                    required_constants,
                },
            ));
        }
        out
    }

    pub fn parse_php(content: &str) -> Result<Vec<PhpClassMetadata>, ExtractorError> {
        let mut classes = Vec::new();

        let ns_regex = Regex::new(r"namespace\s+([^;{\s]+);").unwrap();
        let namespace = ns_regex
            .captures(content)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_default();

        let mut use_map: HashMap<String, String> = HashMap::new();
        let use_re = Regex::new(r"(?m)^\s*use\s+([A-Za-z0-9_\\]+)(?:\s+as\s+([A-Za-z0-9_]+))?\s*;").unwrap();
        for cap in use_re.captures_iter(content) {
            let fqcn = cap[1].trim_start_matches('\\').to_string();
            let alias = cap
                .get(2)
                .map(|m| m.as_str().to_string())
                .unwrap_or_else(|| fqcn.rsplit('\\').next().unwrap_or(&fqcn).to_string());
            use_map.insert(alias, fqcn);
        }

        let class_header_re = Regex::new(
            r"((?:final\s+|readonly\s+|abstract\s+)*)class\s+([A-Za-z0-9_]+)(?:\s+extends\s+([A-Za-z0-9_\\]+))?(?:\s+implements\s+([A-Za-z0-9_\\,\s]+?))?\s*\{"
        ).unwrap();

        let mut class_headers = Vec::new();
        for cap in class_header_re.captures_iter(content) {
            let modifiers = cap.get(1).map_or("", |m| m.as_str());
            let is_abstract = modifiers.split_whitespace().any(|w| w == "abstract");
            let class_name = cap[2].to_string();
            let mut implements = Vec::new();
            if let Some(ext) = cap.get(3) {
                implements.push(Self::resolve_php_type(ext.as_str().trim(), &namespace, &use_map));
            }
            if let Some(imp) = cap.get(4) {
                for iface in imp.as_str().split(',') {
                    let trimmed = iface.trim();
                    if !trimmed.is_empty() {
                        implements.push(Self::resolve_php_type(trimmed, &namespace, &use_map));
                    }
                }
            }
            class_headers.push((class_name, is_abstract, implements));
        }

        if class_headers.is_empty() {
            return Ok(classes);
        }

        let requires_fallback = content.contains("@template") || content.contains("@psalm-") || content.contains("array{");

        for (class_name, is_abstract, implements) in class_headers {
            let class_content = Self::extract_class_body(content, &class_name).unwrap_or(content);
            let regex_consts = Self::harvest_php_regex_consts(class_content);
            let class_prop_consts = Self::extract_php_class_property_constants(class_content);
            let class_off = (class_content.as_ptr() as usize).saturating_sub(content.as_ptr() as usize);

            let mut constructor_params = Vec::new();
            let mut private_constructor = false;
            let mut ctor_body_str = "";
            let mut static_factories = Vec::new();
            let public_properties = Vec::new();
            let mut methods = Vec::new();
            let mut method_bodies: Vec<(String, String, bool)> = Vec::new();

            // Constructor Property Promotion and Standard Constructor (public, protected, or private, with balanced parens)
            let ctor_regex = Regex::new(r"(?m)(public|protected|private)?\s*function\s+__construct\s*\(").unwrap();
            if let Some(cap) = ctor_regex.captures(class_content) {
                let full = cap.get(0).unwrap();
                let vis = cap.get(1).map_or("public", |m| m.as_str());
                private_constructor = vis == "private" || vis == "protected";
                let ctor_doc = Self::extract_preceding_docblock(&class_content[..full.start()]);
                if let Some((params_str, after_close)) = Self::extract_balanced_parens_slice(class_content, full.end() - 1) {
                    let ctor_body = class_content[after_close..]
                        .find('{')
                        .and_then(|rel_b| Self::extract_braced_slice(class_content, after_close + rel_b))
                        .unwrap_or("");
                    ctor_body_str = ctor_body;
                    constructor_params = Self::parse_method_params(
                        params_str,
                        ctor_doc,
                        &namespace,
                        &use_map,
                        ctor_body,
                        &regex_consts,
                        &class_name,
                    );
                }
            }

            // Static factories & Methods (with balanced parens so `= new DefaultContext()` in parameter defaults works)
            let method_header_re = Regex::new(
                r"(?m)(public|protected|private)?\s*(static\s+)?function\s+([A-Za-z0-9_]+)\s*\("
            ).unwrap();
            let ret_term_re = Regex::new(r"^\s*(?::\s*([?A-Za-z0-9_\\|&]+))?\s*(\{|;)").unwrap();
            let abstract_prefix_re = Regex::new(r"\babstract\s+").unwrap();

            for cap in method_header_re.captures_iter(class_content) {
                let full = cap.get(0).unwrap();
                let visibility = cap.get(1).map_or("public", |m| m.as_str());
                let is_static = cap.get(2).is_some();
                let method_name = cap[3].to_string();

                let Some((raw_params, after_close)) = Self::extract_balanced_parens_slice(class_content, full.end() - 1) else {
                    continue;
                };
                let Some(rt_cap) = ret_term_re.captures(&class_content[after_close..]) else {
                    continue;
                };
                let raw_rt_str = rt_cap.get(1).map(|m| m.as_str().trim());
                let native_rt = raw_rt_str.map(|s| Self::resolve_php_type(s, &namespace, &use_map));
                let terminator = &rt_cap[2];

                let m_start = full.start();
                let fn_kw_pos = m_start + full.as_str().find("function").unwrap_or(0);
                let lookback_start = class_content[..fn_kw_pos]
                    .char_indices()
                    .rev()
                    .nth(40)
                    .map(|(idx, _)| idx)
                    .unwrap_or(0);
                let raw_before_fn = &class_content[lookback_start..fn_kw_pos];
                let before_fn = raw_before_fn.rsplit([';', '{', '}']).next().unwrap_or(raw_before_fn);
                let before_fn = before_fn
                    .rfind("*/")
                    .map(|pos| &before_fn[pos + 2..])
                    .unwrap_or(before_fn);
                if terminator == ";" || abstract_prefix_re.is_match(before_fn) {
                    continue;
                }

                let docblock = Self::extract_preceding_docblock(&class_content[..m_start]);

                let method_body = if terminator == "{" {
                    let brace_pos = after_close + rt_cap.get(2).unwrap().start();
                    Self::extract_braced_slice(class_content, brace_pos).unwrap_or("")
                } else {
                    ""
                };

                let params = Self::parse_method_params(
                    raw_params,
                    docblock,
                    &namespace,
                    &use_map,
                    method_body,
                    &regex_consts,
                    &class_name,
                );
                let returned_callable_params = Self::extract_returned_callable_params(
                    method_body,
                    docblock,
                    &namespace,
                    &use_map,
                    &regex_consts,
                    &class_name,
                );

                // Register public static factory if return type is self/static/ClassName
                if visibility == "public" && is_static {
                    if let Some(rt_raw) = raw_rt_str {
                        if rt_raw == "self" || rt_raw == "static" || rt_raw == class_name {
                            static_factories.push(FactorySignature {
                                name: method_name.clone(),
                                parameters: params.clone(),
                            });
                        }
                    }
                }

                let return_type = match (native_rt.as_deref(), docblock.and_then(|d| Self::extract_docblock_return_type(d, &namespace, &use_map))) {
                    (Some("array") | Some("iterable") | None, Some(doc_rt)) => Some(doc_rt),
                    (Some(n), _) => Some(n.to_string()),
                    (None, None) => None,
                };

                // Detect side effects scoped to this method body
                let mut side_effects = Vec::new();
                for ctor_p in &constructor_params {
                    let target_method_regex = Regex::new(&format!(r"\$this->{}->([A-Za-z0-9_]+)\(", regex::escape(&ctor_p.name))).unwrap();
                    for call_cap in target_method_regex.captures_iter(method_body) {
                        side_effects.push(DetectedSideEffect {
                            effect_type: "interface_call".to_string(),
                            target: format!("{}.{}", ctor_p.name, &call_cap[1]),
                            mockable: true,
                        });
                    }
                }

                // Clock reads
                if Self::body_has_clock_read(method_body) {
                    side_effects.push(DetectedSideEffect {
                        effect_type: "clock_read".to_string(),
                        target: "clock.now".to_string(),
                        mockable: true,
                    });
                }

                // Non-deterministic sources (RNG / unique ids)
                let lname = method_name.to_lowercase();
                if method_body.contains("random_bytes(")
                    || method_body.contains("random_int(")
                    || method_body.contains("mt_rand(")
                    || method_body.contains("uniqid(")
                    || method_body.contains("str_shuffle(")
                    || method_body.contains("shuffle(")
                    || lname.contains("random")
                    || lname.contains("uuid1")
                    || lname.contains("uuid2")
                    || lname.contains("uuid4")
                    || lname.contains("uuid6")
                    || lname.contains("uuid7")
                    || lname.contains("fromdatetime")
                {
                    side_effects.push(DetectedSideEffect {
                        effect_type: "rng".to_string(),
                        target: "random".to_string(),
                        mockable: true,
                    });
                }

                // Unmockable side effects & HTTP / FS seams
                if method_body.contains("$_ENV")
                    || method_body.contains("$_SERVER")
                    || Self::has_standalone_php_call(method_body, "exec")
                    || Self::has_standalone_php_call(method_body, "system")
                {
                    side_effects.push(DetectedSideEffect {
                        effect_type: "unmockable_side_effect".to_string(),
                        target: "global.state".to_string(),
                        mockable: false,
                    });
                }
                Self::detect_php_http_and_fs_side_effects(method_body, &mut side_effects);

                let relational_constraints = Self::extract_relational_and_compound_php(method_body, &params);
                let has_catch_block = method_body.contains("catch (") || method_body.contains("catch(");
                let emitted_events = Self::extract_emitted_events_php(method_body);
                let ctor_constraints = Self::extract_php_ctor_prop_constraints(method_body, &constructor_params);
                let sequential_mock_targets = Self::detect_sequential_mocks_php(method_body, &side_effects);
                let (reads_props, writes_props) = Self::extract_php_prop_accesses(method_body, &constructor_params);
                let mock_call_hints = Self::extract_php_mock_call_hints(method_body, &constructor_params);

                let (required_env_vars, mut required_constants) = Self::extract_php_env_and_constants(method_body, ctor_body_str);
                for pc in &class_prop_consts {
                    if !required_constants.contains(pc) {
                        required_constants.push(pc.clone());
                    }
                }
                if (method_body.contains("$this->view(") || ctor_body_str.contains("$this->view("))
                    && !required_constants.iter().any(|c| c == "VIEW_NAMESPACE")
                {
                    required_constants.push("VIEW_NAMESPACE".to_string());
                }

                method_bodies.push((method_name.clone(), method_body.to_string(), visibility == "public"));
                methods.push(PhpMethodMetadata {
                    name: method_name,
                    is_static,
                    is_public: visibility == "public",
                    parameters: params,
                    return_type,
                    returned_callable_params,
                    detected_side_effects: side_effects,
                    throws: Vec::new(),
                    relational_constraints,
                    sequential_mock_targets,
                    has_catch_block,
                    emitted_events,
                    ctor_constraints,
                    reads_props,
                    writes_props,
                    mock_call_hints,
                    line_range: Some([
                        Self::line_at(content, class_off + m_start),
                        Self::line_at(
                            content,
                            if method_body.is_empty() {
                                class_off + after_close
                            } else {
                                Self::subslice_end(content, method_body)
                            },
                        ),
                    ]),
                    required_env_vars,
                    required_constants,
                });
            }

            // Propagate transitive clock_read and helper constants/env vars from non-public helpers
            let clock_helpers: Vec<String> = method_bodies
                .iter()
                .filter(|(_, b, is_pub)| !is_pub && Self::body_has_clock_read(b))
                .map(|(n, _, _)| n.clone())
                .collect();
            if !clock_helpers.is_empty() {
                for (idx, m) in methods.iter_mut().enumerate() {
                    if !m.is_public || m.detected_side_effects.iter().any(|e| e.effect_type == "clock_read") {
                        continue;
                    }
                    if let Some((_, caller_body, _)) = method_bodies.get(idx) {
                        if clock_helpers
                            .iter()
                            .any(|h| caller_body.contains(&format!("$this->{}(", h)))
                        {
                            m.detected_side_effects.push(DetectedSideEffect {
                                effect_type: "clock_read".to_string(),
                                target: "clock.now".to_string(),
                                mockable: true,
                            });
                        }
                    }
                }
            }

            for _pass in 0..2 {
                let helper_reqs: Vec<(String, Vec<String>, Vec<String>)> = methods
                    .iter()
                    .filter(|m| !m.is_public && (!m.required_constants.is_empty() || !m.required_env_vars.is_empty()))
                    .map(|m| (m.name.clone(), m.required_constants.clone(), m.required_env_vars.clone()))
                    .collect();
                if helper_reqs.is_empty() {
                    break;
                }
                for (idx, m) in methods.iter_mut().enumerate() {
                    if let Some((_, caller_body, _)) = method_bodies.get(idx) {
                        for (hname, hconsts, henvs) in &helper_reqs {
                            if hname == &m.name {
                                continue;
                            }
                            if caller_body.contains(&format!("$this->{}(", hname))
                                || caller_body.contains(&format!("self::{}(", hname))
                                || caller_body.contains(&format!("static::{}(", hname))
                            {
                                for c in hconsts {
                                    if !m.required_constants.contains(c) {
                                        m.required_constants.push(c.clone());
                                    }
                                }
                                for e in henvs {
                                    if !m.required_env_vars.contains(e) {
                                        m.required_env_vars.push(e.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }

            classes.push(PhpClassMetadata {
                namespace: namespace.clone(),
                class_name,
                is_abstract,
                implements,
                private_constructor,
                constructor_params,
                static_factories,
                public_properties,
                methods,
                requires_fallback,
            });
        }

        Ok(classes)
    }

    fn extract_relational_and_compound_php(body: &str, params: &[ParameterDefinition]) -> Vec<String> {
        let mut out = Vec::new();
        if body.is_empty() || params.is_empty() {
            return out;
        }
        let param_names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();

        // Parameter-to-parameter relational comparisons: `$a < $b`, `$start >= $end`, `$a === $b`
        let rel_re = Regex::new(r"\$([A-Za-z0-9_]+)\s*(===|!==|<=|>=|==|!=|<|>)\s*\$([A-Za-z0-9_]+)").unwrap();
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

        // Linear arithmetic comparisons: `$a + $b > $c`, `$a + $b <= 100`, `2 * $a + $b > 10`
        let arith_re = Regex::new(
            r"(?:(\d+)\s*\*\s*)?\$([A-Za-z0-9_]+)\s*([+-])\s*\$([A-Za-z0-9_]+)\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+|\$[A-Za-z0-9_]+)"
        ).unwrap();
        for cap in arith_re.captures_iter(body) {
            let p1 = &cap[2];
            let p2 = &cap[4];
            let rhs_raw = &cap[6];
            if !param_names.contains(&p1) || !param_names.contains(&p2) {
                continue;
            }
            let rhs_clean = if let Some(rvar) = rhs_raw.strip_prefix('$') {
                if !param_names.contains(&rvar) {
                    continue;
                }
                rvar
            } else {
                rhs_raw
            };
            let op = match &cap[5] {
                "===" => "==",
                "!==" => "!=",
                other => other,
            };
            let k_prefix = cap.get(1).map(|m| format!("{}*", m.as_str())).unwrap_or_default();
            let c = format!("arith:{}{}{} {}{} {}", k_prefix, p1, &cap[3], p2, op, rhs_clean)
                .replace(&format!("{} {}", &cap[3], p2), &format!(" {} {}", &cap[3], p2));
            let clean_c = format!("arith:{}{} {} {} {} {}", k_prefix, p1, &cap[3], p2, op, rhs_clean);
            let _ = c;
            if !out.contains(&clean_c) {
                out.push(clean_c);
                if out.len() >= 6 {
                    break;
                }
            }
        }

        // Compound `if (...)` predicates (2..=4 clauses, supporting nested parens and mixed `&&`/`||`)
        let if_hdr_re = Regex::new(r"\bif\s*\(").unwrap();
        let pred_re = Regex::new(
            r#"^(!?)\$([A-Za-z0-9_]+)(?:\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+(?:\.\d+)?|['"][^'"]+['"]|true|false))?$"#
        ).unwrap();
        let mut compound_count = 0usize;
        for m in if_hdr_re.find_iter(body) {
            if compound_count >= 3 {
                break;
            }
            let Some((raw_cond, _)) = Self::extract_balanced_parens_slice(body, m.end() - 1) else {
                continue;
            };
            if raw_cond.len() > 300 || (!raw_cond.contains("&&") && !raw_cond.contains("||")) {
                continue;
            }
            if let Some(norm) = Self::normalize_compound_php(raw_cond, &param_names, &pred_re) {
                let c = format!("compound:{}", norm);
                if !out.contains(&c) {
                    out.push(c);
                    compound_count += 1;
                }
            }
        }

        out
    }

    fn normalize_compound_php(cond: &str, param_names: &[&str], pred_re: &Regex) -> Option<String> {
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
            let neg = &p_cap[1];
            let pname = &p_cap[2];
            if !param_names.contains(&pname) {
                return None;
            }
            clause_count += 1;
            if clause_count > 4 {
                return None;
            }
            if let (Some(op_m), Some(val_m)) = (p_cap.get(3), p_cap.get(4)) {
                let op = match op_m.as_str() {
                    "===" => "==",
                    "!==" => "!=",
                    o => o,
                };
                norm.push_str(&format!("{} {} {}", pname, op, val_m.as_str()));
            } else {
                norm.push_str(&format!("{}{}", neg, pname));
            }
        }
        if clause_count >= 2 { Some(norm) } else { None }
    }

    fn detect_php_http_and_fs_side_effects(body: &str, side_effects: &mut Vec<DetectedSideEffect>) {
        let is_http = body.contains("curl_exec(")
            || body.contains("curl_init(")
            || body.contains("->sendRequest(")
            || body.contains("file_get_contents('http")
            || body.contains("file_get_contents(\"http");
        if is_http && !side_effects.iter().any(|e| e.effect_type == "http_call") {
            side_effects.push(DetectedSideEffect {
                effect_type: "http_call".to_string(),
                target: "http.request".to_string(),
                mockable: true,
            });
        }

        let fs_lit_re = Regex::new(
            r#"(?:file_get_contents|fopen|readfile|new\s+\\?SplFileObject)\s*\(\s*['"]([^'"]+)['"]"#
        ).unwrap();
        if let Some(cap) = fs_lit_re.captures(body) {
            let p = &cap[1];
            if !p.starts_with("http://") && !p.starts_with("https://") {
                side_effects.push(DetectedSideEffect {
                    effect_type: "fs_read".to_string(),
                    target: format!("fs.read:{}", p),
                    mockable: true,
                });
                return;
            }
        }
        let has_fs = (body.contains("file_get_contents(")
            && !body.contains("file_get_contents('http")
            && !body.contains("file_get_contents(\"http"))
            || body.contains("fopen(")
            || body.contains("fread(")
            || body.contains("readfile(")
            || body.contains("SplFileObject");
        if has_fs && !side_effects.iter().any(|e| e.effect_type == "fs_read") {
            side_effects.push(DetectedSideEffect {
                effect_type: "fs_read".to_string(),
                target: "fs.read".to_string(),
                mockable: true,
            });
        }
    }

    fn extract_php_mock_call_hints(body: &str, ctor_params: &[ParameterDefinition]) -> Vec<MockCallHint> {
        let mut hints = Vec::new();
        if body.is_empty() || ctor_params.is_empty() {
            return hints;
        }
        for cp in ctor_params {
            let pat = format!(r"\$this->{}\->([A-Za-z0-9_]+)\s*\(", regex::escape(&cp.name));
            let Ok(re) = Regex::new(&pat) else {
                continue;
            };
            for cap in re.captures_iter(body) {
                let m = cap.get(0).unwrap();
                let dep_method = &cap[1];
                let Some((args_str, after_close)) = Self::extract_balanced_parens_slice(body, m.end() - 1) else {
                    continue;
                };
                let args = Self::split_top_level_commas(args_str);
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
                        if let Some(var_name) = a.strip_prefix('$') {
                            let is_local_obj = body[..m.start()].contains(&format!("${} = []", var_name))
                                || body[..m.start()].contains(&format!("${} = new ", var_name));
                            if is_local_obj {
                                if let Ok(prop_re) = Regex::new(&format!(
                                    r"\${}(?:->([A-Za-z_][A-Za-z0-9_]*)|\[['\x22]([A-Za-z_][A-Za-z0-9_]*)['\x22]\])",
                                    regex::escape(var_name)
                                )) {
                                    if let Some(p_cap) = prop_re.captures(&body[after_close..]) {
                                        if let Some(pm) = p_cap.get(1).or_else(|| p_cap.get(2)) {
                                            mutate_arg_index = Some(idx);
                                            mutate_prop = Some(pm.as_str().to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                let unconditional = Self::php_brace_depth_at(body, m.start()) == 0;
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

    fn php_brace_depth_at(s: &str, offset: usize) -> usize {
        let mut depth = 0usize;
        let mut in_sq = false;
        let mut in_dq = false;
        let mut esc = false;
        for (i, ch) in s.char_indices() {
            if i >= offset {
                break;
            }
            if esc {
                esc = false;
                continue;
            }
            if (in_sq || in_dq) && ch == '\\' {
                esc = true;
                continue;
            }
            if !in_dq && ch == '\'' {
                in_sq = !in_sq;
            } else if !in_sq && ch == '"' {
                in_dq = !in_dq;
            } else if !in_sq && !in_dq {
                if ch == '{' {
                    depth += 1;
                } else if ch == '}' {
                    depth = depth.saturating_sub(1);
                }
            }
        }
        depth
    }

    fn extract_emitted_events_php(body: &str) -> Vec<String> {
        let mut events = Vec::new();
        if body.is_empty() {
            return events;
        }
        let cls_re = Regex::new(r"->dispatch\(\s*new\s+([A-Za-z0-9_\\]+)").unwrap();
        for cap in cls_re.captures_iter(body) {
            let short = cap[1].rsplit('\\').next().unwrap_or(&cap[1]).to_string();
            if !events.contains(&short) {
                events.push(short);
                if events.len() >= 4 {
                    return events;
                }
            }
        }
        let str_re = Regex::new(r#"->(?:dispatch|emit|trigger)\(\s*['"]([A-Za-z0-9_.:-]+)['"]"#).unwrap();
        for cap in str_re.captures_iter(body) {
            let ev = cap[1].to_string();
            if !events.contains(&ev) {
                events.push(ev);
                if events.len() >= 4 {
                    break;
                }
            }
        }
        events
    }

    fn extract_php_ctor_prop_constraints(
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
                r"\$this->{}\s*(?:===?|!==?)\s*['\x22]([A-Za-z0-9_./:-]{{1,32}})['\x22]",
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
                r"\$this->{}\b\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+(?:\.\d+)?)",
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

    fn detect_sequential_mocks_php(body: &str, effects: &[DetectedSideEffect]) -> Vec<String> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for eff in effects {
            if eff.mockable && (eff.effect_type == "interface_call" || eff.effect_type == "service_call") {
                *counts.entry(eff.target.clone()).or_insert(0) += 1;
            }
        }
        let has_loop = body.contains("foreach (")
            || body.contains("foreach(")
            || body.contains("for (")
            || body.contains("while (");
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

    fn extract_php_prop_accesses(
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
            let clean = cp.param_type.trim().trim_start_matches('?').to_lowercase();
            let is_scalar_or_col = clean.is_empty()
                || matches!(
                    clean.as_str(),
                    "int" | "integer" | "float" | "double" | "string" | "bool" | "boolean" | "array" | "iterable" | "mixed" | "callable"
                )
                || clean.ends_with("[]")
                || clean.starts_with("array<")
                || clean.starts_with("list<");
            if !is_scalar_or_col {
                excluded.push(cp.name.clone());
            }
        }
        let dep_call_re = Regex::new(r"\$this->([A-Za-z_][A-Za-z0-9_]*)->[A-Za-z0-9_]+\s*\(").unwrap();
        for cap in dep_call_re.captures_iter(body) {
            let p = cap[1].to_string();
            if !excluded.contains(&p) {
                excluded.push(p);
            }
        }

        let write_re = Regex::new(
            r"\$this->([A-Za-z_][A-Za-z0-9_]*)\s*(?:\[[^\]]*\]\s*)?(?:=[^=]|\.=|\+=|-=|\+\+|--)"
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
        if writes.len() < 8 {
            let unset_re = Regex::new(r"unset\s*\(\s*\$this->([A-Za-z_][A-Za-z0-9_]*)").unwrap();
            for cap in unset_re.captures_iter(body) {
                let prop = cap[1].to_string();
                if !excluded.contains(&prop) && !writes.contains(&prop) {
                    writes.push(prop);
                    if writes.len() >= 8 {
                        break;
                    }
                }
            }
        }

        let assign_lhs_re = Regex::new(r"^\s*(?:\[[^\]]*\]\s*)?(?:=[^=]|\.=|\+=|-=|\+\+|--)").unwrap();
        let read_re = Regex::new(r"\$this->([A-Za-z_][A-Za-z0-9_]*)").unwrap();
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_php_line_ranges_and_structural_sample_hardening() {
        let src = "<?php\nnamespace A;\nclass K {\n    public function a(string $u): string {\n        if (strpos($u, '\\\\') !== false) {\n            throw new \\Exception('x');\n        }\n        return $u;\n    }\n    public function b(string $p): int {\n        return preg_match($p, 'x');\n    }\n    public function c(string $fromRegexp): string {\n        $match = 'preg_replace';\n        return $match($fromRegexp, 'y', 'x');\n    }\n}\n";
        let classes = PhpExtractor::parse_php(src).unwrap();
        let m = &classes[0].methods[0];
        assert_eq!(m.line_range, Some([4, 9]));
        let a = &m.parameters[0];
        assert!(!a.constraints.iter().any(|c| c.contains('\\')), "{:?}", a.constraints);
        let b = &classes[0].methods[1].parameters[0];
        assert!(b.constraints.iter().any(|c| c == "struct_sample:/test/"), "{:?}", b.constraints);
        let c = &classes[0].methods[2].parameters[0];
        assert!(c.constraints.iter().any(|x| x == "struct_sample:/test/"), "{:?}", c.constraints);
    }

    #[test]
    fn test_php_curl_exec_not_global_state_and_transitive_clock_read() {
        let src = "<?php\nnamespace App;\nclass Client {\n    public function fetch(string $u) {\n        return curl_exec($u);\n    }\n    public function shellRun(string $c) {\n        return exec($c);\n    }\n    public function stamp(): string {\n        return date('Y-m-d H:i:s');\n    }\n    public function greet(string $k): string {\n        if ($k === 'now') { return $this->current_time($k); }\n        return $k;\n    }\n    private function current_time(string $p): string {\n        return date('H:i', time());\n    }\n}\n";
        let doc = PhpExtractor::extract_source("app/Client.php", src).unwrap();
        let fetch = doc.targets.iter().find(|t| t.id.ends_with("::fetch")).unwrap();
        assert!(!fetch.detected_side_effects.iter().any(|e| !e.mockable), "{:?}", fetch.detected_side_effects);
        let shell = doc.targets.iter().find(|t| t.id.ends_with("::shellRun")).unwrap();
        assert!(shell.detected_side_effects.iter().any(|e| !e.mockable && e.target == "global.state"));
        let stamp = doc.targets.iter().find(|t| t.id.ends_with("::stamp")).unwrap();
        assert!(stamp.detected_side_effects.iter().any(|e| e.effect_type == "clock_read"));
        let greet = doc.targets.iter().find(|t| t.id.ends_with("::greet")).unwrap();
        assert!(greet.detected_side_effects.iter().any(|e| e.effect_type == "clock_read"));
    }

    #[test]
    fn test_php_extracts_required_constants_and_env_vars() {
        let src = "<?php\nnamespace App\\Controller;\nclass Portal {\n    public function __construct() {\n        $d = DB_SETTINGS;\n    }\n    public function run(): string {\n        $mode = getenv('APP_MODE');\n        if (defined('PORTAL') && PORTAL == 'FA') { return 'fa'; }\n        return $mode ?: PHP_EOL;\n    }\n}\n";
        let doc = PhpExtractor::extract_source("app/Portal.php", src).unwrap();
        let run = &doc.targets[0];
        assert!(run.required_constants.contains(&"DB_SETTINGS".to_string()), "{:?}", run.required_constants);
        assert!(run.required_constants.contains(&"PORTAL".to_string()), "{:?}", run.required_constants);
        assert!(run.required_constants.contains(&"PORTAL=FA".to_string()), "{:?}", run.required_constants);
        assert!(!run.required_constants.contains(&"PHP_EOL".to_string()), "{:?}", run.required_constants);
        assert!(run.required_env_vars.contains(&"APP_MODE".to_string()), "{:?}", run.required_env_vars);
    }

    #[test]
    fn test_php_class_property_constants_and_helper_propagation() {
        let src = "<?php\nnamespace app\\models\\dwh\\helpers;\nclass ChartHelper {\n    public $projectID = DWH_PROJECT_ID;\n    public $colors = [DEFAULT_CHART_COLOR ?? '#0065ad'];\n    public function render(): array {\n        $token = $this->secretToken();\n        return [$this->projectID, $this->colors, $token];\n    }\n    private function secretToken(): string {\n        return $this->loadFromEnv();\n    }\n    private function loadFromEnv(): string {\n        return getenv('DWH_TOKEN') ?: DWH_DATASET_ID;\n    }\n}\n";
        let doc = PhpExtractor::extract_source("app/models/dwh/helpers/ChartHelper.php", src).unwrap();
        let render = doc.targets.iter().find(|t| t.id.ends_with("::render")).unwrap();
        assert!(render.required_constants.contains(&"DWH_PROJECT_ID".to_string()), "{:?}", render.required_constants);
        assert!(render.required_constants.contains(&"DEFAULT_CHART_COLOR".to_string()), "{:?}", render.required_constants);
        assert!(render.required_constants.contains(&"DWH_DATASET_ID".to_string()), "{:?}", render.required_constants);
        assert!(render.required_env_vars.contains(&"DWH_TOKEN".to_string()), "{:?}", render.required_env_vars);
    }

    #[test]
    fn test_php_variadic_private_ctor_match_and_phpdoc() {
        let code = r#"<?php
namespace Yiisoft\Router;

use Psr\Http\Message\ResponseInterface;

final class MatchingResult
{
    private function __construct(private readonly ?Route $route) {}

    public static function fromSuccess(Route $route, array $arguments): self
    {
        return new self($route);
    }

    public static function fromFailure(array $methods): self
    {
        return new self(null);
    }

    public function getData(string $key): mixed
    {
        return match ($key) {
            'name' => 'x',
            'pattern' => '/a',
            'hosts' => [],
            default => null,
        };
    }

    /**
     * @param Route|Group ...$routes
     */
    public function addRoute(Route|Group ...$routes): self
    {
        return $this;
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/MatchingResult.php", code).unwrap();
        let get_data = doc.targets.iter().find(|t| t.id == "Yiisoft\\Router\\MatchingResult::getData").unwrap();
        assert!(get_data.signature.private_constructor);
        assert_eq!(get_data.signature.static_factories.len(), 2);
        assert!(get_data.signature.parameters[0].constraints.contains(&"eq:name".to_string()));
        assert!(get_data.signature.parameters[0].constraints.contains(&"eq:pattern".to_string()));

        let add_route = doc.targets.iter().find(|t| t.id == "Yiisoft\\Router\\MatchingResult::addRoute").unwrap();
        assert_eq!(add_route.signature.parameters[0].name, "routes");
        assert!(add_route.signature.parameters[0].constraints.contains(&"variadic".to_string()));
    }

    #[test]
    fn test_php_standalone_functions_and_rng_side_effects() {
        let code = r#"<?php
namespace Ramsey\Uuid;

function uuid4(): string
{
    return bin2hex(random_bytes(16));
}

final class ByteString
{
    public static function fromRandom(int $length = 16): self
    {
        return new self();
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/functions.php", code).unwrap();
        let fn_target = doc.targets.iter().find(|t| t.id == "Ramsey\\Uuid\\uuid4").unwrap();
        assert_eq!(fn_target.kind, autotest_core::ir::TargetKind::Function);
        assert!(fn_target.detected_side_effects.iter().any(|e| e.effect_type == "rng"));

        let from_random = doc.targets.iter().find(|t| t.id == "Ramsey\\Uuid\\ByteString::fromRandom").unwrap();
        assert!(from_random.detected_side_effects.iter().any(|e| e.effect_type == "rng"));
    }

    #[test]
    fn test_php_static_constraint_mechanisms_length_regex_lookup_and_forwarding() {
        let code = r#"<?php
namespace Demo;

final class Urn
{
    private const REGEXP_URN_PARTS = '/^urn:(?<nid>[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?):(?<nss>.*?)$/xi';

    private function __construct(private string $bytes)
    {
        if (strlen($this->bytes) !== 16) {
            throw new \InvalidArgumentException('must be 16 bytes');
        }
    }

    public static function new(string $urn): self
    {
        return self::fromString($urn);
    }

    public static function fromString(string $urn): self
    {
        1 === preg_match(self::REGEXP_URN_PARTS, $urn, $matches) || throw new \RuntimeException('bad');
        return new self('0000000000000000');
    }

    public static function of(int|string $amount, string $currency, Context $ctx = new DefaultContext()): self
    {
        if (!isset($this->currencyData[$currency])) {
            throw new \RuntimeException('unknown');
        }
        return new self('0000000000000000');
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/Urn.php", code).unwrap();
        let from_str = doc.targets.iter().find(|t| t.id == "Demo\\Urn::fromString").unwrap();
        assert!(from_str.signature.parameters[0].constraints.contains(&"valid:urn:aa:a".to_string()));
        assert!(from_str.signature.parameters[0].constraints.contains(&"eq:urn:aa:a".to_string()));
        assert!(from_str.signature.constructor_args[0].constraints.contains(&"length == 16".to_string()));

        let new_fn = doc.targets.iter().find(|t| t.id == "Demo\\Urn::new").unwrap();
        assert!(new_fn.signature.parameters[0].constraints.contains(&"forward:Urn::fromString:0".to_string()));

        // Verify balanced-paren default initializer `= new DefaultContext()` in `of(...)` was parsed as both target and static factory
        let of_fn = doc.targets.iter().find(|t| t.id == "Demo\\Urn::of").unwrap();
        assert_eq!(of_fn.signature.parameters.len(), 3);
        assert!(of_fn.signature.parameters[1].constraints.contains(&"lookup_key:currencyData".to_string()));
        assert!(of_fn.signature.static_factories.iter().any(|f| f.name == "of"));
    }

    #[test]
    fn test_php_relational_compound_loop_events_and_sequential_mocks() {
        let code = r#"<?php
namespace Billing;

class RangeProcessor
{
    public function __construct(private RateClient $client, private string $mode = 'fast') {}

    public function evaluate(int $start, int $end, array $items): int
    {
        if ($start > 0 && $end > 0) {
            if ($start >= $end) {
                throw new \InvalidArgumentException('bad range');
            }
        }
        $sum = 0;
        try {
            foreach ($items as $item) {
                $sum += $this->client->fetch($item);
            }
            $this->dispatcher->dispatch(new RangeEvaluated());
        } catch (\Throwable $e) {
            return 0;
        }
        if ($this->mode === 'strict') {
            return $sum + 1;
        }
        return $sum;
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/RangeProcessor.php", code).unwrap();
        let t = &doc.targets[0];
        assert!(t.has_catch_block);
        assert!(t.emitted_events.contains(&"RangeEvaluated".to_string()));
        assert!(t.sequential_mock_targets.contains(&"client.fetch".to_string()));
        assert!(t.relational_constraints.contains(&"rel:start>=end".to_string()));
        assert!(t.relational_constraints.contains(&"compound:start > 0&&end > 0".to_string()));
        assert!(t.signature.parameters[0].constraints.contains(&"cmp:>:0".to_string()));
        assert!(t.signature.parameters[2].constraints.contains(&"loop_iter".to_string()));
        assert!(t.signature.constructor_args[1].constraints.contains(&"eq:strict".to_string()));
    }

    #[test]
    fn test_php_reads_and_writes_props_excludes_deps() {
        let code = r#"<?php
class Channel {
    private bool $connected = false;
    public function __construct(private TransportClient $client) {}
    public function open(): void {
        $this->connected = true;
        $this->client->connect();
    }
    public function send(string $msg): bool {
        if (!$this->connected) {
            return false;
        }
        return $this->client->write($msg);
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/Channel.php", code).unwrap();
        let open_t = doc.targets.iter().find(|t| t.id == "Channel::open").unwrap();
        assert!(open_t.writes_props.contains(&"connected".to_string()));
        assert!(!open_t.writes_props.contains(&"client".to_string()));

        let send_t = doc.targets.iter().find(|t| t.id == "Channel::send").unwrap();
        assert!(send_t.reads_props.contains(&"connected".to_string()));
        assert!(!send_t.reads_props.contains(&"client".to_string()));
    }

    #[test]
    fn test_php_nested_compound_arith_seams_and_mock_hints() {
        let code = r#"<?php
class OrderProcessor {
    public function __construct(private RepoInterface $repo, private LoggerInterface $logger) {}

    public function handle(int $a, int $b, int $c): bool {
        if (($a > 0 && $b > 0) || $c > 10) {
            $first = $this->repo->find('A');
            $second = $this->repo->find('B');
        }
        if ($a + $b > $c) {
            $cfg = file_get_contents('app.conf');
            $raw = curl_exec($ch);
        }
        $buf = [];
        $this->repo->fill($buf);
        $ok = $buf['loaded'];
        $this->logger->log('done');
        return true;
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/OrderProcessor.php", code).unwrap();
        let t = &doc.targets[0];
        assert!(t.relational_constraints.iter().any(|c| c.starts_with("compound:(a > 0&&b > 0)||c > 10")));
        assert!(t.relational_constraints.iter().any(|c| c.starts_with("arith:") && c.contains("a + b > c")));
        assert!(t.detected_side_effects.iter().any(|e| e.effect_type == "fs_read" && e.target == "fs.read:app.conf"));
        assert!(t.detected_side_effects.iter().any(|e| e.effect_type == "http_call"));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.find" && h.literal_args == vec![serde_json::json!("A")]));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.find" && h.literal_args == vec![serde_json::json!("B")]));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "logger.log" && h.unconditional));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.fill" && h.mutate_arg_index == Some(0) && h.mutate_prop.as_deref() == Some("loaded")));
    }

    #[test]
    fn test_php_abstract_class_skips_abstract_methods_and_unset_writes() {
        let code = r#"<?php
namespace App\Core;

use App\Contracts\HandlerInterface;

abstract class BaseRunner
{
    private array $cache = [];

    abstract public function execute(string $name): void;

    protected abstract function hook(): int;

    /**
     * Concrete abstract helper docblock mention should not skip this method.
     */
    public function reset(LocalHelper $helper): void
    {
        unset($this->cache['last']);
    }
}

final class ConcreteRunner extends BaseRunner
{
    public function execute(string $name): void {}
}
"#;
        let doc = PhpExtractor::extract_source("src/BaseRunner.php", code).unwrap();
        // Abstract methods skipped
        assert!(doc.targets.iter().all(|t| t.id != "App\\Core\\BaseRunner::execute"));
        assert!(doc.targets.iter().all(|t| t.id != "App\\Core\\BaseRunner::hook"));

        let reset = doc.targets.iter().find(|t| t.id == "App\\Core\\BaseRunner::reset").unwrap();
        assert!(reset.signature.is_abstract);
        assert!(reset.writes_props.contains(&"cache".to_string()));
        // Un-imported short name stays unprefixed (resolve_php_type behavior preserved)
        assert_eq!(reset.signature.parameters[0].param_type, "LocalHelper");

        let concrete = doc.targets.iter().find(|t| t.id == "App\\Core\\ConcreteRunner::execute").unwrap();
        assert!(!concrete.signature.is_abstract);
        assert_eq!(concrete.signature.implements, vec!["BaseRunner".to_string()]);
    }

    #[test]
    fn test_php_returned_callable_params_closure_arrow_and_docblock() {
        let code = r#"<?php
namespace Functional;

use App\Model\Item;

class Currier
{
    public function makeChecker(string $prefix): \Closure
    {
        return static function (string $value, int $minLen = 1) use ($prefix): bool {
            if ($minLen > 3 && $value === 'ok') {
                return true;
            }
            return str_starts_with($value, $prefix);
        };
    }

    public function makeMultiplier(): callable
    {
        return fn(int $x, Item $item): int => $x > 5 ? $x * 2 : $x;
    }

    /**
     * @return callable(Item $item, int): bool
     */
    public function makeFromDoc(): callable
    {
        return $this->delegate();
    }
}

function top_factory(): \Closure
{
    return function (string $s): int {
        return strlen($s) === 4 ? 1 : 0;
    };
}
"#;
        let doc = PhpExtractor::extract_source("src/Currier.php", code).unwrap();

        let checker = doc.targets.iter().find(|t| t.id == "Functional\\Currier::makeChecker").unwrap();
        assert_eq!(checker.signature.returned_callable_params.len(), 2);
        assert_eq!(checker.signature.returned_callable_params[0].name, "value");
        assert_eq!(checker.signature.returned_callable_params[0].param_type, "string");
        assert!(checker.signature.returned_callable_params[0].constraints.contains(&"eq:ok".to_string()));
        assert_eq!(checker.signature.returned_callable_params[1].name, "minLen");
        assert!(checker.signature.returned_callable_params[1].constraints.contains(&"cmp:>:3".to_string()));

        let mult = doc.targets.iter().find(|t| t.id == "Functional\\Currier::makeMultiplier").unwrap();
        assert_eq!(mult.signature.returned_callable_params.len(), 2);
        assert_eq!(mult.signature.returned_callable_params[0].name, "x");
        assert!(mult.signature.returned_callable_params[0].constraints.contains(&"cmp:>:5".to_string()));
        assert_eq!(mult.signature.returned_callable_params[1].name, "item");
        assert_eq!(mult.signature.returned_callable_params[1].param_type, "App\\Model\\Item");

        let from_doc = doc.targets.iter().find(|t| t.id == "Functional\\Currier::makeFromDoc").unwrap();
        assert_eq!(from_doc.signature.returned_callable_params.len(), 2);
        assert_eq!(from_doc.signature.returned_callable_params[0].name, "item");
        assert_eq!(from_doc.signature.returned_callable_params[0].param_type, "App\\Model\\Item");
        assert_eq!(from_doc.signature.returned_callable_params[1].name, "p1");
        assert_eq!(from_doc.signature.returned_callable_params[1].param_type, "int");

        let top_fn = doc.targets.iter().find(|t| t.id == "Functional\\top_factory").unwrap();
        assert_eq!(top_fn.signature.returned_callable_params.len(), 1);
        assert_eq!(top_fn.signature.returned_callable_params[0].name, "s");
        assert!(top_fn.signature.returned_callable_params[0].constraints.contains(&"length == 4".to_string()));
    }

    #[test]
    fn test_php_callback_return_inference_and_structural_string_samples() {
        let code = r#"<?php
namespace Pipeline;

use App\Dto\Result;

class Transformer
{
    /**
     * @param callable(int): Result $mapper
     * @param ?\Closure(string): int $scorer
     */
    public function run(
        callable $mapper,
        ?\Closure $scorer,
        callable $pred,
        callable $formatter,
        $listGen,
        string $kvPairs,
        string $bracedCsv,
        string $singleDelim,
        string $affixed,
    ): void {
        if (!$pred(1)) {
            return;
        }
        $len = strlen($formatter('hi'));
        foreach ($listGen() as $row) {
            $n = count($listGen());
        }
        $rows = explode(';', $kvPairs);
        if (str_contains($kvPairs, '=')) {
            $ok = true;
        }
        if (str_contains($bracedCsv, '{') && str_contains($bracedCsv, '}')) {
            $parts = explode(',', $bracedCsv);
        }
        $segs = explode(':', $singleDelim);
        if (str_starts_with($affixed, 'pre_') && str_ends_with($affixed, '.json') && strpos($affixed, '/') !== false) {
            $ok = false;
        }
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/Transformer.php", code).unwrap();
        let run = doc.targets.iter().find(|t| t.id == "Pipeline\\Transformer::run").unwrap();
        let params = &run.signature.parameters;

        assert!(params[0].constraints.contains(&"cb_return:App\\Dto\\Result".to_string()));
        assert!(params[1].constraints.contains(&"cb_return:int".to_string()));
        assert!(params[2].constraints.contains(&"cb_return:bool".to_string()));
        assert!(params[3].constraints.contains(&"cb_return:string".to_string()));
        assert!(params[4].constraints.contains(&"cb_return:array".to_string()));

        assert!(params[5].constraints.contains(&"struct_sample:a=1;b=2".to_string()));
        assert!(params[6].constraints.contains(&"struct_sample:{a,b}".to_string()));
        assert!(params[7].constraints.contains(&"struct_sample:a:b".to_string()));
        assert!(params[8].constraints.contains(&"struct_sample:pre_a/b.json".to_string()));
    }

    #[test]
    fn test_php_type_guard_and_nullable_guard_constraints() {
        let code = r#"<?php
namespace Guards;

use App\Dto\Item;

class Inspector
{
    public function inspect(mixed $val, mixed $opt): string
    {
        if (is_array($val)) {
            return 'arr';
        }
        if ($val instanceof Item) {
            return 'item';
        }
        if ($val === null || isset($opt)) {
            return $opt ?? 'none';
        }
        if (is_callable($opt)) {
            return 'cb';
        }
        return 'other';
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/Inspector.php", code).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "Guards\\Inspector::inspect").unwrap();
        let val_cs = &t.signature.parameters[0].constraints;
        assert!(val_cs.contains(&"type_guard:array".to_string()));
        assert!(val_cs.contains(&"instanceof:App\\Dto\\Item".to_string()));
        assert!(val_cs.contains(&"nullable_guard".to_string()));

        let opt_cs = &t.signature.parameters[1].constraints;
        assert!(opt_cs.contains(&"type_guard:callable".to_string()));
        assert!(opt_cs.contains(&"nullable_guard".to_string()));
    }
}
