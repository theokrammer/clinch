use std::collections::{BTreeMap, HashMap};
use regex::Regex;
use crate::ir::{FactorySignature, ParameterDefinition, ScenarioDocument, TargetKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumCaseEntry {
    pub case_name: String,
    pub value: Option<serde_json::Value>,
    pub is_php_enum: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassPropMethodEntry {
    pub method: String,
    pub parameters: Vec<ParameterDefinition>,
    pub reads_props: Vec<String>,
    pub writes_props: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ClassIndexEntry {
    pub name: String,
    pub short_name: String,
    pub source_file: String,
    pub implements: Vec<String>,
    pub private_constructor: bool,
    pub is_abstract: bool,
    pub constructor_params: Vec<ParameterDefinition>,
    pub static_factories: Vec<FactorySignature>,
    pub mutators: Vec<(String, Vec<ParameterDefinition>)>,
    pub consumer_methods: Vec<(String, Vec<ParameterDefinition>)>,
    pub method_return_types: BTreeMap<String, String>,
    pub prop_methods: Vec<ClassPropMethodEntry>,
}

#[derive(Debug, Clone, Default)]
pub struct ProjectIndex {
    pub classes: BTreeMap<String, ClassIndexEntry>,
    pub short_name_map: BTreeMap<String, String>,
    pub interface_impls: BTreeMap<String, Vec<String>>,
    pub interface_methods: BTreeMap<String, BTreeMap<String, String>>,
    pub string_constants: BTreeMap<String, String>,
    pub lookup_table_keys: BTreeMap<String, Vec<String>>,
    pub scoped_lookup_table_keys: BTreeMap<(String, String), Vec<String>>,
    pub enum_cases: BTreeMap<String, Vec<EnumCaseEntry>>,
    pub literal_type_aliases: BTreeMap<String, Vec<serde_json::Value>>,
    pub const_object_values: BTreeMap<String, Vec<serde_json::Value>>,
    pub const_object_keys: BTreeMap<String, Vec<serde_json::Value>>,
    pub const_union_refs: BTreeMap<String, (String, bool)>,
    pub discriminated_unions: BTreeMap<String, Vec<serde_json::Map<String, serde_json::Value>>>,
    pub class_extends: BTreeMap<String, String>,
    pub class_constants: BTreeMap<String, Vec<String>>,
    pub method_param_constraints: BTreeMap<String, Vec<Vec<String>>>,
    pub env_defaults: BTreeMap<String, String>,
    pub constant_defaults: BTreeMap<String, serde_json::Value>,
}

impl ProjectIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn index_document(&mut self, doc: &ScenarioDocument) {
        let source_file = doc.source.file.clone();
        for target in &doc.targets {
            // Index parameter constraints for inter-procedural forwarding resolution
            let param_c: Vec<Vec<String>> = target
                .signature
                .parameters
                .iter()
                .map(|p| p.constraints.clone())
                .collect();
            if !param_c.is_empty() {
                self.record_method_constraints(&target.id, &param_c);
                if let Some((cls, m)) = split_class_method(&target.id) {
                    let short_cls = short_name_of(cls);
                    self.record_method_constraints(&format!("{}::{}", short_cls, m), &param_c);
                    self.record_method_constraints(&format!("{}.{}", short_cls, m), &param_c);
                    self.record_method_constraints(m, &param_c);
                } else {
                    let short_fn = short_name_of(&target.id);
                    self.record_method_constraints(short_fn, &param_c);
                }
            }
            if !target.signature.constructor_args.is_empty() {
                let ctor_c: Vec<Vec<String>> = target
                    .signature
                    .constructor_args
                    .iter()
                    .map(|p| p.constraints.clone())
                    .collect();
                if let Some((cls, _)) = split_class_method(&target.id) {
                    let short_cls = short_name_of(cls);
                    self.record_method_constraints(&format!("{}::__construct", cls), &ctor_c);
                    self.record_method_constraints(&format!("{}::__construct", short_cls), &ctor_c);
                }
            }
            for f in &target.signature.static_factories {
                let fc: Vec<Vec<String>> = f.parameters.iter().map(|p| p.constraints.clone()).collect();
                if !fc.is_empty() {
                    if let Some((cls, _)) = split_class_method(&target.id) {
                        let short_cls = short_name_of(cls);
                        self.record_method_constraints(&format!("{}::{}", cls, f.name), &fc);
                        self.record_method_constraints(&format!("{}::{}", short_cls, f.name), &fc);
                        self.record_method_constraints(&f.name, &fc);
                    }
                }
            }

            if target.kind != TargetKind::Method && target.signature.constructor_args.is_empty() && target.signature.static_factories.is_empty() {
                continue;
            }
            let Some((class_name, method_name)) = split_class_method(&target.id) else {
                continue;
            };
            let short = short_name_of(class_name).to_string();
            if !target.required_constants.is_empty() {
                for key in [class_name.to_string(), short.clone()] {
                    let list = self.class_constants.entry(key).or_default();
                    for c in &target.required_constants {
                        if !list.contains(c) {
                            list.push(c.clone());
                        }
                    }
                }
            }
            let entry = self.classes.entry(class_name.to_string()).or_insert_with(|| ClassIndexEntry {
                name: class_name.to_string(),
                short_name: short.clone(),
                source_file: source_file.clone(),
                implements: target.signature.implements.clone(),
                private_constructor: target.signature.private_constructor,
                is_abstract: target.signature.is_abstract,
                constructor_params: target.signature.constructor_args.clone(),
                static_factories: target.signature.static_factories.clone(),
                mutators: Vec::new(),
                consumer_methods: Vec::new(),
                method_return_types: BTreeMap::new(),
                prop_methods: Vec::new(),
            });

            if entry.source_file.is_empty() {
                entry.source_file = source_file.clone();
            }
            if entry.constructor_params.is_empty() && !target.signature.constructor_args.is_empty() {
                entry.constructor_params = target.signature.constructor_args.clone();
            }
            if entry.static_factories.is_empty() && !target.signature.static_factories.is_empty() {
                entry.static_factories = target.signature.static_factories.clone();
            }
            if entry.implements.is_empty() && !target.signature.implements.is_empty() {
                entry.implements = target.signature.implements.clone();
            }
            if target.signature.private_constructor {
                entry.private_constructor = true;
            }
            if target.signature.is_abstract {
                entry.is_abstract = true;
            }

            if let Some(ref rt) = target.signature.return_type {
                entry.method_return_types.insert(method_name.to_string(), rt.clone());
            }

            if is_mutator_method_name(method_name)
                && !entry.mutators.iter().any(|(m, _)| m == method_name)
            {
                entry.mutators.push((method_name.to_string(), target.signature.parameters.clone()));
            }

            let has_unmockable = target.detected_side_effects.iter().any(|e| !e.mockable);
            if target.kind == TargetKind::Method
                && !has_unmockable
                && !method_name.starts_with('_')
                && target.signature.parameters.len() <= 2
                && !entry.consumer_methods.iter().any(|(m, _)| m == method_name)
            {
                entry.consumer_methods.push((method_name.to_string(), target.signature.parameters.clone()));
                entry.consumer_methods.sort_by_key(|(m, _)| consumer_method_rank(m));
                if entry.consumer_methods.len() > 4 {
                    entry.consumer_methods.truncate(4);
                }
            }

            if target.kind == TargetKind::Method
                && !has_unmockable
                && (!target.reads_props.is_empty() || !target.writes_props.is_empty())
                && !entry.prop_methods.iter().any(|pm| pm.method == method_name)
            {
                entry.prop_methods.push(ClassPropMethodEntry {
                    method: method_name.to_string(),
                    parameters: target.signature.parameters.clone(),
                    reads_props: target.reads_props.clone(),
                    writes_props: target.writes_props.clone(),
                });
            }

            self.short_name_map.entry(short).or_insert_with(|| class_name.to_string());

            for iface in &target.signature.implements {
                let list = self.interface_impls.entry(iface.clone()).or_default();
                if !list.contains(&class_name.to_string()) {
                    list.push(class_name.to_string());
                }
                let short_iface = short_name_of(iface).to_string();
                let short_list = self.interface_impls.entry(short_iface).or_default();
                if !short_list.contains(&class_name.to_string()) {
                    short_list.push(class_name.to_string());
                }
            }
        }
    }

    pub fn index_source_metadata(&mut self, source_file: &str, content: &str, is_php: bool) {
        self.index_source_metadata_with_dir(None, source_file, content, is_php);
    }

    pub fn index_source_metadata_with_dir(
        &mut self,
        project_dir: Option<&std::path::Path>,
        source_file: &str,
        content: &str,
        is_php: bool,
    ) {
        let profile = if is_php {
            crate::language::LanguageProfile::php()
        } else {
            crate::language::LanguageProfile::typescript()
        };
        self.index_source_metadata_for_profile(project_dir, source_file, content, &profile);
    }

    /// Harvest non-secret defaults from `example.env`/`.env.example` templates and `config/*.php`
    /// (`define('NAME', ...)`), never reading live `.env` secrets.
    pub fn index_bootstrap_files(&mut self, project_dir: &std::path::Path) {
        let env_templates = [
            "example.env",
            ".env.example",
            ".env.sample",
            ".env.dist",
            ".env.test",
        ];
        for rel in &env_templates {
            let p = project_dir.join(rel);
            if let Ok(content) = std::fs::read_to_string(&p) {
                if content.trim_start().starts_with("<?php") {
                    self.harvest_php_defines(&content, Some(project_dir));
                } else {
                    self.harvest_dotenv_template(&content);
                }
            }
        }

        let mut php_cfg_files: Vec<std::path::PathBuf> = Vec::new();
        for dir_rel in ["app/bootstrap", "bootstrap", "app/config", "config"] {
            let cfg_dir = project_dir.join(dir_rel);
            if let Ok(entries) = std::fs::read_dir(&cfg_dir) {
                let mut paths: Vec<std::path::PathBuf> = entries
                    .filter_map(|e| e.ok().map(|x| x.path()))
                    .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("php"))
                    .collect();
                paths.sort();
                php_cfg_files.extend(paths);
            }
        }
        for p in php_cfg_files.into_iter().take(20) {
            if let Ok(content) = std::fs::read_to_string(&p) {
                self.harvest_php_defines(&content, Some(project_dir));
            }
        }
    }

    pub fn inherited_constants_for(&self, class_name: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut visited = std::collections::BTreeSet::new();
        let mut cur = Some(class_name.to_string());
        for _ in 0..6 {
            let Some(cls) = cur else {
                break;
            };
            if cls.is_empty() || !visited.insert(cls.clone()) {
                break;
            }
            let short = short_name_of(&cls).to_string();
            for key in [&cls, &short] {
                if let Some(list) = self.class_constants.get(key.as_str()) {
                    for c in list {
                        if !out.contains(c) {
                            out.push(c.clone());
                        }
                    }
                }
            }
            cur = self
                .class_extends
                .get(&cls)
                .or_else(|| self.class_extends.get(&short))
                .cloned();
        }
        out
    }

    fn harvest_dotenv_template(&mut self, content: &str) {
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line).trim();
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                continue;
            }
            let val = v.trim();
            let unquoted = if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
                || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
            {
                &val[1..val.len() - 1]
            } else {
                val.split('#').next().unwrap_or(val).trim()
            };
            self.env_defaults
                .entry(key.to_string())
                .or_insert_with(|| unquoted.to_string());
        }
    }

    fn harvest_php_defines(&mut self, content: &str, project_dir: Option<&std::path::Path>) {
        let def_re = Regex::new(r#"(?i)\bdefine\s*\(\s*['"]([A-Z][A-Z0-9_]{1,64})['"]\s*,"#).unwrap();
        for cap in def_re.captures_iter(content) {
            let name = cap[1].to_string();
            let expr_start = cap.get(0).unwrap().end();
            if let Some(expr) = extract_until_closing_paren(&content[expr_start..]) {
                if let Some(val) = parse_php_define_expr(
                    expr.trim(),
                    &self.constant_defaults,
                    project_dir,
                    &name,
                    content,
                ) {
                    self.constant_defaults.entry(name).or_insert(val);
                }
            }
        }
    }

    pub fn index_source_metadata_for_profile(
        &mut self,
        project_dir: Option<&std::path::Path>,
        source_file: &str,
        content: &str,
        profile: &crate::language::LanguageProfile,
    ) {
        match profile.id {
            crate::language::LangId::Php => {
                self.index_php_interfaces(content);
                self.index_php_enums(content);
                self.index_php_lookup_tables(project_dir, source_file, content);
            }
            crate::language::LangId::TypeScript | crate::language::LangId::JavaScript => {
                self.index_ts_constants_and_interfaces(content);
                self.index_ts_enums_and_literals(content);
                self.index_ts_lookup_tables(source_file, content);
            }
            crate::language::LangId::Custom(_) => {}
        }
    }

    pub fn ingest_external_metadata(
        &mut self,
        source_file: &str,
        profile: &crate::language::LanguageProfile,
        meta: &crate::proto::IndexedMetadata,
    ) {
        let is_php_enum = profile.enum_style == crate::language::EnumStyle::PhpBackedOrUnit;
        for (enum_name, raw_cases) in &meta.enums {
            let short = short_name_of(enum_name);
            let mut cases = Vec::new();
            for val in raw_cases {
                let is_str = val.is_string();
                let is_num = val.is_number();
                if is_str || is_num {
                    cases.push(EnumCaseEntry {
                        case_name: val.as_str().map(|s| s.to_string()).unwrap_or_else(|| val.to_string()),
                        value: Some(val.clone()),
                        is_php_enum,
                    });
                }
            }
            if !cases.is_empty() {
                self.enum_cases.insert(enum_name.clone(), cases.clone());
                if short != enum_name {
                    self.enum_cases.entry(short.to_string()).or_insert(cases);
                }
            }
        }
        for (iface, methods) in &meta.interface_methods {
            let entry = self.interface_methods.entry(iface.clone()).or_default();
            for (m_name, ret_ty) in methods {
                entry.insert(m_name.clone(), ret_ty.clone());
            }
            let short = short_name_of(iface);
            if short != iface {
                let s_entry = self.interface_methods.entry(short.to_string()).or_default();
                for (m_name, ret_ty) in methods {
                    s_entry.entry(m_name.clone()).or_insert_with(|| ret_ty.clone());
                }
            }
        }
        for (k, v) in &meta.string_constants {
            self.string_constants.insert(k.clone(), v.clone());
        }
        for (child, parent) in &meta.class_extends {
            self.class_extends.insert(child.clone(), parent.clone());
        }
        for (alias, vals) in &meta.literal_type_aliases {
            if !vals.is_empty() {
                self.literal_type_aliases.insert(alias.clone(), vals.clone());
            }
        }
        for (tbl, keys) in &meta.lookup_table_keys {
            if keys.is_empty() {
                continue;
            }
            let global_entry = self.lookup_table_keys.entry(tbl.clone()).or_default();
            for k in keys {
                if !global_entry.contains(k) {
                    global_entry.push(k.clone());
                }
            }
            if !source_file.is_empty() {
                let scoped_entry = self
                    .scoped_lookup_table_keys
                    .entry((source_file.to_string(), tbl.clone()))
                    .or_default();
                for k in keys {
                    if !scoped_entry.contains(k) {
                        scoped_entry.push(k.clone());
                    }
                }
            }
        }
    }

    fn record_method_constraints(&mut self, key: &str, params: &[Vec<String>]) {
        let entry = self
            .method_param_constraints
            .entry(key.to_string())
            .or_insert_with(|| vec![Vec::new(); params.len()]);
        if entry.len() < params.len() {
            entry.resize(params.len(), Vec::new());
        }
        for (idx, c_list) in params.iter().enumerate() {
            for c in c_list {
                if !entry[idx].contains(c) {
                    entry[idx].push(c.clone());
                }
            }
        }
    }

    pub fn resolve_dynamic_constraints(&self, constraints: &[String], depth: usize) -> Vec<String> {
        self.resolve_dynamic_constraints_for_file("", constraints, depth)
    }

    pub fn lookup_keys_for_file(&self, source_file: &str, table: &str) -> Option<&[String]> {
        let norm_file = source_file.replace('\\', "/");
        if !norm_file.is_empty() {
            if let Some(keys) = self.scoped_lookup_table_keys.get(&(norm_file, table.to_string())) {
                return Some(keys.as_slice());
            }
        }
        self.lookup_table_keys.get(table).map(|v| v.as_slice())
    }

    pub fn resolve_dynamic_constraints_for_file(
        &self,
        source_file: &str,
        constraints: &[String],
        depth: usize,
    ) -> Vec<String> {
        let mut out = Vec::new();
        for c in constraints {
            if !c.starts_with("lookup_key:") && !c.starts_with("forward:") && !out.contains(c) {
                out.push(c.clone());
            }
        }
        if depth > 3 {
            return out;
        }
        for c in constraints {
            if let Some(table) = c.strip_prefix("lookup_key:") {
                if let Some(keys) = self.lookup_keys_for_file(source_file, table) {
                    if let Some(first) = keys.first() {
                        let v = format!("valid:{}", first);
                        if !out.contains(&v) {
                            out.push(v);
                        }
                    }
                    for k in keys.iter().take(3) {
                        let eq = format!("eq:{}", k);
                        if !out.contains(&eq) {
                            out.push(eq);
                        }
                    }
                }
            } else if let Some(rest) = c.strip_prefix("forward:") {
                if let Some((callee, idx_str)) = rest.rsplit_once(':') {
                    if let Ok(arg_idx) = idx_str.parse::<usize>() {
                        if let Some(callee_params) = self.method_param_constraints.get(callee) {
                            if let Some(target_c) = callee_params.get(arg_idx) {
                                let resolved =
                                    self.resolve_dynamic_constraints_for_file(source_file, target_c, depth + 1);
                                for rc in resolved {
                                    if !rc.starts_with("forward:")
                                        && !rc.starts_with("lookup_key:")
                                        && rc != "variadic"
                                        && !out.contains(&rc)
                                    {
                                        out.push(rc);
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

    fn index_php_lookup_tables(
        &mut self,
        project_dir: Option<&std::path::Path>,
        source_file: &str,
        content: &str,
    ) {
        let key_re = Regex::new(r#"['"]([A-Za-z0-9_./:-]{1,32})['"]\s*=>"#).unwrap();

        // 1. Inline array constants / properties: const FOO = ['KEY' => ...] or $foo = ['KEY' => ...]
        let arr_decl_re = Regex::new(
            r"(?m)(?:const\s+([A-Za-z0-9_]+)|\$([A-Za-z0-9_]+))\s*=\s*\[([^\]]{4,4000})\]"
        ).unwrap();
        for cap in arr_decl_re.captures_iter(content) {
            let name = cap
                .get(1)
                .or_else(|| cap.get(2))
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            let body = &cap[3];
            let mut keys = Vec::new();
            for k_cap in key_re.captures_iter(body) {
                let k = k_cap[1].to_string();
                if !keys.contains(&k) {
                    keys.push(k);
                    if keys.len() >= 4 {
                        break;
                    }
                }
            }
            if !name.is_empty() && !keys.is_empty() {
                self.scoped_lookup_table_keys
                    .insert((source_file.replace('\\', "/"), name.clone()), keys.clone());
                self.lookup_table_keys.insert(name, keys);
            }
        }

        // 2. External required data arrays: `$var = require __DIR__ . '/path.php';`
        if let Some(root_dir) = project_dir {
            let req_re = Regex::new(
                r#"\$([A-Za-z0-9_]+)\s*=\s*require(?:_once)?\s+__DIR__\s*\.\s*['"]([^'"]+\.php)['"]"#
            ).unwrap();
            for cap in req_re.captures_iter(content) {
                let var_name = cap[1].to_string();
                let rel_req = cap[2].trim_start_matches('/');
                let base_dir = root_dir
                    .join(source_file)
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| root_dir.to_path_buf());
                let req_path = base_dir.join(rel_req);
                if let Ok(req_content) = std::fs::read_to_string(&req_path) {
                    let mut keys = Vec::new();
                    for k_cap in key_re.captures_iter(&req_content) {
                        let k = k_cap[1].to_string();
                        if !keys.contains(&k) {
                            keys.push(k);
                            if keys.len() >= 4 {
                                break;
                            }
                        }
                    }
                    if !keys.is_empty() {
                        self.scoped_lookup_table_keys
                            .insert((source_file.replace('\\', "/"), var_name.clone()), keys.clone());
                        self.lookup_table_keys.insert(var_name.clone(), keys.clone());
                        // Also check if `$this->prop = $varName;` assigns it to a property
                        let assign_re = Regex::new(&format!(
                            r"\$this->([A-Za-z0-9_]+)\s*=\s*\${}\b",
                            regex::escape(&var_name)
                        ))
                        .unwrap();
                        for a_cap in assign_re.captures_iter(content) {
                            let prop_name = a_cap[1].to_string();
                            self.scoped_lookup_table_keys
                                .insert((source_file.replace('\\', "/"), prop_name.clone()), keys.clone());
                            self.lookup_table_keys.insert(prop_name, keys.clone());
                        }
                    }
                }
            }
        }
    }

    fn index_ts_lookup_tables(&mut self, source_file: &str, content: &str) {
        let norm_file = source_file.replace('\\', "/");
        let obj_re = Regex::new(
            r"(?m)^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z0-9_]+)(?:\s*:[^=]+)?\s*=\s*\{"
        ).unwrap();
        let key_re = Regex::new(r#"(?m)^\s*(?:['"]([A-Za-z0-9_./:-]{1,32})['"]|([A-Za-z_][A-Za-z0-9_]{0,31}))\s*:"#).unwrap();
        for cap in obj_re.captures_iter(content) {
            let name = cap[1].to_string();
            let start = cap.get(0).unwrap().end() - 1;
            if let Some(block) = extract_braced_block(&content[start..]) {
                let mut keys = Vec::new();
                for k_cap in key_re.captures_iter(&block) {
                    if let Some(k) = k_cap.get(1).or_else(|| k_cap.get(2)) {
                        let ks = k.as_str().to_string();
                        if !keys.contains(&ks) {
                            keys.push(ks);
                            if keys.len() >= 4 {
                                break;
                            }
                        }
                    }
                }
                if !keys.is_empty() {
                    self.scoped_lookup_table_keys
                        .insert((norm_file.clone(), name.clone()), keys.clone());
                    self.lookup_table_keys.insert(name, keys);
                }
            }
        }

        // Map/Set literals: const TBL = new Map([['k1', v1], ...]) or new Set(['k1', 'k2'])
        let map_re = Regex::new(
            r"(?m)^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z0-9_]+)(?:\s*:[^=]+)?\s*=\s*new\s+(Map|Set)(?:<[^>]+>)?\s*\(\s*\["
        ).unwrap();
        let set_item_re = Regex::new(r#"['"]([A-Za-z0-9_./:-]{1,32})['"]"#).unwrap();
        let map_entry_re = Regex::new(r#"\[\s*['"]([A-Za-z0-9_./:-]{1,32})['"]\s*,"#).unwrap();
        for cap in map_re.captures_iter(content) {
            let name = cap[1].to_string();
            let kind = &cap[2];
            let bracket_pos = cap.get(0).unwrap().end() - 1;
            if let Some(body) = extract_bracketed_block(&content[bracket_pos..]) {
                let mut keys = Vec::new();
                let item_re = if kind == "Map" { &map_entry_re } else { &set_item_re };
                for k_cap in item_re.captures_iter(&body) {
                    let ks = k_cap[1].to_string();
                    if !keys.contains(&ks) {
                        keys.push(ks);
                        if keys.len() >= 4 {
                            break;
                        }
                    }
                }
                if !keys.is_empty() {
                    self.scoped_lookup_table_keys
                        .insert((norm_file.clone(), name.clone()), keys.clone());
                    self.lookup_table_keys.insert(name, keys);
                }
            }
        }
    }

    fn index_php_enums(&mut self, content: &str) {
        let ns_re = Regex::new(r"namespace\s+([^;{\s]+);").unwrap();
        let namespace = ns_re
            .captures(content)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_default();

        let enum_re = Regex::new(
            r"(?m)^\s*enum\s+([A-Za-z0-9_]+)(?:\s*:\s*(?:string|int))?(?:\s+implements\s+[^{]+)?\s*\{"
        ).unwrap();
        let case_re = Regex::new(
            r#"(?m)^\s*case\s+([A-Za-z0-9_]+)(?:\s*=\s*(?:'([^']*)'|"([^"]*)"|(-?\d+)))?\s*;"#
        ).unwrap();

        for cap in enum_re.captures_iter(content) {
            let short = cap[1].to_string();
            let full = if namespace.is_empty() {
                short.clone()
            } else {
                format!("{}\\{}", namespace, short)
            };
            let start = cap.get(0).unwrap().end() - 1;
            let body = extract_braced_block(&content[start..]).unwrap_or_default();

            let mut entries = Vec::new();
            for c_cap in case_re.captures_iter(&body) {
                let case_name = c_cap[1].to_string();
                let value = if let Some(s) = c_cap.get(2).or_else(|| c_cap.get(3)) {
                    Some(serde_json::json!(s.as_str()))
                } else if let Some(n) = c_cap.get(4) {
                    n.as_str().parse::<i64>().ok().map(|v| serde_json::json!(v))
                } else {
                    None
                };
                entries.push(EnumCaseEntry {
                    case_name,
                    value,
                    is_php_enum: true,
                });
                if entries.len() >= 6 {
                    break;
                }
            }
            if !entries.is_empty() {
                self.enum_cases.insert(full, entries);
            }
        }
    }

    fn index_ts_enums_and_literals(&mut self, content: &str) {
        let enum_re = Regex::new(
            r"(?m)^\s*(?:export\s+)?(?:const\s+)?enum\s+([A-Za-z0-9_]+)\s*\{"
        ).unwrap();
        let member_re = Regex::new(
            r#"^\s*([A-Za-z0-9_]+)(?:\s*=\s*(?:'([^']*)'|"([^"]*)"|(-?\d+)))?\s*$"#
        ).unwrap();

        for cap in enum_re.captures_iter(content) {
            let enum_name = cap[1].to_string();
            let start = cap.get(0).unwrap().end() - 1;
            let body = extract_braced_block(&content[start..]).unwrap_or_default();

            let mut entries = Vec::new();
            let mut next_num: i64 = 0;
            for raw_member in body.split([',', '\n']) {
                let cleaned = raw_member.split("//").next().unwrap_or("").trim();
                if cleaned.is_empty() {
                    continue;
                }
                if let Some(m_cap) = member_re.captures(cleaned) {
                    let case_name = m_cap[1].to_string();
                    let value = if let Some(s) = m_cap.get(2).or_else(|| m_cap.get(3)) {
                        serde_json::json!(s.as_str())
                    } else if let Some(n) = m_cap.get(4) {
                        let parsed = n.as_str().parse::<i64>().unwrap_or(next_num);
                        next_num = parsed + 1;
                        serde_json::json!(parsed)
                    } else {
                        let v = serde_json::json!(next_num);
                        next_num += 1;
                        v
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
            }
            if !entries.is_empty() {
                self.enum_cases.insert(enum_name, entries);
            }
        }

        // `as const` objects: export const ROLES = { ADMIN: 'admin', USER: 'user' } as const
        let as_const_re = Regex::new(
            r"(?m)^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z0-9_]+)\s*=\s*\{"
        ).unwrap();
        let kv_re = Regex::new(
            r#"(?m)(?:['"]([A-Za-z0-9_./:-]{1,32})['"]|([A-Za-z_][A-Za-z0-9_]{0,31}))\s*:\s*(?:'([^']*)'|"([^"]*)"|(-?\d+))"#
        ).unwrap();
        for cap in as_const_re.captures_iter(content) {
            let name = cap[1].to_string();
            let start = cap.get(0).unwrap().end() - 1;
            if let Some(block) = extract_braced_block(&content[start..]) {
                let after_block = content.get(start + block.len() + 2..).unwrap_or("").trim_start();
                if after_block.starts_with("as const") {
                    let mut keys = Vec::new();
                    let mut vals = Vec::new();
                    for kv_cap in kv_re.captures_iter(&block) {
                        if let Some(k) = kv_cap.get(1).or_else(|| kv_cap.get(2)) {
                            keys.push(serde_json::json!(k.as_str()));
                        }
                        if let Some(s) = kv_cap.get(3).or_else(|| kv_cap.get(4)) {
                            let v = serde_json::json!(s.as_str());
                            if !vals.contains(&v) {
                                vals.push(v);
                            }
                        } else if let Some(n) = kv_cap.get(5) {
                            if let Ok(num) = n.as_str().parse::<i64>() {
                                let v = serde_json::json!(num);
                                if !vals.contains(&v) {
                                    vals.push(v);
                                }
                            }
                        }
                        if keys.len() >= 6 && vals.len() >= 6 {
                            break;
                        }
                    }
                    keys.truncate(6);
                    vals.truncate(6);
                    if vals.len() >= 2 {
                        self.const_object_values.insert(name.clone(), vals);
                    }
                    if keys.len() >= 2 {
                        self.const_object_keys.insert(name, keys);
                    }
                }
            }
        }

        // Type aliases: literal unions, `as const` value/key unions, and discriminated tagged unions
        let type_decl_re = Regex::new(r"(?m)^\s*(?:export\s+)?type\s+([A-Za-z0-9_]+)\s*=").unwrap();
        let typeof_val_re = Regex::new(
            r"^\(?\s*typeof\s+([A-Za-z0-9_]+)\s*\)?\[\s*keyof\s+typeof\s+([A-Za-z0-9_]+)\s*\]$"
        ).unwrap();
        let keyof_re = Regex::new(r"^keyof\s+typeof\s+([A-Za-z0-9_]+)$").unwrap();
        for cap in type_decl_re.captures_iter(content) {
            let alias_name = cap[1].to_string();
            let after_eq = &content[cap.get(0).unwrap().end()..];
            let Some(rhs_raw) = extract_ts_type_alias_rhs(after_eq) else {
                continue;
            };
            let rhs = rhs_raw.trim();

            if let Some(tv_cap) = typeof_val_re.captures(rhs) {
                let obj_name = tv_cap[1].to_string();
                if obj_name == tv_cap[2].trim() {
                    self.const_union_refs.insert(alias_name.clone(), (obj_name.clone(), false));
                    if let Some(vals) = self.const_object_values.get(&obj_name) {
                        self.literal_type_aliases.insert(alias_name, vals.clone());
                    }
                }
                continue;
            }
            if let Some(ko_cap) = keyof_re.captures(rhs) {
                let obj_name = ko_cap[1].to_string();
                self.const_union_refs.insert(alias_name.clone(), (obj_name.clone(), true));
                if let Some(keys) = self.const_object_keys.get(&obj_name) {
                    self.literal_type_aliases.insert(alias_name, keys.clone());
                }
                continue;
            }

            if rhs.contains('{') && !rhs.contains("=>") {
                if let Some(arms) = parse_discriminated_union_arms(rhs) {
                    self.discriminated_unions.insert(alias_name, arms);
                }
                continue;
            }
            if rhs.contains('{') || rhs.contains("=>") {
                continue;
            }
            let mut vals = Vec::new();
            let mut all_literals = true;
            for raw_part in rhs.split('|') {
                let p = raw_part.trim();
                if p.is_empty() {
                    continue;
                }
                if (p.starts_with('\'') && p.ends_with('\'') && p.len() >= 2)
                    || (p.starts_with('"') && p.ends_with('"') && p.len() >= 2)
                {
                    vals.push(serde_json::json!(&p[1..p.len() - 1]));
                } else if let Ok(n) = p.parse::<i64>() {
                    vals.push(serde_json::json!(n));
                } else {
                    all_literals = false;
                    break;
                }
            }
            if all_literals && vals.len() >= 2 {
                vals.truncate(6);
                self.literal_type_aliases.insert(alias_name, vals);
            }
        }
    }

    fn index_php_interfaces(&mut self, content: &str) {
        let ns_re = Regex::new(r"namespace\s+([^;{\s]+);").unwrap();
        let namespace = ns_re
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
                .unwrap_or_else(|| short_name_of(&fqcn).to_string());
            use_map.insert(alias, fqcn);
        }

        let iface_re = Regex::new(r"(?m)^\s*interface\s+([A-Za-z0-9_]+)[^{]*\{").unwrap();
        for cap in iface_re.captures_iter(content) {
            let iface_short = cap[1].to_string();
            let full_iface = if namespace.is_empty() {
                iface_short.clone()
            } else {
                format!("{}\\{}", namespace, iface_short)
            };
            let start = cap.get(0).unwrap().end() - 1;
            let body = extract_braced_block(&content[start..]).unwrap_or_default();

            let method_re = Regex::new(
                r"(?m)public\s+function\s+([A-Za-z0-9_]+)\s*\([^)]*\)\s*(?::\s*([?A-Za-z0-9_\\|&]+))?"
            ).unwrap();

            let mut methods = BTreeMap::new();
            for m_cap in method_re.captures_iter(&body) {
                let m_name = m_cap[1].to_string();
                let m_start = m_cap.get(0).unwrap().start();
                let docblock = extract_preceding_docblock(&body[..m_start]);

                let native_rt = m_cap.get(2).map(|m| m.as_str().trim().to_string());
                let doc_rt = docblock.as_deref().and_then(extract_phpdoc_return);

                let chosen = match (native_rt.as_deref(), doc_rt) {
                    (Some("array") | Some("iterable") | None, Some(d)) => d,
                    (Some(n), _) => n.to_string(),
                    (None, None) => continue,
                };
                let resolved = resolve_php_type_str(&chosen, &namespace, &use_map);
                methods.insert(m_name, resolved);
            }

            if !methods.is_empty() {
                self.interface_methods.insert(full_iface, methods.clone());
                self.interface_methods.entry(iface_short).or_insert(methods);
            }
        }

        let ext_re = Regex::new(
            r"(?m)^\s*(?:final\s+|readonly\s+|abstract\s+)*class\s+([A-Za-z0-9_]+)\s+extends\s+([A-Za-z0-9_\\]+)"
        ).unwrap();
        for cap in ext_re.captures_iter(content) {
            let sub_short = cap[1].to_string();
            let sub_full = if namespace.is_empty() {
                sub_short.clone()
            } else {
                format!("{}\\{}", namespace, sub_short)
            };
            let sup_full = resolve_php_type_str(cap[2].trim(), &namespace, &use_map);
            self.class_extends.insert(sub_full, sup_full.clone());
            self.class_extends.entry(sub_short).or_insert(sup_full);
        }
    }

    fn index_ts_constants_and_interfaces(&mut self, content: &str) {
        // export const FOO = 'bar';
        let const_re = Regex::new(
            r#"(?m)^\s*export\s+const\s+([A-Z0-9_]+)\s*(?::[^=]+)?=\s*['"]([^'"]+)['"]"#
        ).unwrap();
        for cap in const_re.captures_iter(content) {
            self.string_constants.insert(cap[1].to_string(), cap[2].to_string());
        }

        // export const OBJ = { KEY: 'val', ... }
        let obj_re = Regex::new(r"(?m)^\s*export\s+const\s+([A-Z0-9_]+)\s*=\s*\{").unwrap();
        for cap in obj_re.captures_iter(content) {
            let obj_name = &cap[1];
            let start = cap.get(0).unwrap().end() - 1;
            if let Some(block) = extract_braced_block(&content[start..]) {
                let field_re = Regex::new(r#"([A-Z0-9_]+)\s*:\s*['"]([^'"]+)['"]"#).unwrap();
                for f_cap in field_re.captures_iter(&block) {
                    self.string_constants.insert(
                        format!("{}.{}", obj_name, &f_cap[1]),
                        f_cap[2].to_string(),
                    );
                }
            }
        }

        // export interface Foo { bar(...): Baz; }
        let iface_re = Regex::new(r"(?m)^\s*export\s+interface\s+([A-Za-z0-9_]+)[^{]*\{").unwrap();
        for cap in iface_re.captures_iter(content) {
            let iface_name = cap[1].to_string();
            let start = cap.get(0).unwrap().end() - 1;
            let body = extract_braced_block(&content[start..]).unwrap_or_default();
            let method_re = Regex::new(r"(?m)^\s*([A-Za-z0-9_]+)\s*\([^)]*\)\s*:\s*([^;\n{]+)").unwrap();
            let mut methods = BTreeMap::new();
            for m_cap in method_re.captures_iter(&body) {
                methods.insert(m_cap[1].to_string(), m_cap[2].trim().to_string());
            }
            if !methods.is_empty() {
                self.interface_methods.insert(iface_name, methods);
            }
        }

        let ext_re = Regex::new(
            r"(?m)^\s*(?:export\s+)?(?:abstract\s+)?class\s+([A-Za-z0-9_]+)(?:<[^>]+>)?\s+extends\s+([A-Za-z0-9_.]+)"
        ).unwrap();
        for cap in ext_re.captures_iter(content) {
            self.class_extends.insert(cap[1].to_string(), cap[2].to_string());
        }
    }

    pub fn resolve_enum(&self, type_name: &str) -> Option<(String, &[EnumCaseEntry])> {
        let clean = clean_type_token(type_name);
        if let Some(cases) = self.enum_cases.get(clean) {
            return Some((clean.to_string(), cases.as_slice()));
        }
        let short = short_name_of(clean);
        for (fqcn, cases) in &self.enum_cases {
            if short_name_of(fqcn) == short {
                return Some((fqcn.clone(), cases.as_slice()));
            }
        }
        None
    }

    pub fn resolve_literal_alias(&self, type_name: &str) -> Option<&[serde_json::Value]> {
        let clean = clean_type_token(type_name);
        if let Some(vals) = self.literal_type_aliases.get(clean) {
            return Some(vals.as_slice());
        }
        if let Some((obj_name, is_keyof)) = self.const_union_refs.get(clean) {
            let map = if *is_keyof {
                &self.const_object_keys
            } else {
                &self.const_object_values
            };
            if let Some(vals) = map.get(obj_name) {
                return Some(vals.as_slice());
            }
        }
        None
    }

    pub fn resolve_discriminated_union(&self, type_name: &str) -> Option<&[serde_json::Map<String, serde_json::Value>]> {
        let clean = clean_type_token(type_name);
        self.discriminated_unions.get(clean).map(|v| v.as_slice())
    }

    pub fn collect_inherited_prop_methods(&self, class_name: &str) -> Vec<ClassPropMethodEntry> {
        let mut out: Vec<ClassPropMethodEntry> = Vec::new();
        let mut seen_methods = std::collections::HashSet::new();
        let mut visited_classes = std::collections::HashSet::new();
        let mut cur = Some(clean_type_token(class_name).to_string());
        let mut depth = 0usize;

        while let Some(cname) = cur {
            if depth >= 5 || !visited_classes.insert(cname.clone()) {
                break;
            }
            if let Some(cls) = self.resolve_class(&cname) {
                for pm in &cls.prop_methods {
                    if seen_methods.insert(pm.method.clone()) {
                        out.push(pm.clone());
                    }
                }
            }
            let next = self
                .class_extends
                .get(&cname)
                .or_else(|| self.class_extends.get(short_name_of(&cname)))
                .cloned();
            cur = next;
            depth += 1;
        }
        out
    }

    pub fn resolve_class(&self, type_name: &str) -> Option<&ClassIndexEntry> {
        let clean = clean_type_token(type_name);
        if let Some(entry) = self.classes.get(clean) {
            return Some(entry);
        }
        let short = short_name_of(clean);
        if let Some(full) = self.short_name_map.get(short) {
            return self.classes.get(full);
        }
        None
    }

    pub fn resolve_implementer(&self, iface_name: &str) -> Option<&ClassIndexEntry> {
        let clean = clean_type_token(iface_name);
        if let Some(impls) = self.interface_impls.get(clean) {
            if let Some(entry) = impls.iter().filter_map(|c| self.classes.get(c)).find(|e| !e.is_abstract) {
                return Some(entry);
            }
            for cls in impls {
                if let Some(entry) = self.classes.get(cls) {
                    return Some(entry);
                }
            }
        }
        let short = short_name_of(clean);
        if let Some(impls) = self.interface_impls.get(short) {
            if let Some(entry) = impls.iter().filter_map(|c| self.classes.get(c)).find(|e| !e.is_abstract) {
                return Some(entry);
            }
            for cls in impls {
                if let Some(entry) = self.classes.get(cls) {
                    return Some(entry);
                }
            }
        }
        None
    }

    /// Resolve a non-abstract concrete subclass of `class_name` (from `interface_impls`,
    /// `implements`, or `class_extends`). Prefers classes with a public constructor or static factory.
    pub fn resolve_concrete_subclass(&self, class_name: &str) -> Option<&ClassIndexEntry> {
        let clean = clean_type_token(class_name);
        let short = short_name_of(clean);
        let mut candidates: Vec<&ClassIndexEntry> = Vec::new();

        for key in [clean, short] {
            if let Some(impls) = self.interface_impls.get(key) {
                for cls in impls {
                    if let Some(entry) = self.classes.get(cls) {
                        if !entry.is_abstract && entry.name != clean && !candidates.iter().any(|c| c.name == entry.name) {
                            candidates.push(entry);
                        }
                    }
                }
            }
        }

        for entry in self.classes.values() {
            if entry.is_abstract || entry.name == clean {
                continue;
            }
            let matches_implements = entry.implements.iter().any(|imp| {
                let ic = clean_type_token(imp);
                ic == clean || short_name_of(ic) == short
            });
            let matches_extends = self
                .class_extends
                .get(&entry.name)
                .or_else(|| self.class_extends.get(&entry.short_name))
                .map(|sup| {
                    let sc = clean_type_token(sup);
                    sc == clean || short_name_of(sc) == short
                })
                .unwrap_or(false);
            if (matches_implements || matches_extends) && !candidates.iter().any(|c| c.name == entry.name) {
                candidates.push(entry);
            }
        }

        candidates
            .iter()
            .copied()
            .find(|e| !e.private_constructor || !e.static_factories.is_empty())
            .or_else(|| candidates.into_iter().next())
    }

    pub fn resolve_method_return_type(&self, type_name: &str, method: &str) -> Option<&str> {
        let clean = clean_type_token(type_name);
        if let Some(methods) = self.interface_methods.get(clean) {
            if let Some(rt) = methods.get(method) {
                return Some(rt.as_str());
            }
        }
        let short = short_name_of(clean);
        if let Some(methods) = self.interface_methods.get(short) {
            if let Some(rt) = methods.get(method) {
                return Some(rt.as_str());
            }
        }
        if let Some(cls) = self.resolve_class(clean) {
            if let Some(rt) = cls.method_return_types.get(method) {
                return Some(rt.as_str());
            }
        }
        None
    }

    pub fn resolve_constant(&self, key: &str) -> String {
        let trimmed = key.trim();
        if (trimmed.starts_with('\'') && trimmed.ends_with('\''))
            || (trimmed.starts_with('"') && trimmed.ends_with('"'))
        {
            return trimmed[1..trimmed.len() - 1].to_string();
        }
        if let Some(val) = self.string_constants.get(trimmed) {
            return val.clone();
        }
        trimmed.to_string()
    }
}

pub(crate) fn split_class_method(target_id: &str) -> Option<(&str, &str)> {
    if let Some(idx) = target_id.rfind("::") {
        Some((&target_id[..idx], &target_id[idx + 2..]))
    } else if let Some(idx) = target_id.rfind('.') {
        Some((&target_id[..idx], &target_id[idx + 1..]))
    } else {
        None
    }
}

fn short_name_of(name: &str) -> &str {
    name.rsplit('\\')
        .next()
        .unwrap_or(name)
        .rsplit('.')
        .next()
        .unwrap_or(name)
}

fn clean_type_token(type_name: &str) -> &str {
    type_name
        .trim()
        .trim_start_matches('?')
        .trim_start_matches('\\')
}

fn is_mutator_method_name(method: &str) -> bool {
    let m = method.to_lowercase();
    m.starts_with("add")
        || m.starts_with("set")
        || m.starts_with("register")
        || m.starts_with("push")
        || m.starts_with("insert")
        || m.starts_with("enable")
        || m.starts_with("useglobal")
        || m.starts_with("with")
        || m.starts_with("prepend")
        || m.ends_with("prefix")
        || m == "name"
        || m == "host"
        || m == "hosts"
        || m == "defaults"
        || m == "middleware"
        || m == "routes"
        || m == "action"
}

fn consumer_method_rank(method: &str) -> usize {
    const PRIORITY: &[&str] = &[
        "safeParse", "parse", "validate", "expand", "match", "compile", "format", "render",
        "build", "execute", "run", "handle", "resolve", "toString", "toArray", "getValue",
        "isValid", "check", "verify", "test", "apply", "transform", "encode", "decode",
        "toISO", "toMillis", "toFormat", "plus", "minus", "equals",
    ];
    PRIORITY.iter().position(|p| *p == method).unwrap_or(PRIORITY.len())
}

fn extract_bracketed_block(source: &str) -> Option<String> {
    let mut depth = 0usize;
    let mut started = false;
    let mut start_idx = 0usize;
    for (i, c) in source.char_indices() {
        if c == '[' {
            if !started {
                started = true;
                start_idx = i;
            }
            depth += 1;
        } else if c == ']' && started {
            depth -= 1;
            if depth == 0 {
                return Some(source[start_idx + 1..i].to_string());
            }
        }
    }
    None
}

fn extract_braced_block(source: &str) -> Option<String> {
    let mut depth = 0usize;
    let mut started = false;
    let mut start_idx = 0usize;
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

fn extract_preceding_docblock(before: &str) -> Option<String> {
    let trimmed = before.trim_end();
    if !trimmed.ends_with("*/") {
        return None;
    }
    let start = trimmed.rfind("/**")?;
    Some(trimmed[start..].to_string())
}

fn extract_phpdoc_return(doc: &str) -> Option<String> {
    let re = Regex::new(r"@(?:psalm-)?return\s+([^\s*]+)").ok()?;
    for cap in re.captures_iter(doc) {
        let ty = cap[1].trim();
        if !ty.is_empty() && ty != "mixed" {
            return Some(ty.to_string());
        }
    }
    None
}

fn resolve_php_type_str(raw: &str, namespace: &str, use_map: &HashMap<String, String>) -> String {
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
            } else if !base.contains('\\') && !namespace.is_empty() {
                format!("{}\\{}", namespace, base)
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

/// Synthesize a counter-example string that is guaranteed NOT to match `raw_pattern` (when possible).
pub fn invalid_sample_from_regex(raw_pattern: &str) -> Option<String> {
    let trimmed = raw_pattern.trim().trim_matches('\'').trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }

    let (body, flags) = unwrap_regex_delimiters(trimmed);
    let extended = flags.contains('x') || (body.contains('\n') && body.contains('#'));
    let cleaned = if extended {
        strip_extended_regex_whitespace_and_comments(body)
    } else {
        body.to_string()
    };

    let compiled_str = if flags.contains('i') {
        format!("(?i){}", cleaned)
    } else {
        cleaned
    };

    let static_candidates = ["!!!INVALID!!!", "___", "0", ""];
    match Regex::new(&compiled_str) {
        Ok(re) => {
            if let Some(hit) = static_candidates.into_iter().find(|c| !re.is_match(c)) {
                return Some(hit.to_string());
            }
            // Generative structural counter-example synthesis when all static candidates match
            let mut gen_candidates: Vec<String> = vec![" ".to_string()];
            if let Some(base) = sample_from_regex(raw_pattern) {
                if base.len() > 1 {
                    gen_candidates.push(base[..base.len() - 1].to_string());
                    gen_candidates.push(base[1..].to_string());
                }
                let flip_char = |c: char| -> char {
                    if c.is_ascii_uppercase() {
                        c.to_ascii_lowercase()
                    } else if c.is_ascii_lowercase() {
                        '9'
                    } else if c.is_ascii_digit() {
                        'z'
                    } else {
                        'a'
                    }
                };
                if let Some(first) = base.chars().next() {
                    let tail: String = base.chars().skip(1).collect();
                    gen_candidates.push(format!("{}{}", flip_char(first), tail));
                }
                let flipped_all: String = base.chars().map(flip_char).collect();
                gen_candidates.push(flipped_all);
                gen_candidates.push(format!("{} ", base));
                gen_candidates.push(format!(" {}", base));
                gen_candidates.push(format!("@{}@", base));
                gen_candidates.push(format!("{}{}XYZ!@#999", base, base));
            }
            gen_candidates.into_iter().find(|c| !re.is_match(c))
        }
        Err(_) => Some("!!!INVALID!!!".to_string()),
    }
}

fn extract_ts_type_alias_rhs(after_eq: &str) -> Option<&str> {
    let mut depth_brace = 0usize;
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    for (i, ch) in after_eq.char_indices() {
        if i > 2000 {
            return None;
        }
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '{' if !in_single && !in_double => depth_brace += 1,
            '}' if !in_single && !in_double => depth_brace = depth_brace.saturating_sub(1),
            '(' if !in_single && !in_double => depth_paren += 1,
            ')' if !in_single && !in_double => depth_paren = depth_paren.saturating_sub(1),
            '[' if !in_single && !in_double => depth_bracket += 1,
            ']' if !in_single && !in_double => depth_bracket = depth_bracket.saturating_sub(1),
            ';' if !in_single && !in_double && depth_brace == 0 && depth_paren == 0 && depth_bracket == 0 => {
                return Some(&after_eq[..i]);
            }
            _ => {}
        }
    }
    None
}

fn split_top_level_union_arms(rhs: &str) -> Vec<String> {
    let mut arms = Vec::new();
    let mut cur = String::new();
    let mut depth_brace = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    for ch in rhs.chars() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                cur.push(ch);
            }
            '"' if !in_single => {
                in_double = !in_double;
                cur.push(ch);
            }
            '{' if !in_single && !in_double => {
                depth_brace += 1;
                cur.push(ch);
            }
            '}' if !in_single && !in_double => {
                depth_brace = depth_brace.saturating_sub(1);
                cur.push(ch);
            }
            '|' if depth_brace == 0 && !in_single && !in_double => {
                let t = cur.trim();
                if !t.is_empty() {
                    arms.push(t.to_string());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    let t = cur.trim();
    if !t.is_empty() {
        arms.push(t.to_string());
    }
    arms
}

fn parse_discriminated_union_arms(rhs: &str) -> Option<Vec<serde_json::Map<String, serde_json::Value>>> {
    let arms_raw = split_top_level_union_arms(rhs);
    if arms_raw.len() < 2 {
        return None;
    }
    let field_re = Regex::new(
        r#"([A-Za-z_][A-Za-z0-9_]*)\??\s*:\s*([^;,\n}]+)"#
    ).ok()?;
    let mut parsed_arms = Vec::new();
    let mut has_discriminant = false;

    for arm in arms_raw.into_iter().take(4) {
        let trimmed = arm.trim();
        if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
            return None;
        }
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut obj = serde_json::Map::new();
        for cap in field_re.captures_iter(inner) {
            let fname = cap[1].to_string();
            let fty = cap[2].trim();
            let val = if (fty.starts_with('\'') && fty.ends_with('\'') && fty.len() >= 2)
                || (fty.starts_with('"') && fty.ends_with('"') && fty.len() >= 2)
            {
                has_discriminant = true;
                serde_json::json!(&fty[1..fty.len() - 1])
            } else if let Ok(n) = fty.parse::<i64>() {
                has_discriminant = true;
                serde_json::json!(n)
            } else if fty == "true" || fty == "false" {
                has_discriminant = true;
                serde_json::json!(fty == "true")
            } else if fty == "number" {
                serde_json::json!(1)
            } else if fty == "string" {
                serde_json::json!("test")
            } else if fty == "boolean" {
                serde_json::json!(true)
            } else if fty.ends_with("[]") {
                serde_json::json!(["test"])
            } else {
                serde_json::json!({})
            };
            obj.insert(fname, val);
        }
        if obj.is_empty() {
            return None;
        }
        parsed_arms.push(obj);
    }

    if has_discriminant && parsed_arms.len() >= 2 {
        Some(parsed_arms)
    } else {
        None
    }
}

/// Deterministic Regex-to-Sample String Generator.
/// Parses PCRE / JS regular expressions (including `/x` free-spacing mode, character classes,
/// named/non-capturing groups, quantifiers, and alternations) and synthesizes a minimal matching string.
pub fn sample_from_regex(raw_pattern: &str) -> Option<String> {
    let trimmed = raw_pattern.trim().trim_matches('\'').trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }

    let (body, flags) = unwrap_regex_delimiters(trimmed);
    let extended = flags.contains('x') || (body.contains('\n') && body.contains('#'));
    let cleaned = if extended {
        strip_extended_regex_whitespace_and_comments(body)
    } else {
        body.to_string()
    };

    let chars: Vec<char> = cleaned.chars().collect();
    let mut pos = 0usize;
    let out = gen_regex_alternation(&chars, &mut pos, false);
    let res = out.trim().to_string();
    if res.is_empty() || res.len() > 128 {
        None
    } else {
        Some(res)
    }
}

fn unwrap_regex_delimiters(s: &str) -> (&str, &str) {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        if matches!(first, b'/' | b'#' | b'~' | b'%') {
            if let Some(last_idx) = s.rfind(first as char) {
                if last_idx > 0 {
                    let tail = &s[last_idx + 1..];
                    if tail.chars().all(|c| c.is_ascii_alphabetic()) {
                        return (&s[1..last_idx], tail);
                    }
                }
            }
        }
    }
    (s, "")
}

fn strip_extended_regex_whitespace_and_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    let mut in_bracket = false;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            out.push(c);
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '[' && !in_bracket {
            in_bracket = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ']' && in_bracket {
            in_bracket = false;
            out.push(c);
            i += 1;
            continue;
        }
        if !in_bracket {
            if c == '#' {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            if c.is_whitespace() {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

#[derive(Clone, Debug)]
enum AtomKind {
    Digit,
    Dot,
    Group(String),
    Literal(String),
}

fn gen_regex_alternation(chars: &[char], pos: &mut usize, in_group: bool) -> String {
    let mut branches = Vec::new();
    loop {
        let branch = gen_regex_sequence(chars, pos, in_group);
        branches.push(branch);
        if *pos < chars.len() && chars[*pos] == '|' {
            *pos += 1;
            continue;
        }
        break;
    }
    if in_group && *pos < chars.len() && chars[*pos] == ')' {
        *pos += 1;
    }
    // Prefer a non-empty alphanumeric branch (e.g. `\d{4}` -> "2024" over `[+-]\d{6}`)
    if let Some(best) = branches
        .iter()
        .find(|b| !b.is_empty() && b.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false))
    {
        return best.clone();
    }
    branches.into_iter().find(|b| !b.is_empty()).unwrap_or_default()
}

fn gen_regex_sequence(chars: &[char], pos: &mut usize, in_group: bool) -> String {
    let mut out = String::new();
    while *pos < chars.len() {
        let c = chars[*pos];
        if c == '|' || (in_group && c == ')') {
            break;
        }
        if c == '^' || c == '$' {
            *pos += 1;
            continue;
        }

        // Parse one atom
        let atom = if c == '(' {
            *pos += 1;
            parse_group_atom(chars, pos)
        } else if c == '[' {
            *pos += 1;
            let ch = parse_char_class(chars, pos);
            AtomKind::Literal(ch.to_string())
        } else if c == '.' {
            *pos += 1;
            AtomKind::Dot
        } else if c == '\\' {
            *pos += 1;
            parse_escape_atom(chars, pos)
        } else if matches!(c, '?' | '*' | '+' | '{' | ')') {
            *pos += 1;
            continue;
        } else {
            *pos += 1;
            AtomKind::Literal(c.to_string())
        };

        // Parse optional quantifier after atom
        let (min_rep, is_star_or_plus) = parse_quantifier(chars, pos);
        if min_rep == 0 {
            match &atom {
                AtomKind::Dot if is_star_or_plus => {
                    // For `.*` / `.*?` inside a capture group (e.g. `(?<nss>.*?)`), emit "a" so capture is non-empty
                    out.push('a');
                }
                AtomKind::Group(g) => {
                    // Include short alphanumeric/date optional groups (e.g. `(?:[a-z0-9-]{0,30}[a-z0-9])?` -> "a" or `(?:-?(\d\d))?` -> "-01")
                    // while skipping optional query/fragment/bracket extensions starting with `?`, `#`, `[`
                    if !g.is_empty()
                        && g.len() <= 6
                        && !g.starts_with('?')
                        && !g.starts_with('#')
                        && !g.starts_with('[')
                        && g.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
                    {
                        out.push_str(g);
                    }
                }
                AtomKind::Literal(s) if s == "-" && !is_star_or_plus => {
                    out.push('-');
                }
                _ => {}
            }
        } else {
            let count = min_rep.min(64);
            match atom {
                AtomKind::Digit => {
                    // Coalesce consecutive `\d\d` into 2-digit "01"
                    if count == 1 && *pos + 1 < chars.len() && chars[*pos] == '\\' && chars[*pos + 1] == 'd' {
                        let next_after = *pos + 2;
                        let has_quant = next_after < chars.len() && matches!(chars[next_after], '?' | '*' | '+' | '{');
                        if !has_quant {
                            *pos += 2;
                            out.push_str("01");
                            continue;
                        }
                    }
                    match count {
                        4 => out.push_str("2024"),
                        2 => out.push_str("01"),
                        3 => out.push_str("001"),
                        _ => out.push_str(&"1".repeat(count)),
                    }
                }
                AtomKind::Dot => out.push_str(&"a".repeat(count)),
                AtomKind::Group(g) | AtomKind::Literal(g) => {
                    out.push_str(&g.repeat(count));
                }
            }
        }
    }
    out
}

fn parse_group_atom(chars: &[char], pos: &mut usize) -> AtomKind {
    if *pos < chars.len() && chars[*pos] == '?' {
        *pos += 1;
        if *pos >= chars.len() {
            return AtomKind::Literal(String::new());
        }
        // Lookarounds: `(?=...)`, `(?!...)`, `(?<=...)`, `(?<!...)` -> consume 0 width
        if chars[*pos] == '='
            || chars[*pos] == '!'
            || (*pos + 1 < chars.len() && chars[*pos] == '<' && (chars[*pos + 1] == '=' || chars[*pos + 1] == '!'))
        {
            let mut depth = 1usize;
            while *pos < chars.len() && depth > 0 {
                if chars[*pos] == '\\' {
                    *pos += 2;
                    continue;
                }
                if chars[*pos] == '(' {
                    depth += 1;
                } else if chars[*pos] == ')' {
                    depth -= 1;
                }
                *pos += 1;
            }
            return AtomKind::Literal(String::new());
        }
        // Named groups: `(?<name>...)` or `(?P<name>...)` or `(?'name'...)`
        if chars[*pos] == '<' || (*pos + 1 < chars.len() && chars[*pos] == 'P' && chars[*pos + 1] == '<') {
            while *pos < chars.len() && chars[*pos] != '>' {
                *pos += 1;
            }
            if *pos < chars.len() {
                *pos += 1;
            }
        } else if chars[*pos] == '\'' {
            *pos += 1;
            while *pos < chars.len() && chars[*pos] != '\'' {
                *pos += 1;
            }
            if *pos < chars.len() {
                *pos += 1;
            }
        } else {
            // Non-capturing `(?:...)` or modifier `(?i:...)` or `(?i)`
            while *pos < chars.len() && chars[*pos] != ':' && chars[*pos] != ')' {
                *pos += 1;
            }
            if *pos < chars.len() && chars[*pos] == ')' {
                *pos += 1;
                return AtomKind::Literal(String::new());
            }
            if *pos < chars.len() && chars[*pos] == ':' {
                *pos += 1;
            }
        }
    }
    let inner = gen_regex_alternation(chars, pos, true);
    AtomKind::Group(inner)
}

fn parse_char_class(chars: &[char], pos: &mut usize) -> char {
    let negated = if *pos < chars.len() && chars[*pos] == '^' {
        *pos += 1;
        true
    } else {
        false
    };
    let start = *pos;
    while *pos < chars.len() {
        if chars[*pos] == '\\' && *pos + 1 < chars.len() {
            *pos += 2;
            continue;
        }
        if chars[*pos] == ']' && *pos > start {
            break;
        }
        *pos += 1;
    }
    let slice: String = chars[start..(*pos).min(chars.len())].iter().collect();
    if *pos < chars.len() && chars[*pos] == ']' {
        *pos += 1;
    }
    if negated {
        for cand in ['a', '1', 'x'] {
            if !slice.contains(cand) {
                return cand;
            }
        }
        return 'a';
    }
    if slice.contains("a-z") || slice.contains("a-f") || slice.contains("\\w") {
        return 'a';
    }
    if slice.contains("A-Z") || slice.contains("A-F") {
        return 'A';
    }
    if slice.contains("0-9") || slice.contains("\\d") {
        return '1';
    }
    // Check explicit numeric range like `1-8`
    let s_chars: Vec<char> = slice.chars().collect();
    for i in 0..s_chars.len() {
        if i + 2 < s_chars.len() && s_chars[i + 1] == '-' && s_chars[i].is_ascii_alphanumeric() {
            return s_chars[i];
        }
    }
    s_chars
        .into_iter()
        .find(|c| *c != '\\' && *c != '-')
        .unwrap_or('a')
}

fn parse_escape_atom(chars: &[char], pos: &mut usize) -> AtomKind {
    if *pos >= chars.len() {
        return AtomKind::Literal(String::new());
    }
    let c = chars[*pos];
    *pos += 1;
    match c {
        'd' => AtomKind::Digit,
        'w' | 'D' | 'S' => AtomKind::Literal("a".to_string()),
        's' => AtomKind::Literal(" ".to_string()),
        'A' | 'z' | 'Z' | 'b' | 'B' => AtomKind::Literal(String::new()),
        'n' => AtomKind::Literal("\n".to_string()),
        'r' => AtomKind::Literal("\r".to_string()),
        't' => AtomKind::Literal("\t".to_string()),
        'x' => {
            if *pos + 2 <= chars.len() {
                let hex: String = chars[*pos..*pos + 2].iter().collect();
                if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                    *pos += 2;
                    let ch = (byte as char).is_ascii_graphic().then_some(byte as char).unwrap_or('a');
                    return AtomKind::Literal(ch.to_string());
                }
            }
            AtomKind::Literal("a".to_string())
        }
        other => AtomKind::Literal(other.to_string()),
    }
}

fn parse_quantifier(chars: &[char], pos: &mut usize) -> (usize, bool) {
    if *pos >= chars.len() {
        return (1, false);
    }
    match chars[*pos] {
        '?' => {
            *pos += 1;
            if *pos < chars.len() && chars[*pos] == '?' {
                *pos += 1;
            }
            (0, false)
        }
        '*' => {
            *pos += 1;
            if *pos < chars.len() && chars[*pos] == '?' {
                *pos += 1;
            }
            (0, true)
        }
        '+' => {
            *pos += 1;
            if *pos < chars.len() && chars[*pos] == '?' {
                *pos += 1;
            }
            (1, true)
        }
        '{' => {
            let start = *pos + 1;
            let mut end = start;
            while end < chars.len() && (chars[end].is_ascii_digit() || chars[end] == ',') {
                end += 1;
            }
            if end < chars.len() && chars[end] == '}' && end > start {
                let inner: String = chars[start..end].iter().collect();
                *pos = end + 1;
                if *pos < chars.len() && chars[*pos] == '?' {
                    *pos += 1;
                }
                let min_str = inner.split(',').next().unwrap_or("1");
                let min_val = min_str.parse::<usize>().unwrap_or(1);
                return (min_val, false);
            }
            (1, false)
        }
        _ => (1, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sample_from_regex_urn_uuid_and_iso_dates() {
        let urn_regex = r#"/^
            urn:
            (?<nid>[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?): # NID
            (?<nss>.*?)                                   # NSS
            (?<frc>\?\+(?<rcomponent>.*?))?               # r-component
            (?<fqc>\?\=(?<qcomponent>.*?))?               # q-component
            (?:\#(?<fcomponent>.*))?                      # f-component
        $/xi"#;
        assert_eq!(sample_from_regex(urn_regex).as_deref(), Some("urn:aa:a"));

        let nid_regex = "/^[a-z0-9]([a-z0-9-]{0,30})[a-z0-9]$/xi";
        assert_eq!(sample_from_regex(nid_regex).as_deref(), Some("aa"));

        let uuid_regex = "/^[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i";
        assert_eq!(
            sample_from_regex(uuid_regex).as_deref(),
            Some("aaaaaaaa-aaaa-1aaa-8aaa-aaaaaaaaaaaa")
        );

        let sql_ymd = "/(\\d{4})-(\\d\\d)-(\\d\\d)/";
        assert_eq!(sample_from_regex(sql_ymd).as_deref(), Some("2024-01-01"));

        let iso_ymd = "/([+-]\\d{6}|\\d{4})(?:-?(\\d\\d)(?:-?(\\d\\d))?)?/";
        assert_eq!(sample_from_regex(iso_ymd).as_deref(), Some("2024-01-01"));

        let iso_currency = "/^[A-Z]{3}$/";
        assert_eq!(sample_from_regex(iso_currency).as_deref(), Some("AAA"));
    }

    #[test]
    fn test_enums_literal_unions_scoped_tables_and_invalid_regex() {
        let mut idx = ProjectIndex::new();
        idx.index_source_metadata_with_dir(
            None,
            "src/Enums.php",
            r#"<?php
            namespace Billing;
            enum Currency: string {
                case EUR = 'EUR';
                case USD = 'USD';
            }
            const RATES = ['EUR' => 1, 'GBP' => 2];
            "#,
            true,
        );
        idx.index_source_metadata_with_dir(
            None,
            "src/other.php",
            "<?php\nconst RATES = ['JPY' => 150];\n",
            true,
        );
        idx.index_source_metadata_with_dir(
            None,
            "src/types.ts",
            r#"
            export enum Status { Active = 'active', Disabled = 'disabled' }
            export type SortDir = 'asc' | 'desc';
            export const ALLOWED = new Set(['read', 'write']);
            export const ALGS = new Map([['HS256', 1], ['RS256', 2]]);
            "#,
            false,
        );

        let (fqcn, php_cases) = idx.resolve_enum("Currency").unwrap();
        assert_eq!(fqcn, "Billing\\Currency");
        assert_eq!(php_cases.len(), 2);
        assert!(php_cases[0].is_php_enum);
        assert_eq!(php_cases[0].case_name, "EUR");

        let (_, ts_cases) = idx.resolve_enum("Status").unwrap();
        assert_eq!(ts_cases.len(), 2);
        assert!(!ts_cases[0].is_php_enum);
        assert_eq!(ts_cases[1].value, Some(serde_json::json!("disabled")));

        let alias_vals = idx.resolve_literal_alias("SortDir").unwrap();
        assert_eq!(alias_vals, &[serde_json::json!("asc"), serde_json::json!("desc")]);

        assert_eq!(idx.lookup_keys_for_file("src/Enums.php", "RATES").unwrap(), &["EUR", "GBP"]);
        assert_eq!(idx.lookup_keys_for_file("src/other.php", "RATES").unwrap(), &["JPY"]);
        assert_eq!(idx.lookup_keys_for_file("src/types.ts", "ALLOWED").unwrap(), &["read", "write"]);
        assert_eq!(idx.lookup_keys_for_file("src/types.ts", "ALGS").unwrap(), &["HS256", "RS256"]);

        assert_eq!(invalid_sample_from_regex("/^[A-Z]{3}$/").as_deref(), Some("!!!INVALID!!!"));
        assert_eq!(invalid_sample_from_regex("/.*/"), None);
    }

    #[test]
    fn test_generative_regex_as_const_discriminated_union_and_inheritance() {
        // 1. Generative regex counter-examples for permissive patterns
        let non_ws = invalid_sample_from_regex(r"/^\S+$/").unwrap();
        assert!(!Regex::new(r"^\S+$").unwrap().is_match(&non_ws));

        let min_len = invalid_sample_from_regex(r"/^.{3,}$/").unwrap();
        assert!(!Regex::new(r"^.{3,}$").unwrap().is_match(&min_len));

        let four_digits = invalid_sample_from_regex(r"/^\d{4}$/").unwrap();
        assert!(!Regex::new(r"^\d{4}$").unwrap().is_match(&four_digits));

        // 2. TS `as const` unions (same-file + cross-file) & discriminated tagged unions
        let mut idx = ProjectIndex::new();
        idx.index_source_metadata_with_dir(
            None,
            "src/consts.ts",
            r#"
            export const ROLES = {
              ADMIN: 'admin',
              EDITOR: 'editor',
              VIEWER: 'viewer',
            } as const;
            export type Role = typeof ROLES[keyof typeof ROLES];
            "#,
            false,
        );
        idx.index_source_metadata_with_dir(
            None,
            "src/shapes.ts",
            r#"
            export type RoleFromOther = (typeof ROLES)[keyof typeof ROLES];
            export type RoleKey = keyof typeof ROLES;
            export type Shape =
              | { kind: 'circle'; radius: number }
              | { kind: 'rect'; width: number; height: number };
            "#,
            false,
        );

        let role_vals = idx.resolve_literal_alias("Role").unwrap();
        assert_eq!(role_vals.len(), 3);
        assert_eq!(role_vals[0], serde_json::json!("admin"));
        let cross_vals = idx.resolve_literal_alias("RoleFromOther").unwrap();
        assert_eq!(cross_vals[1], serde_json::json!("editor"));
        let key_vals = idx.resolve_literal_alias("RoleKey").unwrap();
        assert_eq!(key_vals[0], serde_json::json!("ADMIN"));

        let arms = idx.resolve_discriminated_union("Shape").unwrap();
        assert_eq!(arms.len(), 2);
        assert_eq!(arms[0].get("kind").unwrap(), &serde_json::json!("circle"));
        assert_eq!(arms[1].get("kind").unwrap(), &serde_json::json!("rect"));
        assert_eq!(arms[1].get("width").unwrap(), &serde_json::json!(1));

        // 3. Cross-file class inheritance & inherited prop_methods lookup
        idx.index_source_metadata_with_dir(
            None,
            "src/BaseConn.ts",
            "export class BaseConn { open() {} }\n",
            false,
        );
        idx.index_source_metadata_with_dir(
            None,
            "src/SecureConn.ts",
            "export class SecureConn extends BaseConn { send() {} }\n",
            false,
        );
        let mut base_doc = ScenarioDocument::default();
        base_doc.source.file = "src/BaseConn.ts".to_string();
        base_doc.targets.push(crate::ir::TargetDefinition {
            id: "BaseConn.open".to_string(),
            kind: TargetKind::Method,
            signature: Default::default(),
            detected_side_effects: vec![],
            metadata_keys: vec![],
            relational_constraints: vec![],
            sequential_mock_targets: vec![],
            has_catch_block: false,
            emitted_events: vec![],
            reads_props: vec![],
            writes_props: vec!["connected".to_string()],
            mock_call_hints: vec![],
            line_range: None,
            required_env_vars: vec![],
            required_constants: vec![],
            process_isolation: false,
            scenarios: vec![],
        });
        idx.index_document(&base_doc);

        let inherited = idx.collect_inherited_prop_methods("SecureConn");
        assert!(inherited.iter().any(|m| m.method == "open" && m.writes_props.contains(&"connected".to_string())));

        // External RPC indexed_metadata ingestion for custom language profile
        let py_profile = crate::language::LanguageProfile::from_lang_name("python");
        let ext_meta = crate::proto::IndexedMetadata {
            enums: BTreeMap::from([(
                "Status".to_string(),
                vec![serde_json::json!("OPEN"), serde_json::json!("CLOSED")],
            )]),
            interface_methods: BTreeMap::from([(
                "PaymentPort".to_string(),
                BTreeMap::from([("charge".to_string(), "Receipt".to_string())]),
            )]),
            string_constants: BTreeMap::from([("ROLE_KEY".to_string(), "roles".to_string())]),
            class_extends: BTreeMap::from([("VipOrder".to_string(), "BaseOrder".to_string())]),
            literal_type_aliases: BTreeMap::from([(
                "Region".to_string(),
                vec![serde_json::json!("eu"), serde_json::json!("us")],
            )]),
            lookup_table_keys: BTreeMap::from([(
                "HANDLERS".to_string(),
                vec!["json".to_string(), "xml".to_string()],
            )]),
        };
        idx.ingest_external_metadata("app/service.py", &py_profile, &ext_meta);
        assert_eq!(idx.enum_cases.get("Status").map(|c| c.len()), Some(2));
        assert!(!idx.enum_cases["Status"][0].is_php_enum);
        assert_eq!(
            idx.resolve_method_return_type("PaymentPort", "charge"),
            Some("Receipt")
        );
        assert_eq!(idx.string_constants.get("ROLE_KEY").map(|s| s.as_str()), Some("roles"));
        assert_eq!(idx.class_extends.get("VipOrder").map(|s| s.as_str()), Some("BaseOrder"));
        assert_eq!(
            idx.resolve_literal_alias("Region"),
            Some(&[serde_json::json!("eu"), serde_json::json!("us")][..])
        );
        assert_eq!(
            idx.lookup_keys_for_file("app/service.py", "HANDLERS"),
            Some(&["json".to_string(), "xml".to_string()][..])
        );
    }

    #[test]
    fn test_index_bootstrap_files_harvests_dotenv_and_php_defines() {
        let tmp = std::env::temp_dir().join(format!("clinch-boot-idx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("app/bootstrap")).unwrap();
        std::fs::create_dir_all(tmp.join("app/config")).unwrap();
        std::fs::write(
            tmp.join(".env.example"),
            "# comment\nINAF_ENV=local\nCOOK_HOST=\"https://api.example.com\"\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join("example.env"),
            "<?php\ndefine('CHATGPTKEY', 'xxx');\ndefine('ALLOWED_IPS', []);\ndefine('DB_SETTINGS', [\n  'host' => 'localhost',\n  'user' => 'dbuser',\n]);\ndefine('USER_DB_SETTINGS', DB_SETTINGS);\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join("app/bootstrap/loader.php"),
            "<?php\ndefine('APP_START', microtime(true));\ndefine('ROOT', dirname(__DIR__, 2) . DIRECTORY_SEPARATOR);\ndefine('APP', ROOT . 'app' . DIRECTORY_SEPARATOR);\ndefine('CONFIGPATH', APP . 'config' . DIRECTORY_SEPARATOR);\ndefine('VIEW_NAMESPACE', '\\app\\views\\\\');\ndefine('PAGEURL', (isset($_SERVER['HTTPS']) ? \"https\" : \"http\") . \"://$_SERVER[HTTP_HOST]\");\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join("app/config/config.php"),
            "<?php\n$aiModels = ['gpt4' => ['name' => 'GPT-4']];\ndefine('APP_NAME', 'Ai-Buddy');\ndefine('AIMODELS', $aiModels);\ndefine('DEFAULT_CHART_COLOR', '#0065ad');\ndefine('AUDIO_CONVERSION_FOLDER', CONFIGPATH . 'audio/');\n",
        )
        .unwrap();
        // Live .env must never be read
        std::fs::write(tmp.join(".env"), "LIVE_SECRET=should_not_appear\n").unwrap();

        let mut idx = ProjectIndex::new();
        idx.index_bootstrap_files(&tmp);
        assert_eq!(idx.env_defaults.get("INAF_ENV").map(|s| s.as_str()), Some("local"));
        assert_eq!(idx.env_defaults.get("COOK_HOST").map(|s| s.as_str()), Some("https://api.example.com"));
        assert!(!idx.env_defaults.contains_key("LIVE_SECRET"));
        assert_eq!(idx.constant_defaults.get("CHATGPTKEY"), Some(&serde_json::json!("xxx")));
        assert_eq!(idx.constant_defaults.get("ALLOWED_IPS"), Some(&serde_json::json!([])));
        assert_eq!(
            idx.constant_defaults.get("DB_SETTINGS"),
            Some(&serde_json::json!({"host": "localhost", "user": "dbuser"}))
        );
        assert_eq!(
            idx.constant_defaults.get("USER_DB_SETTINGS"),
            Some(&serde_json::json!({"host": "localhost", "user": "dbuser"}))
        );
        assert_eq!(idx.constant_defaults.get("APP_NAME"), Some(&serde_json::json!("Ai-Buddy")));
        assert_eq!(idx.constant_defaults.get("APP_START"), Some(&serde_json::json!(1700000000.0)));
        assert_eq!(idx.constant_defaults.get("PAGEURL"), Some(&serde_json::json!("http://localhost")));
        let root_str = idx.constant_defaults.get("ROOT").and_then(|v| v.as_str()).unwrap();
        assert!(root_str.ends_with('/'), "ROOT={}", root_str);
        assert_eq!(
            idx.constant_defaults.get("CONFIGPATH").and_then(|v| v.as_str()),
            Some(format!("{}app/config/", root_str).as_str())
        );
        assert_eq!(
            idx.constant_defaults.get("AUDIO_CONVERSION_FOLDER").and_then(|v| v.as_str()),
            Some(format!("{}app/config/audio/", root_str).as_str())
        );
        assert_eq!(
            idx.constant_defaults.get("AIMODELS"),
            Some(&serde_json::json!({"gpt4": {"name": "GPT-4"}}))
        );

        idx.class_extends.insert("app\\models\\dwh\\Articles".to_string(), "app\\models\\dwh\\helpers\\BasicTable".to_string());
        idx.class_constants.insert("app\\models\\dwh\\helpers\\BasicTable".to_string(), vec!["DWH_PROJECT_ID".to_string()]);
        let inherited = idx.inherited_constants_for("app\\models\\dwh\\Articles");
        assert!(inherited.contains(&"DWH_PROJECT_ID".to_string()), "{:?}", inherited);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

fn extract_until_closing_paren(s: &str) -> Option<&str> {
    let mut depth_p = 1usize;
    let mut depth_b = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut esc = false;
    for (i, b) in s.bytes().enumerate() {
        if esc {
            esc = false;
            continue;
        }
        if in_sq || in_dq {
            if b == b'\\' {
                esc = true;
            } else if in_sq && b == b'\'' {
                in_sq = false;
            } else if in_dq && b == b'"' {
                in_dq = false;
            }
            continue;
        }
        match b {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'(' => depth_p += 1,
            b')' => {
                depth_p -= 1;
                if depth_p == 0 && depth_b == 0 {
                    return Some(&s[..i]);
                }
            }
            b'[' => depth_b += 1,
            b']' => depth_b = depth_b.saturating_sub(1),
            _ => {}
        }
    }
    None
}

fn split_top_level_delim(s: &str, delim: u8) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut dp = 0usize;
    let mut db = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut esc = false;
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if esc {
            esc = false;
            continue;
        }
        if in_sq || in_dq {
            if b == b'\\' {
                esc = true;
            } else if in_sq && b == b'\'' {
                in_sq = false;
            } else if in_dq && b == b'"' {
                in_dq = false;
            }
            continue;
        }
        match b {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'(' => dp += 1,
            b')' => dp = dp.saturating_sub(1),
            b'[' => db += 1,
            b']' => db = db.saturating_sub(1),
            _ if b == delim && dp == 0 && db == 0 => {
                if delim == b'.'
                    && i > 0
                    && i + 1 < bytes.len()
                    && bytes[i - 1].is_ascii_digit()
                    && bytes[i + 1].is_ascii_digit()
                {
                    continue;
                }
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn extract_bracketed_slice(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let open = *bytes.first()?;
    let close = match open {
        b'[' => b']',
        b'(' => b')',
        _ => return None,
    };
    let mut depth = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut esc = false;
    for (i, &b) in bytes.iter().enumerate() {
        if esc {
            esc = false;
            continue;
        }
        if in_sq || in_dq {
            if b == b'\\' {
                esc = true;
            } else if in_sq && b == b'\'' {
                in_sq = false;
            } else if in_dq && b == b'"' {
                in_dq = false;
            }
            continue;
        }
        if b == b'\'' {
            in_sq = true;
        } else if b == b'"' {
            in_dq = true;
        } else if b == open {
            depth += 1;
        } else if b == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(&s[..=i]);
            }
        }
    }
    None
}

fn resolve_php_var_define_value(
    var_name: &str,
    const_name: &str,
    known: &BTreeMap<String, serde_json::Value>,
    project_dir: Option<&std::path::Path>,
    file_content: &str,
) -> serde_json::Value {
    if let Ok(re) = Regex::new(&format!(r"\${}\s*=\s*", regex::escape(var_name))) {
        if let Some(m) = re.find(file_content) {
            let rhs = file_content[m.end()..].trim_start();
            if rhs.starts_with('[') || rhs.to_ascii_lowercase().starts_with("array(") {
                let start = if rhs.starts_with('[') { 0 } else { rhs.find('(').unwrap_or(0) };
                if let Some(slice) = extract_bracketed_slice(&rhs[start..]) {
                    if let Some(v) = parse_php_define_expr(slice, known, project_dir, const_name, file_content) {
                        return v;
                    }
                }
            }
        }
    }
    let up = const_name.to_ascii_uppercase();
    if up.contains("MODELS")
        || up.contains("SETTINGS")
        || up.contains("CONFIG")
        || up.contains("COLORS")
        || up.contains("CATEGORIES")
        || up.contains("RESSORTS")
        || up.contains("LIST")
        || up.ends_with("_IPS")
        || up.contains("MAP")
    {
        serde_json::json!([])
    } else {
        serde_json::json!("clinch")
    }
}

fn parse_php_define_expr(
    raw: &str,
    known: &BTreeMap<String, serde_json::Value>,
    project_dir: Option<&std::path::Path>,
    const_name: &str,
    file_content: &str,
) -> Option<serde_json::Value> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
        || (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
    {
        let unesc = t[1..t.len() - 1].replace("\\\\", "\\");
        return Some(serde_json::Value::String(unesc));
    }
    if t.eq_ignore_ascii_case("true") {
        return Some(serde_json::Value::Bool(true));
    }
    if t.eq_ignore_ascii_case("false") {
        return Some(serde_json::Value::Bool(false));
    }
    if t.eq_ignore_ascii_case("null") {
        return Some(serde_json::Value::Null);
    }
    if t == "DIRECTORY_SEPARATOR" {
        return Some(serde_json::Value::String("/".to_string()));
    }
    if t.starts_with("microtime") {
        return Some(serde_json::json!(1700000000.0));
    }
    if t == "__DIR__"
        || (t.starts_with("dirname(__DIR__")
            && t.ends_with(')')
            && split_top_level_delim(t, b'.').len() == 1)
    {
        let base = project_dir
            .map(|p| p.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string())
            .unwrap_or_else(|| "/tmp/clinch".to_string());
        return Some(serde_json::Value::String(base));
    }
    if t.contains("$_SERVER") && t.contains("http") {
        return Some(serde_json::Value::String("http://localhost".to_string()));
    }
    if let Ok(i) = t.parse::<i64>() {
        return Some(serde_json::json!(i));
    }
    if let Ok(f) = t.parse::<f64>() {
        if f.is_finite() {
            return Some(serde_json::json!(f));
        }
    }
    if let Some(v) = known.get(t) {
        return Some(v.clone());
    }
    let concat_parts = split_top_level_delim(t, b'.');
    if concat_parts.len() > 1 {
        let mut buf = String::new();
        for part in concat_parts {
            match parse_php_define_expr(part, known, project_dir, const_name, file_content) {
                Some(serde_json::Value::String(s)) => buf.push_str(&s),
                Some(serde_json::Value::Number(n)) => buf.push_str(&n.to_string()),
                _ if part.contains("$_SERVER") => buf.push_str("localhost"),
                _ => return None,
            }
        }
        return Some(serde_json::Value::String(buf));
    }
    if t.starts_with('$') && t[1..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Some(resolve_php_var_define_value(
            &t[1..],
            const_name,
            known,
            project_dir,
            file_content,
        ));
    }
    let inner = if t.starts_with('[') && t.ends_with(']') {
        Some(&t[1..t.len() - 1])
    } else if t.len() >= 7 && t[..5].eq_ignore_ascii_case("array") && t.ends_with(')') {
        t.find('(').map(|p| &t[p + 1..t.len() - 1])
    } else {
        None
    };
    if let Some(arr_body) = inner {
        let trimmed = arr_body.trim();
        if trimmed.is_empty() {
            return Some(serde_json::json!([]));
        }
        let items = split_top_level_delim(trimmed, b',');
        if items.iter().any(|it| it.contains("=>")) {
            let mut map = serde_json::Map::new();
            for it in items {
                if let Some((k_raw, v_raw)) = it.split_once("=>") {
                    let k = k_raw.trim().trim_matches(|c| c == '\'' || c == '"');
                    if !k.is_empty() {
                        let v = parse_php_define_expr(v_raw, known, project_dir, const_name, file_content)
                            .unwrap_or_else(|| serde_json::json!("clinch"));
                        map.insert(k.to_string(), v);
                    }
                }
            }
            return Some(serde_json::Value::Object(map));
        } else {
            let vec: Vec<serde_json::Value> = items
                .into_iter()
                .filter_map(|it| parse_php_define_expr(it, known, project_dir, const_name, file_content))
                .collect();
            return Some(serde_json::Value::Array(vec));
        }
    }
    None
}
