use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use crate::ir::{
    ExpectedOutcome, FixtureDefinition, MockReferenceOrInline, OutcomeKind, ParameterDefinition,
    ScenarioDefinition, ScenarioDocument, TargetDefinition, TargetKind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestFramework {
    PhpUnit,
    PhpUnitLegacy,
    Vitest,
    JestTs,
    JestJs,
    NodeTest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedTestFile {
    pub relative_path: String,
    pub content: String,
}

pub struct TestSuiteGenerator;

impl TestSuiteGenerator {
    pub fn generate_for_document(
        doc: &ScenarioDocument,
        framework: TestFramework,
        output_dir: &str,
    ) -> Option<GeneratedTestFile> {
        let src_lower = doc.source.file.to_ascii_lowercase();
        if !matches_framework_language(&src_lower, framework) {
            return None;
        }
        let has_scenarios = doc.targets.iter().any(|t| !t.scenarios.is_empty());
        if !has_scenarios {
            return None;
        }

        let relative_path = output_path_for(&doc.source.file, framework, output_dir);
        let content = match framework {
            TestFramework::PhpUnit => render_phpunit(doc, &relative_path, false),
            TestFramework::PhpUnitLegacy => render_phpunit(doc, &relative_path, true),
            TestFramework::Vitest => render_js_ts(doc, &relative_path, JsDialect::Vitest),
            TestFramework::JestTs => render_js_ts(doc, &relative_path, JsDialect::JestTs),
            TestFramework::JestJs => render_js_ts(doc, &relative_path, JsDialect::JestJs),
            TestFramework::NodeTest => render_js_ts(doc, &relative_path, JsDialect::NodeTest),
        };

        Some(GeneratedTestFile {
            relative_path,
            content,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsDialect {
    Vitest,
    JestTs,
    JestJs,
    NodeTest,
}

impl JsDialect {
    fn is_ts(self) -> bool {
        matches!(self, JsDialect::Vitest | JsDialect::JestTs)
    }

    fn fn_factory(self) -> &'static str {
        match self {
            JsDialect::Vitest => "vi.fn",
            JsDialect::JestTs | JsDialect::JestJs => "jest.fn",
            JsDialect::NodeTest => "mock.fn",
        }
    }
}

fn matches_framework_language(src_lower: &str, framework: TestFramework) -> bool {
    if src_lower.is_empty() {
        return false;
    }
    match framework {
        TestFramework::PhpUnit | TestFramework::PhpUnitLegacy => src_lower.ends_with(".php"),
        TestFramework::Vitest
        | TestFramework::JestTs
        | TestFramework::JestJs
        | TestFramework::NodeTest => {
            src_lower.ends_with(".ts")
                || src_lower.ends_with(".tsx")
                || src_lower.ends_with(".mts")
                || src_lower.ends_with(".cts")
                || src_lower.ends_with(".js")
                || src_lower.ends_with(".jsx")
                || src_lower.ends_with(".mjs")
                || src_lower.ends_with(".cjs")
        }
    }
}

fn strip_leading_source_prefix(source_file: &str) -> String {
    let normalized = source_file.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./").trim_start_matches('/');
    for prefix in ["src/", "app/", "lib/", "renderer/", "lambdas/"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    trimmed.to_string()
}

fn strip_source_extension(path: &str) -> String {
    for ext in [
        ".php", ".tsx", ".ts", ".mts", ".cts", ".jsx", ".js", ".mjs", ".cjs",
    ] {
        if let Some(stem) = path.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    path.to_string()
}

fn output_path_for(source_file: &str, framework: TestFramework, output_dir: &str) -> String {
    let base_dir = output_dir.replace('\\', "/").trim_end_matches('/').to_string();
    let stripped = strip_leading_source_prefix(source_file);
    let stem = strip_source_extension(&stripped);

    let file_part = match framework {
        TestFramework::PhpUnit | TestFramework::PhpUnitLegacy => {
            let parts: Vec<String> = stem
                .split('/')
                .filter(|s| !s.is_empty())
                .map(to_pascal_ident)
                .collect();
            if parts.is_empty() {
                "GeneratedTest.php".to_string()
            } else {
                let mut out = parts;
                if let Some(last) = out.last_mut() {
                    if !last.ends_with("Test") {
                        last.push_str("Test");
                    }
                    last.push_str(".php");
                }
                out.join("/")
            }
        }
        TestFramework::Vitest | TestFramework::JestTs => format!("{}.test.ts", stem),
        TestFramework::JestJs => format!("{}.test.js", stem),
        TestFramework::NodeTest => format!("{}.test.mjs", stem),
    };

    if base_dir.is_empty() {
        file_part
    } else {
        format!("{}/{}", base_dir, file_part)
    }
}

fn to_pascal_ident(raw: &str) -> String {
    let mut out = String::new();
    let mut cap_next = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            if cap_next {
                out.push(ch.to_ascii_uppercase());
                cap_next = false;
            } else {
                out.push(ch);
            }
        } else {
            cap_next = true;
        }
    }
    if out.is_empty() {
        "Generated".to_string()
    } else if out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("C{}", out)
    } else {
        out
    }
}

fn sanitize_ident(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_us = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_us = false;
        } else if !prev_us {
            out.push('_');
            prev_us = true;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "scenario".to_string()
    } else if trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("_{}", trimmed)
    } else {
        trimmed
    }
}

fn resolve_fixtures(
    scenario: &ScenarioDefinition,
    doc_fixtures: &BTreeMap<String, FixtureDefinition>,
) -> Vec<FixtureDefinition> {
    scenario
        .mocks
        .iter()
        .filter_map(|m| match m {
            MockReferenceOrInline::Inline(f) => Some(f.clone()),
            MockReferenceOrInline::Reference { reference } => {
                let key = reference.strip_prefix("#/fixtures/").unwrap_or(reference);
                doc_fixtures.get(key).cloned()
            }
        })
        .collect()
}

fn split_target_id(id: &str) -> (Option<&str>, &str) {
    if let Some((c, m)) = id.split_once("::") {
        (Some(c), m)
    } else if let Some((c, m)) = id.split_once('.') {
        (Some(c), m)
    } else {
        (None, id)
    }
}

fn short_name_of(fqn: &str) -> &str {
    fqn.rsplit(['\\', '.']).next().unwrap_or(fqn)
}

fn matches_param_fixture(fixture: &FixtureDefinition, param_name: &str, param_type: &str) -> bool {
    let clean_type = param_type.trim_start_matches('?');
    let short_type = short_name_of(clean_type);
    let t = fixture.target.as_str();
    t.starts_with(&format!("{}.", param_name))
        || t.starts_with(&format!("{}::", param_name))
        || (!clean_type.is_empty()
            && (t.starts_with(&format!("{}::", clean_type))
                || t.starts_with(&format!("{}.", clean_type))
                || t.starts_with(&format!("{}::", short_type))
                || t.starts_with(&format!("{}.", short_type))))
}

fn fixture_method_name(fixture: &FixtureDefinition) -> &str {
    fixture
        .target
        .rsplit(['.', ':'])
        .find(|s| !s.is_empty())
        .unwrap_or("call")
}

fn ordered_input_values<'a>(
    inputs: &'a serde_json::Value,
    params: &[ParameterDefinition],
) -> Vec<serde_json::Value> {
    if let Some(arr) = inputs.as_array() {
        return arr.clone();
    }
    if let Some(obj) = inputs.as_object() {
        return params
            .iter()
            .map(|p| {
                obj.get(&p.name)
                    .cloned()
                    .or_else(|| p.default_value.clone())
                    .unwrap_or(serde_json::Value::Null)
            })
            .collect();
    }
    Vec::new()
}

// =========================================================================
// PHPUnit Generator
// =========================================================================

fn php_fqcn(name: &str) -> String {
    php_fqcn_in_ns(name, "")
}

fn is_php_builtin_global_class(short_name: &str) -> bool {
    matches!(
        short_name,
        "stdClass"
            | "Throwable"
            | "Exception"
            | "Error"
            | "TypeError"
            | "ValueError"
            | "ArgumentCountError"
            | "ArithmeticError"
            | "AssertionError"
            | "DivisionByZeroError"
            | "CompileError"
            | "ParseError"
            | "UnhandledMatchError"
            | "RuntimeException"
            | "InvalidArgumentException"
            | "LogicException"
            | "BadFunctionCallException"
            | "BadMethodCallException"
            | "DomainException"
            | "LengthException"
            | "OutOfBoundsException"
            | "OutOfRangeException"
            | "OverflowException"
            | "RangeException"
            | "UnderflowException"
            | "UnexpectedValueException"
            | "DateTime"
            | "DateTimeImmutable"
            | "DateTimeInterface"
            | "DateInterval"
            | "DateTimeZone"
            | "Closure"
            | "Generator"
            | "Iterator"
            | "IteratorAggregate"
            | "Traversable"
            | "ArrayAccess"
            | "Countable"
            | "Stringable"
            | "JsonSerializable"
            | "Serializable"
            | "BackedEnum"
            | "UnitEnum"
            | "ReflectionClass"
            | "SplFileInfo"
            | "SplObjectStorage"
            | "WeakMap"
    )
}

fn php_fqcn_in_ns(name: &str, target_ns: &str) -> String {
    let trimmed = name.trim().trim_start_matches('\\');
    if trimmed.is_empty() {
        return "\\stdClass".to_string();
    }
    if trimmed.contains('\\') || is_php_builtin_global_class(trimmed) || target_ns.is_empty() {
        format!("\\{}", trimmed)
    } else {
        format!("\\{}\\{}", target_ns.trim_matches('\\'), trimmed)
    }
}

fn php_quote_str(s: &str) -> String {
    let needs_dq = s
        .chars()
        .any(|c| matches!(c, '\n' | '\r' | '\t' | '\0') || (c as u32) < 0x20);
    if !needs_dq {
        let escaped = s.replace('\\', "\\\\").replace('\'', "\\'");
        return format!("'{}'", escaped);
    }
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("\\$"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn is_php_primitive_type(ty: &str) -> bool {
    let t = ty.trim().trim_start_matches('?').to_ascii_lowercase();
    matches!(
        t.as_str(),
        "" | "mixed"
            | "string"
            | "int"
            | "integer"
            | "float"
            | "double"
            | "bool"
            | "boolean"
            | "array"
            | "iterable"
            | "callable"
            | "object"
            | "void"
            | "null"
    ) || t.ends_with("[]")
        || t.starts_with("array<")
        || t.starts_with("list<")
        || t.contains('|')
}

fn php_fallback_for_ctor_param(
    param: &ParameterDefinition,
    target_ns: &str,
    uses_make_stub: &mut bool,
) -> String {
    let raw = param.param_type.trim();
    if raw.starts_with('?') || raw.to_ascii_lowercase().contains("null") {
        return "null".to_string();
    }
    let clean = raw.trim_start_matches('?');
    let lower = clean.to_ascii_lowercase();
    if lower == "array"
        || lower == "iterable"
        || lower.ends_with("[]")
        || lower.starts_with("array<")
        || lower.starts_with("list<")
    {
        return "['GET']".to_string();
    }
    match lower.as_str() {
        "string" => "'/test'".to_string(),
        "int" | "integer" => "1".to_string(),
        "float" | "double" => "1.0".to_string(),
        "bool" | "boolean" => "false".to_string(),
        "callable" => "static fn () => null".to_string(),
        "" | "mixed" | "object" => "null".to_string(),
        _ => {
            *uses_make_stub = true;
            format!("$this->makeStub({}::class)", php_fqcn_in_ns(clean, target_ns))
        }
    }
}

fn render_php_value(
    val: &serde_json::Value,
    uses_hydrate: &mut bool,
    uses_make_stub: &mut bool,
) -> String {
    match val {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => php_quote_str(s),
        serde_json::Value::Array(arr) => {
            let items: Vec<String> = arr
                .iter()
                .map(|v| render_php_value(v, uses_hydrate, uses_make_stub))
                .collect();
            format!("[{}]", items.join(", "))
        }
        serde_json::Value::Object(map) => {
            if let Some(marker) = map.get("$type").and_then(|v| v.as_str()) {
                match marker {
                    "Undefined" => return "null".to_string(),
                    "ClosureMarker" | "Function" => {
                        return "static fn () => null".to_string();
                    }
                    "Callback" => {
                        let ret = map
                            .get("returns")
                            .map(|v| render_php_value(v, uses_hydrate, uses_make_stub))
                            .unwrap_or_else(|| "null".to_string());
                        return format!("static fn () => {}", ret);
                    }
                    "Number" => {
                        return match map.get("value").and_then(|v| v.as_str()) {
                            Some("NaN") => "NAN".to_string(),
                            Some("Infinity") => "INF".to_string(),
                            Some("-Infinity") => "-INF".to_string(),
                            _ => "0".to_string(),
                        };
                    }
                    "DateTimeImmutable" | "DateTime" | "Date" => {
                        let cls = if marker == "DateTime" {
                            "\\DateTime"
                        } else {
                            "\\DateTimeImmutable"
                        };
                        let iso = map
                            .get("value")
                            .and_then(|v| v.as_str())
                            .unwrap_or("2025-01-15T12:00:00Z");
                        return format!("new {}({})", cls, php_quote_str(iso));
                    }
                    "AutoMock" => {
                        if let Some(cls) = map
                            .get("class")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty() && !is_php_primitive_type(s))
                        {
                            *uses_make_stub = true;
                            return format!("$this->makeStub({}::class)", php_fqcn(cls));
                        }
                        if let Some(props) = map.get("$props").and_then(|v| v.as_object()) {
                            let pairs: Vec<String> = props
                                .iter()
                                .map(|(k, v)| {
                                    format!(
                                        "{} => {}",
                                        php_quote_str(k),
                                        render_php_value(v, uses_hydrate, uses_make_stub)
                                    )
                                })
                                .collect();
                            return format!("(object)[{}]", pairs.join(", "));
                        }
                        return "new \\stdClass()".to_string();
                    }
                    other => {
                        let fq = php_fqcn(other);
                        let base_expr = if let Some(factory_name) =
                            map.get("$factory").and_then(|v| v.as_str())
                        {
                            let fargs: Vec<String> = map
                                .get("$ctor")
                                .and_then(|v| v.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .map(|a| render_php_value(a, uses_hydrate, uses_make_stub))
                                        .collect()
                                })
                                .unwrap_or_default();
                            format!("{}::{}({})", fq, factory_name, fargs.join(", "))
                        } else if let Some(ctor_arr) = map.get("$ctor").and_then(|v| v.as_array())
                        {
                            let cargs: Vec<String> = ctor_arr
                                .iter()
                                .map(|a| render_php_value(a, uses_hydrate, uses_make_stub))
                                .collect();
                            format!("new {}({})", fq, cargs.join(", "))
                        } else if let Some(props) = map.get("$props").and_then(|v| v.as_object()) {
                            *uses_hydrate = true;
                            let pairs: Vec<String> = props
                                .iter()
                                .map(|(k, v)| {
                                    format!(
                                        "{} => {}",
                                        php_quote_str(k),
                                        render_php_value(v, uses_hydrate, uses_make_stub)
                                    )
                                })
                                .collect();
                            return format!(
                                "$this->hydrateObject({}::class, [{}])",
                                fq,
                                pairs.join(", ")
                            );
                        } else {
                            format!("new {}()", fq)
                        };

                        if let Some(setup) = map
                            .get("$setup_calls")
                            .and_then(|v| v.as_array())
                            .filter(|a| !a.is_empty())
                        {
                            let mut calls = String::new();
                            for sc in setup {
                                if let Some(m) = sc.get("method").and_then(|v| v.as_str()) {
                                    let raw_args = sc
                                        .get("args")
                                        .and_then(|v| v.as_array())
                                        .cloned()
                                        .unwrap_or_default();
                                    let sargs = render_php_call_args_raw(
                                        &raw_args,
                                        uses_hydrate,
                                        uses_make_stub,
                                    );
                                    calls.push_str(&format!(
                                        "$__next = $__dto->{}({}); if (is_object($__next) && get_class($__next) === get_class($__dto)) {{ $__dto = $__next; }} ",
                                        m,
                                        sargs.join(", ")
                                    ));
                                }
                            }
                            return format!(
                                "(function () {{ $__dto = {}; {}return $__dto; }})()",
                                base_expr, calls
                            );
                        }
                        return base_expr;
                    }
                }
            }
            let pairs: Vec<String> = map
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{} => {}",
                        php_quote_str(k),
                        render_php_value(v, uses_hydrate, uses_make_stub)
                    )
                })
                .collect();
            format!("[{}]", pairs.join(", "))
        }
    }
}

fn render_php_call_args_raw(
    raw_args: &[serde_json::Value],
    uses_hydrate: &mut bool,
    uses_make_stub: &mut bool,
) -> Vec<String> {
    if raw_args.len() == 1 {
        if let Some(arr) = raw_args[0].as_array() {
            if !arr.is_empty()
                && arr
                    .iter()
                    .all(|v| v.as_object().is_some_and(|o| o.contains_key("$type")))
            {
                let items: Vec<String> = arr
                    .iter()
                    .map(|v| render_php_value(v, uses_hydrate, uses_make_stub))
                    .collect();
                return vec![format!("...[{}]", items.join(", "))];
            }
        }
    }
    raw_args
        .iter()
        .map(|a| render_php_value(a, uses_hydrate, uses_make_stub))
        .collect()
}

fn render_phpunit(doc: &ScenarioDocument, rel_test_path: &str, legacy: bool) -> String {
    let mut uses_hydrate = false;
    let mut uses_read_prop = false;
    let mut uses_make_stub = false;

    let path_obj = Path::new(rel_test_path);
    let class_name = path_obj
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("GeneratedTest")
        .to_string();

    // Derive namespace relative to tests/ or output_dir root
    let parent_dirs: Vec<String> = path_obj
        .parent()
        .map(|p| {
            p.components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let ns_parts: Vec<String> = if parent_dirs.first().map(|s| s.as_str()) == Some("tests") {
        parent_dirs.into_iter().map(|s| to_pascal_ident(&s)).collect()
    } else {
        let mut v = vec!["Tests".to_string()];
        v.extend(parent_dirs.into_iter().map(|s| to_pascal_ident(&s)));
        v
    };
    let namespace = ns_parts.join("\\");

    let mut used_method_names = BTreeSet::new();
    let mut method_blocks = Vec::new();
    let src_file_rel = doc.source.file.trim_start_matches('/');

    for target in &doc.targets {
        for scenario in &target.scenarios {
            let mut base_name = format!("test_{}", sanitize_ident(&scenario.name));
            if base_name.len() > 110 {
                base_name.truncate(110);
            }
            let mut fn_name = base_name.clone();
            let mut suffix = 2usize;
            while !used_method_names.insert(fn_name.clone()) {
                fn_name = format!("{}_{}", base_name, suffix);
                suffix += 1;
            }

            let method_code = render_phpunit_scenario(
                target,
                scenario,
                doc,
                &fn_name,
                src_file_rel,
                legacy,
                &mut uses_hydrate,
                &mut uses_read_prop,
                &mut uses_make_stub,
            );
            method_blocks.push(method_code);
        }
    }

    let mut helpers = String::new();
    if uses_make_stub {
        helpers.push_str(
            r#"
    private function makeStub(string $class): object
    {
        if ($class === \BackedEnum::class) {
            if (!enum_exists('__ClinchDummyBackedEnum', false)) {
                eval('enum __ClinchDummyBackedEnum: string { case DEFAULT = "clinch"; }');
            }
            return \__ClinchDummyBackedEnum::DEFAULT;
        }
        if ($class === \UnitEnum::class) {
            if (!enum_exists('__ClinchDummyUnitEnum', false)) {
                eval('enum __ClinchDummyUnitEnum { case DEFAULT; }');
            }
            return \__ClinchDummyUnitEnum::DEFAULT;
        }
        if (enum_exists($class)) {
            $cases = $class::cases();
            return $cases[0];
        }
        if (interface_exists($class)) {
            return $this->createStub($class);
        }
        $ref = new \ReflectionClass($class);
        if (!$ref->isFinal() && !$ref->isAbstract()) {
            return $this->createStub($class);
        }
        $ctor = $ref->getConstructor();
        if ($ctor === null || $ctor->getNumberOfRequiredParameters() === 0) {
            return $ref->newInstance();
        }
        return $ref->newInstanceWithoutConstructor();
    }
"#,
        );
    }
    if uses_hydrate {
        helpers.push_str(
            r#"
    /**
     * @param array<string, mixed> $props
     */
    private function hydrateObject(string $class, array $props): object
    {
        if (enum_exists($class) && isset($props['name']) && is_string($props['name'])) {
            return constant($class . '::' . $props['name']);
        }
        $ref = new \ReflectionClass($class);
        $obj = $ref->newInstanceWithoutConstructor();
        foreach ($props as $name => $val) {
            $cursor = $ref;
            while ($cursor !== false) {
                if ($cursor->hasProperty($name)) {
                    $prop = $cursor->getProperty($name);
                    if (!$prop->isStatic()) {
                        $prop->setValue($obj, $val);
                    }
                    break;
                }
                $cursor = $cursor->getParentClass();
            }
        }
        return $obj;
    }
"#,
        );
    }
    if uses_read_prop {
        helpers.push_str(
            r#"
    private function readProperty(object $obj, string $name): mixed
    {
        $ref = new \ReflectionClass($obj);
        while ($ref !== false) {
            if ($ref->hasProperty($name)) {
                $prop = $ref->getProperty($name);
                return $prop->isInitialized($obj) ? $prop->getValue($obj) : null;
            }
            $ref = $ref->getParentClass();
        }
        return $obj->$name ?? null;
    }
"#,
        );
    }

    format!(
        "<?php\ndeclare(strict_types=1);\n\nnamespace {namespace};\n\nuse PHPUnit\\Framework\\TestCase;\n\nfinal class {class_name} extends TestCase\n{{\n{methods}{helpers}}}\n",
        namespace = namespace,
        class_name = class_name,
        methods = method_blocks.join("\n"),
        helpers = helpers
    )
}

#[allow(clippy::too_many_arguments)]
fn render_phpunit_scenario(
    target: &TargetDefinition,
    scenario: &ScenarioDefinition,
    doc: &ScenarioDocument,
    fn_name: &str,
    src_file_rel: &str,
    _legacy: bool,
    uses_hydrate: &mut bool,
    uses_read_prop: &mut bool,
    uses_make_stub: &mut bool,
) -> String {
    if scenario.skipped {
        let reason = scenario
            .skip_reason
            .as_deref()
            .unwrap_or("Skipped by Clinch");
        return format!(
            "    public function {}(): void\n    {{\n        $this->markTestSkipped({});\n    }}\n",
            fn_name,
            php_quote_str(reason)
        );
    }
    let mut body = String::new();
    let (cls_opt, member_name) = split_target_id(&target.id);
    let target_ns = cls_opt
        .and_then(|c| c.rsplit_once('\\').map(|(ns, _)| ns))
        .unwrap_or("");
    if !src_file_rel.is_empty() && cls_opt.is_none() {
        body.push_str(&format!(
            "        $__src = dirname(__DIR__, 2) . '/{}';\n        if (is_file($__src)) {{ require_once $__src; }}\n",
            src_file_rel
        ));
    }

    // Seams: constants + rng + env + clock
    for (cname, cval) in &scenario.seams.constants {
        let lit = render_php_value(cval, uses_hydrate, uses_make_stub);
        body.push_str(&format!(
            "        if (!defined({name})) {{ define({name}, {val}); }}\n",
            name = php_quote_str(cname),
            val = lit
        ));
    }
    if let Some(seed) = scenario.seams.rng_seed {
        body.push_str(&format!("        mt_srand({});\n", seed));
    }

    let has_env_or_clock =
        !scenario.seams.env_vars.is_empty() || scenario.seams.clock_iso.is_some();
    let mut env_restore_lines = Vec::new();
    if !scenario.seams.env_vars.is_empty() {
        body.push_str("        $__savedEnv = [];\n");
        for (ek, ev) in &scenario.seams.env_vars {
            let ek_q = php_quote_str(ek);
            let ev_q = php_quote_str(ev);
            body.push_str(&format!(
                "        $__savedEnv[{ek}] = ['had' => array_key_exists({ek}, $_ENV), 'val' => $_ENV[{ek}] ?? null, 'get' => getenv({ek})];\n        $_ENV[{ek}] = {ev};\n        @putenv({pair});\n",
                ek = ek_q,
                ev = ev_q,
                pair = php_quote_str(&format!("{}={}", ek, ev)),
            ));
            env_restore_lines.push(format!(
                "            if ($__savedEnv[{ek}]['had']) {{ $_ENV[{ek}] = $__savedEnv[{ek}]['val']; }} else {{ unset($_ENV[{ek}]); }}\n            if ($__savedEnv[{ek}]['get'] !== false) {{ @putenv({ek} . '=' . $__savedEnv[{ek}]['get']); }} else {{ @putenv({ek}); }}",
                ek = ek_q
            ));
        }
    }
    if let Some(ref iso) = scenario.seams.clock_iso {
        body.push_str(&format!(
            "        $__hadClock = array_key_exists('CLINCH_CLOCK_ISO', $_ENV);\n        $__prevClock = $_ENV['CLINCH_CLOCK_ISO'] ?? null;\n        $_ENV['CLINCH_CLOCK_ISO'] = {};\n",
            php_quote_str(iso)
        ));
        env_restore_lines.push(
            "            if ($__hadClock) { $_ENV['CLINCH_CLOCK_ISO'] = $__prevClock; } else { unset($_ENV['CLINCH_CLOCK_ISO']); }".to_string(),
        );
    }

    let mut action_lines = Vec::new();
    let resolved_fixtures = resolve_fixtures(scenario, &doc.fixtures);

    // Prepare constructor stubs / args when invoking an instance method
    let mut ctor_arg_exprs = Vec::new();
    let is_static_method = target
        .signature
        .static_factories
        .iter()
        .any(|f| f.name == member_name);
    let need_instance = target.kind != TargetKind::Function
        && cls_opt.is_some()
        && (!is_static_method || scenario.factory.is_some());

    let mut mock_counter = 0usize;
    if need_instance && scenario.factory.is_none() {
        for ctor_p in &target.signature.constructor_args {
            if let Some(ov) = scenario.constructor_overrides.get(&ctor_p.name) {
                ctor_arg_exprs.push(render_php_value(ov, uses_hydrate, uses_make_stub));
                continue;
            }
            let matching: Vec<&FixtureDefinition> = resolved_fixtures
                .iter()
                .filter(|f| matches_param_fixture(f, &ctor_p.name, &ctor_p.param_type))
                .collect();
            if !matching.is_empty() {
                mock_counter += 1;
                let var = format!("$__mock_{}_{}", sanitize_ident(&ctor_p.name), mock_counter);
                let clean_type = ctor_p.param_type.trim_start_matches('?');
                let mut stub_lines = Vec::new();
                for (fi, fx) in matching.iter().enumerate() {
                    let mname = fixture_method_name(fx);
                    let expects = if let Some(ec) = fx.expect_calls {
                        format!("expects($this->exactly({}))->", ec)
                    } else {
                        String::new()
                    };
                    let with_clause = if !fx.when_args.is_empty() {
                        let wargs: Vec<String> = fx
                            .when_args
                            .iter()
                            .map(|a| render_php_value(a, uses_hydrate, uses_make_stub))
                            .collect();
                        format!("->with({})", wargs.join(", "))
                    } else {
                        String::new()
                    };
                    let return_clause = match fx.returns.as_slice() {
                        [] => "->willReturn(null)".to_string(),
                        [single] => {
                            if let Some(ref exc) = single.exception {
                                format!(
                                    "->willThrowException(new {}({}))",
                                    php_fqcn(&exc.exception_type),
                                    php_quote_str(exc.message.as_deref().unwrap_or(""))
                                )
                            } else {
                                let rv = single
                                    .return_value
                                    .as_ref()
                                    .unwrap_or(&serde_json::Value::Null);
                                format!(
                                    "->willReturn({})",
                                    render_php_value(rv, uses_hydrate, uses_make_stub)
                                )
                            }
                        }
                        many => {
                            if many.iter().all(|r| r.exception.is_none()) {
                                let vals: Vec<String> = many
                                    .iter()
                                    .map(|r| {
                                        render_php_value(
                                            r.return_value
                                                .as_ref()
                                                .unwrap_or(&serde_json::Value::Null),
                                            uses_hydrate,
                                            uses_make_stub,
                                        )
                                    })
                                    .collect();
                                format!("->willReturnOnConsecutiveCalls({})", vals.join(", "))
                            } else {
                                let idx_var = format!("$__callIdx_{}_{}", mock_counter, fi);
                                stub_lines.push(format!("{} = 0;", idx_var));
                                let mut cases = String::new();
                                for (ri, r) in many.iter().enumerate() {
                                    let stmt = if let Some(ref exc) = r.exception {
                                        format!(
                                            "throw new {}({});",
                                            php_fqcn(&exc.exception_type),
                                            php_quote_str(exc.message.as_deref().unwrap_or(""))
                                        )
                                    } else {
                                        format!(
                                            "return {};",
                                            render_php_value(
                                                r.return_value
                                                    .as_ref()
                                                    .unwrap_or(&serde_json::Value::Null),
                                                uses_hydrate,
                                                uses_make_stub
                                            )
                                        )
                                    };
                                    cases.push_str(&format!("case {}: {} ", ri, stmt));
                                }
                                let last_stmt = if let Some(last) = many.last() {
                                    if let Some(ref exc) = last.exception {
                                        format!(
                                            "throw new {}({});",
                                            php_fqcn(&exc.exception_type),
                                            php_quote_str(exc.message.as_deref().unwrap_or(""))
                                        )
                                    } else {
                                        format!(
                                            "return {};",
                                            render_php_value(
                                                last.return_value
                                                    .as_ref()
                                                    .unwrap_or(&serde_json::Value::Null),
                                                uses_hydrate,
                                                uses_make_stub
                                            )
                                        )
                                    }
                                } else {
                                    "return null;".to_string()
                                };
                                format!(
                                    "->willReturnCallback(static function () use (&{}) {{ switch ({}++) {{ {}default: {} }} }})",
                                    idx_var, idx_var, cases, last_stmt
                                )
                            }
                        }
                    };
                    stub_lines.push(format!(
                        "{}->{}method({}){}{};",
                        var,
                        expects,
                        php_quote_str(mname),
                        with_clause,
                        return_clause
                    ));
                }

                if is_php_primitive_type(clean_type) {
                    let methods: Vec<String> = matching
                        .iter()
                        .map(|f| php_quote_str(fixture_method_name(f)))
                        .collect();
                    action_lines.push(format!(
                        "{} = $this->getMockBuilder(\\stdClass::class)->addMethods([{}])->getMock();",
                        var,
                        methods.join(", ")
                    ));
                    action_lines.extend(stub_lines);
                } else {
                    *uses_make_stub = true;
                    let fq = php_fqcn_in_ns(clean_type, target_ns);
                    action_lines.push(format!(
                        "if (interface_exists({fq}::class) || !(new \\ReflectionClass({fq}::class))->isFinal()) {{ {var} = $this->createMock({fq}::class); {stubs} }} else {{ {var} = $this->makeStub({fq}::class); }}",
                        fq = fq,
                        var = var,
                        stubs = stub_lines.join(" ")
                    ));
                }
                ctor_arg_exprs.push(var);
            } else if let Some(ref dv) = ctor_p.default_value {
                ctor_arg_exprs.push(render_php_value(dv, uses_hydrate, uses_make_stub));
            } else {
                ctor_arg_exprs.push(php_fallback_for_ctor_param(ctor_p, target_ns, uses_make_stub));
            }
        }
    }

    // Expectation before call when exception
    if scenario.expected.outcome == OutcomeKind::Exception {
        let exc_cls = scenario
            .expected
            .exception_type
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("Throwable");
        action_lines.push(format!("$this->expectException({}::class);", php_fqcn(exc_cls)));
        if let Some(ref msg) = scenario.expected.message_contains {
            if !msg.is_empty()
                && !msg.contains("ClinchMock_")
                && !msg.contains("MockObject_")
                && !msg.contains("clinch-php-runner-")
            {
                action_lines.push(format!(
                    "$this->expectExceptionMessage({});",
                    php_quote_str(msg)
                ));
            }
        }
    }

    let ordered_vals = ordered_input_values(&scenario.inputs, &target.signature.parameters);
    let mut arg_list = Vec::new();
    for (idx, v) in ordered_vals.iter().enumerate() {
        let param_opt = target.signature.parameters.get(idx);
        let is_variadic = param_opt.is_some_and(|p| p.constraints.iter().any(|c| c == "variadic"));
        let unpack_non_array_typed = param_opt.is_some_and(|p| {
            let t = p.param_type.trim();
            let tl = t.to_ascii_lowercase();
            !t.is_empty()
                && !tl.contains("array")
                && !tl.contains("iterable")
                && !t.ends_with("[]")
                && tl != "mixed"
        });
        if is_variadic || unpack_non_array_typed {
            if let Some(arr) = v.as_array() {
                let items: Vec<String> = arr
                    .iter()
                    .map(|item| render_php_value(item, uses_hydrate, uses_make_stub))
                    .collect();
                arg_list.push(format!("...[{}]", items.join(", ")));
                continue;
            }
        }
        arg_list.push(render_php_value(v, uses_hydrate, uses_make_stub));
    }
    let args_joined = arg_list.join(", ");

    let mut call_lines = Vec::new();
    match (target.kind.clone(), cls_opt) {
        (TargetKind::Function, None) => {
            call_lines.push(format!(
                "$__result = {}({});",
                php_fqcn(member_name),
                args_joined
            ));
        }
        (_, Some(cls)) => {
            let target_fq = php_fqcn(cls);
            let inst_fq = scenario
                .concrete_class
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(php_fqcn)
                .unwrap_or_else(|| target_fq.clone());

            if is_static_method && scenario.factory.is_none() {
                call_lines.push(format!(
                    "$__result = {}::{}({});",
                    target_fq, member_name, args_joined
                ));
            } else {
                if let Some(ref factory) = scenario.factory {
                    let fargs: Vec<String> = factory
                        .args
                        .iter()
                        .map(|a| render_php_value(a, uses_hydrate, uses_make_stub))
                        .collect();
                    call_lines.push(format!(
                        "$__instance = {}::{}({});",
                        inst_fq,
                        factory.method,
                        fargs.join(", ")
                    ));
                } else {
                    call_lines.push(format!(
                        "$__instance = new {}({});",
                        inst_fq,
                        ctor_arg_exprs.join(", ")
                    ));
                }
                for sc in &scenario.setup_calls {
                    let sargs = render_php_call_args_raw(&sc.args, uses_hydrate, uses_make_stub);
                    call_lines.push(format!(
                        "$__next = $__instance->{}({}); if (is_object($__next) && get_class($__next) === get_class($__instance)) {{ $__instance = $__next; }}",
                        sc.method,
                        sargs.join(", ")
                    ));
                }
                if member_name == "__invoke" {
                    call_lines.push(format!("$__result = ($__instance)({});", args_joined));
                } else {
                    call_lines.push(format!(
                        "$__result = $__instance->{}({});",
                        member_name, args_joined
                    ));
                }
            }
        }
        _ => {
            call_lines.push(format!("$__result = {}({});", member_name, args_joined));
        }
    }

    if let Some(ref ret_args) = scenario.invoke_returned_args {
        let rlist: Vec<String> = ret_args
            .iter()
            .map(|a| render_php_value(a, uses_hydrate, uses_make_stub))
            .collect();
        call_lines.push(format!(
            "if (is_callable($__result)) {{ $__result = $__result({}); }}",
            rlist.join(", ")
        ));
    }
    for pc in &scenario.post_calls {
        let pargs = render_php_call_args_raw(&pc.args, uses_hydrate, uses_make_stub);
        call_lines.push(format!("$__result = $__result->{}({});", pc.method, pargs.join(", ")));
    }

    action_lines.extend(call_lines);

    // Outcome assertions
    if scenario.expected.outcome == OutcomeKind::Return {
        action_lines.extend(render_php_return_assertions(
            &scenario.expected,
            uses_hydrate,
            uses_read_prop,
            uses_make_stub,
        ));
    } else if scenario.expected.outcome == OutcomeKind::NoCrash {
        action_lines.push("$this->addToAssertionCount(1);".to_string());
    }

    if has_env_or_clock {
        body.push_str("        try {\n");
        for l in action_lines {
            body.push_str(&format!("            {}\n", l));
        }
        body.push_str("        } finally {\n");
        for l in env_restore_lines {
            body.push_str(&format!("{}\n", l));
        }
        body.push_str("        }\n");
    } else {
        for l in action_lines {
            body.push_str(&format!("        {}\n", l));
        }
    }

    format!(
        "    /**\n     * {} :: {}\n     */\n    public function {}(): void\n    {{\n{}    }}\n",
        target.id.replace("*/", "* /"),
        scenario.name.replace("*/", "* /"),
        fn_name,
        body
    )
}

fn render_php_return_assertions(
    expected: &ExpectedOutcome,
    uses_hydrate: &mut bool,
    uses_read_prop: &mut bool,
    uses_make_stub: &mut bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(ref val) = expected.value {
        if let Some(obj) = val.as_object() {
            if let Some(marker) = obj.get("$type").and_then(|v| v.as_str()) {
                match marker {
                    "Undefined" => {
                        lines.push("$this->assertNull($__result);".to_string());
                        return lines;
                    }
                    "ClosureMarker" | "Function" => {
                        lines.push("$this->assertIsCallable($__result);".to_string());
                        return lines;
                    }
                    "Number" => {
                        match obj.get("value").and_then(|v| v.as_str()) {
                            Some("NaN") => lines.push("$this->assertNan($__result);".to_string()),
                            Some("Infinity") => lines.push("$this->assertSame(INF, $__result);".to_string()),
                            Some("-Infinity") => lines.push("$this->assertSame(-INF, $__result);".to_string()),
                            _ => lines.push("$this->addToAssertionCount(1);".to_string()),
                        }
                        return lines;
                    }
                    "DateTimeImmutable" | "DateTime" | "Date" => {
                        let exp = render_php_value(val, uses_hydrate, uses_make_stub);
                        lines.push(format!("$this->assertEquals({}, $__result);", exp));
                        return lines;
                    }
                    class_name => {
                        lines.push(format!(
                            "$this->assertInstanceOf({}::class, $__result);",
                            php_fqcn(class_name)
                        ));
                        if let Some(props) = obj.get("$props").and_then(|v| v.as_object()) {
                            for (k, pv) in props {
                                if contains_closure_marker(pv) {
                                    continue;
                                }
                                *uses_read_prop = true;
                                let lit = render_php_value(pv, uses_hydrate, uses_make_stub);
                                let assert_fn = if pv.is_array() || pv.is_object() {
                                    "assertEquals"
                                } else {
                                    "assertSame"
                                };
                                lines.push(format!(
                                    "$this->{}({}, $this->readProperty($__result, {}));",
                                    assert_fn,
                                    lit,
                                    php_quote_str(k)
                                ));
                            }
                        }
                        return lines;
                    }
                }
            }
        }
        let lit = render_php_value(val, uses_hydrate, uses_make_stub);
        let assert_fn = if val.is_array() || val.is_object() {
            "assertEquals"
        } else {
            "assertSame"
        };
        lines.push(format!("$this->{}({}, $__result);", assert_fn, lit));
        return lines;
    }

    if let Some(ref ty) = expected.expected_type {
        let lower = ty.trim().to_ascii_lowercase();
        match lower.as_str() {
            "string" => lines.push("$this->assertIsString($__result);".to_string()),
            "int" | "integer" => lines.push("$this->assertIsInt($__result);".to_string()),
            "float" | "double" => lines.push("$this->assertIsFloat($__result);".to_string()),
            "bool" | "boolean" => lines.push("$this->assertIsBool($__result);".to_string()),
            "array" => lines.push("$this->assertIsArray($__result);".to_string()),
            "null" => lines.push("$this->assertNull($__result);".to_string()),
            "callable" | "closure" => lines.push("$this->assertIsCallable($__result);".to_string()),
            "void" => lines.push("$this->addToAssertionCount(1);".to_string()),
            "object" | "mixed" | "" => lines.push("$this->addToAssertionCount(1);".to_string()),
            _ => lines.push(format!(
                "$this->assertInstanceOf({}::class, $__result);",
                php_fqcn(ty)
            )),
        }
    } else {
        lines.push("$this->addToAssertionCount(1);".to_string());
    }
    lines
}

fn contains_closure_marker(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Array(arr) => arr.iter().any(contains_closure_marker),
        serde_json::Value::Object(map) => {
            if map.get("$type").and_then(|t| t.as_str()) == Some("ClosureMarker") {
                return true;
            }
            map.values().any(contains_closure_marker)
        }
        _ => false,
    }
}

// =========================================================================
// Vitest / Jest (TS & JS) / Node Test (`node --test`) Generator
// =========================================================================

fn js_quote_str(s: &str) -> String {
    let mut out = String::from("'");
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn js_prop_key(k: &str) -> String {
    let valid = !k.is_empty()
        && k.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if valid {
        k.to_string()
    } else {
        js_quote_str(k)
    }
}

fn compute_relative_import(from_test_file: &str, to_source_file: &str, dialect: JsDialect) -> String {
    let norm_from = from_test_file.replace('\\', "/");
    let from_dir = Path::new(&norm_from)
        .parent()
        .unwrap_or_else(|| Path::new(""));
    let to_path = PathBuf::from(to_source_file.replace('\\', "/").trim_start_matches("./"));

    let from_comps: Vec<Component> = from_dir.components().collect();
    let to_comps: Vec<Component> = to_path.components().collect();
    let mut common = 0usize;
    while common < from_comps.len() && common < to_comps.len() && from_comps[common] == to_comps[common]
    {
        common += 1;
    }

    let mut rel_parts = Vec::new();
    for _ in common..from_comps.len() {
        rel_parts.push("..".to_string());
    }
    for c in &to_comps[common..] {
        if let Component::Normal(os) = c {
            rel_parts.push(os.to_string_lossy().to_string());
        }
    }
    let mut joined = rel_parts.join("/");
    if dialect.is_ts() {
        for ext in [".tsx", ".ts", ".mts", ".cts"] {
            if let Some(stripped) = joined.strip_suffix(ext) {
                joined = stripped.to_string();
                break;
            }
        }
    }
    if joined.starts_with("./") || joined.starts_with("../") {
        joined
    } else {
        format!("./{}", joined)
    }
}

fn collect_source_refs_in_value(val: &serde_json::Value, out: &mut BTreeMap<String, BTreeSet<String>>) {
    match val {
        serde_json::Value::Array(arr) => {
            for item in arr {
                collect_source_refs_in_value(item, out);
            }
        }
        serde_json::Value::Object(map) => {
            if let (Some(ty), Some(sf)) = (
                map.get("$type").and_then(|v| v.as_str()),
                map.get("$source_file").and_then(|v| v.as_str()),
            ) {
                if !ty.is_empty() && !sf.is_empty() {
                    out.entry(sf.to_string())
                        .or_default()
                        .insert(ty.to_string());
                }
            }
            for v in map.values() {
                collect_source_refs_in_value(v, out);
            }
        }
        _ => {}
    }
}

fn render_js_value(val: &serde_json::Value, imported_symbols: &BTreeSet<String>) -> String {
    match val {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => js_quote_str(s),
        serde_json::Value::Array(arr) => {
            let items: Vec<String> = arr
                .iter()
                .map(|v| render_js_value(v, imported_symbols))
                .collect();
            format!("[{}]", items.join(", "))
        }
        serde_json::Value::Object(map) => {
            if let Some(marker) = map.get("$type").and_then(|v| v.as_str()) {
                match marker {
                    "Undefined" => return "undefined".to_string(),
                    "Function" | "ClosureMarker" => return "() => undefined".to_string(),
                    "Callback" => {
                        let ret = map
                            .get("returns")
                            .map(|v| render_js_value(v, imported_symbols))
                            .unwrap_or_else(|| "undefined".to_string());
                        return format!("() => {}", ret);
                    }
                    "Symbol" => {
                        let desc = map
                            .get("description")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        return format!("Symbol({})", js_quote_str(desc));
                    }
                    "Number" => {
                        return match map.get("value").and_then(|v| v.as_str()) {
                            Some("NaN") => "Number.NaN".to_string(),
                            Some("Infinity") => "Number.POSITIVE_INFINITY".to_string(),
                            Some("-Infinity") => "Number.NEGATIVE_INFINITY".to_string(),
                            _ => "0".to_string(),
                        };
                    }
                    "Date" | "DateTimeImmutable" | "DateTime" => {
                        let iso = map
                            .get("value")
                            .and_then(|v| v.as_str())
                            .unwrap_or("2025-01-15T12:00:00Z");
                        return format!("new Date({})", js_quote_str(iso));
                    }
                    "RegExp" => {
                        let src = map.get("source").and_then(|v| v.as_str()).unwrap_or("");
                        let flags = map.get("flags").and_then(|v| v.as_str()).unwrap_or("");
                        return format!("new RegExp({}, {})", js_quote_str(src), js_quote_str(flags));
                    }
                    "Map" => {
                        let entries = map
                            .get("entries")
                            .map(|v| render_js_value(v, imported_symbols))
                            .unwrap_or_else(|| "[]".to_string());
                        return format!("new Map({})", entries);
                    }
                    "Set" => {
                        let values = map
                            .get("values")
                            .map(|v| render_js_value(v, imported_symbols))
                            .unwrap_or_else(|| "[]".to_string());
                        return format!("new Set({})", values);
                    }
                    "Buffer" => {
                        let data = map
                            .get("data")
                            .map(|v| render_js_value(v, imported_symbols))
                            .unwrap_or_else(|| "[]".to_string());
                        return format!("Buffer.from({})", data);
                    }
                    "Uint8Array" | "Int8Array" | "Uint16Array" | "Int16Array" | "Uint32Array"
                    | "Int32Array" | "Float32Array" | "Float64Array" => {
                        let data = map
                            .get("data")
                            .map(|v| render_js_value(v, imported_symbols))
                            .unwrap_or_else(|| "[]".to_string());
                        return format!("new {}({})", marker, data);
                    }
                    "AutoMock" => {
                        if let Some(props) = map.get("$props").and_then(|v| v.as_object()) {
                            let pairs: Vec<String> = props
                                .iter()
                                .map(|(k, v)| {
                                    format!(
                                        "{}: {}",
                                        js_prop_key(k),
                                        render_js_value(v, imported_symbols)
                                    )
                                })
                                .collect();
                            return format!("{{ {} }}", pairs.join(", "));
                        }
                        return "{}".to_string();
                    }
                    other => {
                        let short = short_name_of(other);
                        if imported_symbols.contains(short) {
                            let base_expr = if let Some(fm) =
                                map.get("$factory").and_then(|v| v.as_str())
                            {
                                let fargs: Vec<String> = map
                                    .get("$ctor")
                                    .and_then(|v| v.as_array())
                                    .map(|a| {
                                        a.iter()
                                            .map(|x| render_js_value(x, imported_symbols))
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                format!("{}.{}({})", short, fm, fargs.join(", "))
                            } else if let Some(ctor_arr) =
                                map.get("$ctor").and_then(|v| v.as_array())
                            {
                                let cargs: Vec<String> = ctor_arr
                                    .iter()
                                    .map(|x| render_js_value(x, imported_symbols))
                                    .collect();
                                format!("new {}({})", short, cargs.join(", "))
                            } else if let Some(props) = map.get("$props").and_then(|v| v.as_object())
                            {
                                let pairs: Vec<String> = props
                                    .iter()
                                    .map(|(k, v)| {
                                        format!(
                                            "{}: {}",
                                            js_prop_key(k),
                                            render_js_value(v, imported_symbols)
                                        )
                                    })
                                    .collect();
                                return format!(
                                    "Object.assign(Object.create({}.prototype), {{ {} }})",
                                    short,
                                    pairs.join(", ")
                                );
                            } else {
                                format!("new {}()", short)
                            };
                            return base_expr;
                        }
                        if let Some(props) = map.get("$props").and_then(|v| v.as_object()) {
                            let pairs: Vec<String> = props
                                .iter()
                                .map(|(k, v)| {
                                    format!(
                                        "{}: {}",
                                        js_prop_key(k),
                                        render_js_value(v, imported_symbols)
                                    )
                                })
                                .collect();
                            return format!("{{ {} }}", pairs.join(", "));
                        }
                        return "{}".to_string();
                    }
                }
            }
            let pairs: Vec<String> = map
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}: {}",
                        js_prop_key(k),
                        render_js_value(v, imported_symbols)
                    )
                })
                .collect();
            format!("{{ {} }}", pairs.join(", "))
        }
    }
}

fn render_js_ts(doc: &ScenarioDocument, rel_test_path: &str, dialect: JsDialect) -> String {
    let mut imports_by_file: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut imported_symbols = BTreeSet::new();
    let src_file = doc.source.file.clone();

    for target in &doc.targets {
        let (cls_opt, member) = split_target_id(&target.id);
        let root_sym = cls_opt.unwrap_or(member).to_string();
        if !src_file.is_empty() && !root_sym.is_empty() {
            let short = short_name_of(&root_sym).to_string();
            imports_by_file
                .entry(src_file.clone())
                .or_default()
                .insert(short.clone());
            imported_symbols.insert(short);
        }
        for sc in &target.scenarios {
            if let (Some(cc), Some(csf)) = (&sc.concrete_class, &sc.concrete_source_file) {
                let short = short_name_of(cc).to_string();
                imports_by_file
                    .entry(csf.clone())
                    .or_default()
                    .insert(short.clone());
                imported_symbols.insert(short);
            }
            collect_source_refs_in_value(&sc.inputs, &mut imports_by_file);
            collect_source_refs_in_value(&sc.expected.value.clone().unwrap_or_default(), &mut imports_by_file);
        }
    }
    for syms in imports_by_file.values() {
        for s in syms {
            imported_symbols.insert(s.clone());
        }
    }

    let mut header = String::new();
    match dialect {
        JsDialect::Vitest => {
            header.push_str("import { describe, it, expect, vi } from 'vitest';\n");
        }
        JsDialect::JestTs => {
            header.push_str("/* global describe, it, expect, jest */\n");
        }
        JsDialect::JestJs => {
            header.push_str("/* global describe, it, expect, jest */\n");
        }
        JsDialect::NodeTest => {
            header.push_str("import { describe, it, mock } from 'node:test';\n");
            header.push_str("import assert from 'node:assert/strict';\n");
        }
    }

    for (file_path, syms) in &imports_by_file {
        let sym_list: Vec<String> = syms.iter().cloned().collect();
        let rel = compute_relative_import(rel_test_path, file_path, dialect);
        if dialect == JsDialect::JestJs {
            header.push_str(&format!(
                "const {{ {} }} = require({});\n",
                sym_list.join(", "),
                js_quote_str(&rel)
            ));
        } else {
            header.push_str(&format!(
                "import {{ {} }} from {};\n",
                sym_list.join(", "),
                js_quote_str(&rel)
            ));
        }
    }
    header.push('\n');

    let mut blocks = Vec::new();
    for target in &doc.targets {
        if target.scenarios.is_empty() {
            continue;
        }
        let mut it_blocks = Vec::new();
        for sc in &target.scenarios {
            it_blocks.push(render_js_scenario(
                target,
                sc,
                doc,
                dialect,
                &imported_symbols,
            ));
        }
        blocks.push(format!(
            "describe({}, () => {{\n{}\n}});\n",
            js_quote_str(&target.id),
            it_blocks.join("\n")
        ));
    }

    format!("{}{}", header, blocks.join("\n"))
}

fn render_js_scenario(
    target: &TargetDefinition,
    scenario: &ScenarioDefinition,
    doc: &ScenarioDocument,
    dialect: JsDialect,
    imported_symbols: &BTreeSet<String>,
) -> String {
    if scenario.skipped {
        let name_q = js_quote_str(&scenario.name);
        return if dialect == JsDialect::NodeTest {
            let reason = scenario
                .skip_reason
                .as_deref()
                .map(js_quote_str)
                .unwrap_or_else(|| "true".to_string());
            format!("  it({}, {{ skip: {} }}, () => {{}});\n", name_q, reason)
        } else {
            format!("  it.skip({}, () => {{}});\n", name_q)
        };
    }
    let mut setup_lines = Vec::new();
    let mut finally_lines = Vec::new();

    if !scenario.seams.env_vars.is_empty() {
        setup_lines.push("const __savedEnv = {};".to_string());
        for (ek, ev) in &scenario.seams.env_vars {
            let ek_q = js_quote_str(ek);
            let ev_q = js_quote_str(ev);
            setup_lines.push(format!(
                "__savedEnv[{ek}] = Object.prototype.hasOwnProperty.call(process.env, {ek}) ? process.env[{ek}] : undefined;",
                ek = ek_q
            ));
            setup_lines.push(format!("process.env[{}] = {};", ek_q, ev_q));
            finally_lines.push(format!(
                "if (__savedEnv[{ek}] === undefined) {{ delete process.env[{ek}]; }} else {{ process.env[{ek}] = __savedEnv[{ek}]; }}",
                ek = ek_q
            ));
        }
    }

    if let Some(ref iso) = scenario.seams.clock_iso {
        match dialect {
            JsDialect::Vitest => {
                setup_lines.push("vi.useFakeTimers();".to_string());
                setup_lines.push(format!("vi.setSystemTime(new Date({}));", js_quote_str(iso)));
                finally_lines.push("vi.useRealTimers();".to_string());
            }
            JsDialect::JestTs | JsDialect::JestJs => {
                setup_lines.push("jest.useFakeTimers();".to_string());
                setup_lines.push(format!("jest.setSystemTime(new Date({}));", js_quote_str(iso)));
                finally_lines.push("jest.useRealTimers();".to_string());
            }
            JsDialect::NodeTest => {
                setup_lines.push(format!(
                    "mock.timers.enable({{ apis: ['Date'], now: new Date({}) }});",
                    js_quote_str(iso)
                ));
                finally_lines.push("mock.timers.reset();".to_string());
            }
        }
    }

    let resolved_fixtures = resolve_fixtures(scenario, &doc.fixtures);
    let mut ctor_exprs = Vec::new();
    let mut stub_assertions = Vec::new();
    let (cls_opt, member) = split_target_id(&target.id);

    if target.kind != TargetKind::Function && cls_opt.is_some() && scenario.factory.is_none() {
        for (idx, ctor_p) in target.signature.constructor_args.iter().enumerate() {
            if let Some(ov) = scenario.constructor_overrides.get(&ctor_p.name) {
                ctor_exprs.push(render_js_value(ov, imported_symbols));
                continue;
            }
            let matching: Vec<&FixtureDefinition> = resolved_fixtures
                .iter()
                .filter(|f| matches_param_fixture(f, &ctor_p.name, &ctor_p.param_type))
                .collect();
            if !matching.is_empty() {
                let var = format!("stub_{}_{}", sanitize_ident(&ctor_p.name), idx);
                let mut method_entries = Vec::new();
                for fx in matching {
                    let mname = fixture_method_name(fx);
                    let expr = render_js_stub_fn(fx, dialect, imported_symbols, &mut setup_lines);
                    method_entries.push(format!("{}: {}", js_prop_key(mname), expr));
                    if let Some(ec) = fx.expect_calls {
                        if dialect == JsDialect::NodeTest {
                            stub_assertions.push(format!(
                                "assert.strictEqual({}.{}.mock.callCount(), {});",
                                var,
                                mname,
                                ec
                            ));
                        } else {
                            stub_assertions.push(format!(
                                "expect({}.{}).toHaveBeenCalledTimes({});",
                                var, mname, ec
                            ));
                        }
                    }
                }
                setup_lines.push(format!(
                    "const {} = {{ {} }};",
                    var,
                    method_entries.join(", ")
                ));
                ctor_exprs.push(var);
            } else if let Some(ref dv) = ctor_p.default_value {
                ctor_exprs.push(render_js_value(dv, imported_symbols));
            } else {
                ctor_exprs.push("undefined".to_string());
            }
        }
    }

    let args: Vec<String> = ordered_input_values(&scenario.inputs, &target.signature.parameters)
        .iter()
        .map(|v| render_js_value(v, imported_symbols))
        .collect();
    let args_joined = args.join(", ");

    let mut invoke_lines = Vec::new();
    let res_decl = if dialect.is_ts() { "let result: any" } else { "let result" };
    let inst_decl = if dialect.is_ts() { "const instance: any" } else { "const instance" };
    match (target.kind.clone(), cls_opt) {
        (TargetKind::Function, None) => {
            let fn_ref = if dialect.is_ts() {
                format!("({} as any)", member)
            } else {
                member.to_string()
            };
            invoke_lines.push(format!("{} = await {}({});", res_decl, fn_ref, args_joined));
        }
        (TargetKind::Function, Some(cls)) => {
            let short = short_name_of(cls);
            let cls_ref = if dialect.is_ts() {
                format!("({} as any)", short)
            } else {
                short.to_string()
            };
            invoke_lines.push(format!(
                "{} = await {}.{}({});",
                res_decl, cls_ref, member, args_joined
            ));
        }
        (TargetKind::Method | TargetKind::HttpEndpoint, Some(cls)) => {
            let inst_cls = scenario
                .concrete_class
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(cls);
            let cls_ident = short_name_of(inst_cls);
            let cls_ref = if dialect.is_ts() {
                format!("({} as any)", cls_ident)
            } else {
                cls_ident.to_string()
            };
            let is_static_candidate = scenario.factory.is_none()
                && scenario.setup_calls.is_empty()
                && target.signature.constructor_args.is_empty();
            if let Some(ref factory) = scenario.factory {
                let fargs: Vec<String> = factory
                    .args
                    .iter()
                    .map(|a| render_js_value(a, imported_symbols))
                    .collect();
                invoke_lines.push(format!(
                    "{} = {}.{}({});",
                    inst_decl,
                    cls_ref,
                    factory.method,
                    fargs.join(", ")
                ));
                for sc in &scenario.setup_calls {
                    let sargs: Vec<String> = sc
                        .args
                        .iter()
                        .map(|a| render_js_value(a, imported_symbols))
                        .collect();
                    invoke_lines.push(format!(
                        "await instance.{}({});",
                        sc.method,
                        sargs.join(", ")
                    ));
                }
                invoke_lines.push(format!(
                    "{} = await instance.{}({});",
                    res_decl, member, args_joined
                ));
            } else if is_static_candidate {
                invoke_lines.push(format!(
                    "{} = Object.prototype.hasOwnProperty.call({}, {}) && typeof {}.{} === 'function' ? await {}.{}({}) : await (new {}()).{}({});",
                    res_decl,
                    cls_ref,
                    js_quote_str(member),
                    cls_ref,
                    member,
                    cls_ref,
                    member,
                    args_joined,
                    cls_ref,
                    member,
                    args_joined
                ));
            } else {
                invoke_lines.push(format!(
                    "{} = new {}({});",
                    inst_decl,
                    cls_ref,
                    ctor_exprs.join(", ")
                ));
                for sc in &scenario.setup_calls {
                    let sargs: Vec<String> = sc
                        .args
                        .iter()
                        .map(|a| render_js_value(a, imported_symbols))
                        .collect();
                    invoke_lines.push(format!(
                        "await instance.{}({});",
                        sc.method,
                        sargs.join(", ")
                    ));
                }
                invoke_lines.push(format!(
                    "{} = await instance.{}({});",
                    res_decl, member, args_joined
                ));
            }
        }
        (_, None) => {
            let fn_ref = if dialect.is_ts() {
                format!("({} as any)", member)
            } else {
                member.to_string()
            };
            invoke_lines.push(format!("{} = await {}({});", res_decl, fn_ref, args_joined));
        }
    }

    if let Some(ref ret_args) = scenario.invoke_returned_args {
        let rargs: Vec<String> = ret_args
            .iter()
            .map(|a| render_js_value(a, imported_symbols))
            .collect();
        let ret_fn = if dialect.is_ts() {
            "(result as any)"
        } else {
            "result"
        };
        invoke_lines.push(format!(
            "if (typeof result === 'function') {{ result = await {}({}); }}",
            ret_fn,
            rargs.join(", ")
        ));
    }
    for pc in &scenario.post_calls {
        let pargs: Vec<String> = pc
            .args
            .iter()
            .map(|a| render_js_value(a, imported_symbols))
            .collect();
        invoke_lines.push(format!(
            "result = await result.{}({});",
            pc.method,
            pargs.join(", ")
        ));
    }

    let mut exec_and_assert = Vec::new();
    match scenario.expected.outcome {
        OutcomeKind::Exception => {
            let block = format!(
                "async () => {{\n{}\n      }}",
                invoke_lines
                    .iter()
                    .map(|l| format!("        {}", l))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            if dialect == JsDialect::NodeTest {
                if let Some(ref msg) = scenario
                    .expected
                    .message_contains
                    .as_deref()
                    .filter(|m| !m.is_empty())
                {
                    let pat = js_quote_str(&escape_regex_literal(msg));
                    exec_and_assert.push(format!(
                        "await assert.rejects({}, new RegExp({}));",
                        block, pat
                    ));
                } else {
                    exec_and_assert.push(format!("await assert.rejects({});", block));
                }
            } else if let Some(ref msg) = scenario
                .expected
                .message_contains
                .as_deref()
                .filter(|m| !m.is_empty())
            {
                exec_and_assert.push(format!(
                    "await expect({}).rejects.toThrow({});",
                    block,
                    js_quote_str(msg)
                ));
            } else {
                exec_and_assert.push(format!("await expect({}).rejects.toThrow();", block));
            }
        }
        OutcomeKind::Return => {
            exec_and_assert.extend(invoke_lines);
            exec_and_assert.extend(render_js_return_assertions(
                &scenario.expected,
                dialect,
                imported_symbols,
            ));
        }
        OutcomeKind::NoCrash => {
            exec_and_assert.extend(invoke_lines);
            if dialect == JsDialect::NodeTest {
                exec_and_assert.push("assert.ok(true);".to_string());
            } else {
                exec_and_assert.push("expect(true).toBe(true);".to_string());
            }
        }
    }
    exec_and_assert.extend(stub_assertions);

    let mut inner = String::new();
    for line in &setup_lines {
        inner.push_str(&format!("    {}\n", line));
    }
    if finally_lines.is_empty() {
        for line in &exec_and_assert {
            inner.push_str(&format!("    {}\n", line));
        }
    } else {
        inner.push_str("    try {\n");
        for line in &exec_and_assert {
            inner.push_str(&format!("      {}\n", line));
        }
        inner.push_str("    } finally {\n");
        for line in &finally_lines {
            inner.push_str(&format!("      {}\n", line));
        }
        inner.push_str("    }\n");
    }

    format!("  it({}, async () => {{\n{}  }});\n", js_quote_str(&scenario.name), inner)
}

fn render_js_stub_fn(
    fx: &FixtureDefinition,
    dialect: JsDialect,
    imported_symbols: &BTreeSet<String>,
    setup_lines: &mut Vec<String>,
) -> String {
    let fn_ctor = dialect.fn_factory();
    match fx.returns.as_slice() {
        [] => format!("{}()", fn_ctor),
        [single] => {
            if let Some(ref exc) = single.exception {
                let err_ctor = if exc.exception_type.is_empty() {
                    "Error"
                } else {
                    exc.exception_type.as_str()
                };
                let body = format!(
                    "() => {{ throw new {}({}); }}",
                    err_ctor,
                    js_quote_str(exc.message.as_deref().unwrap_or(""))
                );
                if dialect == JsDialect::NodeTest {
                    format!("{}({})", fn_ctor, body)
                } else {
                    format!("{}().mockImplementation({})", fn_ctor, body)
                }
            } else {
                let val = single
                    .return_value
                    .as_ref()
                    .map(|v| render_js_value(v, imported_symbols))
                    .unwrap_or_else(|| "undefined".to_string());
                if dialect == JsDialect::NodeTest {
                    format!("{}(() => ({}))", fn_ctor, val)
                } else {
                    format!("{}().mockReturnValue({})", fn_ctor, val)
                }
            }
        }
        many => {
            if dialect == JsDialect::NodeTest {
                let idx_var = format!("__seq_{}", setup_lines.len());
                setup_lines.push(format!("let {} = 0;", idx_var));
                let mut arms = String::new();
                for (i, r) in many.iter().enumerate() {
                    let act = if let Some(ref exc) = r.exception {
                        format!(
                            "throw new {}({});",
                            if exc.exception_type.is_empty() {
                                "Error"
                            } else {
                                exc.exception_type.as_str()
                            },
                            js_quote_str(exc.message.as_deref().unwrap_or(""))
                        )
                    } else {
                        format!(
                            "return {};",
                            render_js_value(
                                r.return_value
                                    .as_ref()
                                    .unwrap_or(&serde_json::Value::Null),
                                imported_symbols
                            )
                        )
                    };
                    arms.push_str(&format!("if ({}++ === {}) {{ {} }} ", idx_var, i, act));
                }
                let last = many.last().unwrap();
                let tail = if let Some(ref exc) = last.exception {
                    format!(
                        "throw new {}({});",
                        if exc.exception_type.is_empty() {
                            "Error"
                        } else {
                            exc.exception_type.as_str()
                        },
                        js_quote_str(exc.message.as_deref().unwrap_or(""))
                    )
                } else {
                    format!(
                        "return {};",
                        render_js_value(
                            last.return_value
                                .as_ref()
                                .unwrap_or(&serde_json::Value::Null),
                            imported_symbols
                        )
                    )
                };
                format!("{}(() => {{ {}{} }})", fn_ctor, arms, tail)
            } else {
                let mut chain = format!("{}()", fn_ctor);
                for r in many {
                    if let Some(ref exc) = r.exception {
                        chain.push_str(&format!(
                            ".mockImplementationOnce(() => {{ throw new {}({}); }})",
                            if exc.exception_type.is_empty() {
                                "Error"
                            } else {
                                exc.exception_type.as_str()
                            },
                            js_quote_str(exc.message.as_deref().unwrap_or(""))
                        ));
                    } else {
                        let rv = render_js_value(
                            r.return_value
                                .as_ref()
                                .unwrap_or(&serde_json::Value::Null),
                            imported_symbols,
                        );
                        chain.push_str(&format!(".mockReturnValueOnce({})", rv));
                    }
                }
                chain
            }
        }
    }
}

fn render_js_return_assertions(
    expected: &ExpectedOutcome,
    dialect: JsDialect,
    imported_symbols: &BTreeSet<String>,
) -> Vec<String> {
    let mut lines = Vec::new();
    let is_node = dialect == JsDialect::NodeTest;
    if let Some(ref val) = expected.value {
        if let Some(obj) = val.as_object() {
            if let Some(marker) = obj.get("$type").and_then(|v| v.as_str()) {
                match marker {
                    "Undefined" => {
                        lines.push(if is_node {
                            "assert.strictEqual(result, undefined);".to_string()
                        } else {
                            "expect(result).toBeUndefined();".to_string()
                        });
                        return lines;
                    }
                    "Function" | "ClosureMarker" => {
                        lines.push(if is_node {
                            "assert.strictEqual(typeof result, 'function');".to_string()
                        } else {
                            "expect(typeof result).toBe('function');".to_string()
                        });
                        return lines;
                    }
                    "Number" => {
                        match obj.get("value").and_then(|v| v.as_str()) {
                            Some("NaN") => lines.push(if is_node {
                                "assert.ok(Number.isNaN(result));".to_string()
                            } else {
                                "expect(result).toBeNaN();".to_string()
                            }),
                            Some("Infinity") => lines.push(if is_node {
                                "assert.strictEqual(result, Number.POSITIVE_INFINITY);".to_string()
                            } else {
                                "expect(result).toBe(Number.POSITIVE_INFINITY);".to_string()
                            }),
                            Some("-Infinity") => lines.push(if is_node {
                                "assert.strictEqual(result, Number.NEGATIVE_INFINITY);".to_string()
                            } else {
                                "expect(result).toBe(Number.NEGATIVE_INFINITY);".to_string()
                            }),
                            _ => {}
                        }
                        return lines;
                    }
                    "Date" | "DateTimeImmutable" | "DateTime" | "RegExp" | "Map" | "Set"
                    | "Buffer" | "Uint8Array" | "Int8Array" | "Uint16Array" | "Int16Array"
                    | "Uint32Array" | "Int32Array" | "Float32Array" | "Float64Array" => {
                        let exp = render_js_value(val, imported_symbols);
                        lines.push(if is_node {
                            format!("assert.deepStrictEqual(result, {});", exp)
                        } else {
                            format!("expect(result).toEqual({});", exp)
                        });
                        return lines;
                    }
                    class_name => {
                        let short = short_name_of(class_name);
                        if imported_symbols.contains(short) {
                            lines.push(if is_node {
                                format!("assert.ok(result instanceof {});", short)
                            } else {
                                format!("expect(result).toBeInstanceOf({});", short)
                            });
                        }
                        if let Some(props) = obj.get("$props").and_then(|v| v.as_object()) {
                            for (k, pv) in props {
                                if contains_function_marker(pv) {
                                    continue;
                                }
                                let lit = render_js_value(pv, imported_symbols);
                                if is_node {
                                    lines.push(format!(
                                        "assert.deepStrictEqual(result[{}], {});",
                                        js_quote_str(k),
                                        lit
                                    ));
                                } else {
                                    lines.push(format!(
                                        "expect(result[{}]).toEqual({});",
                                        js_quote_str(k),
                                        lit
                                    ));
                                }
                            }
                        } else {
                            lines.push(if is_node {
                                "assert.ok(result !== null && typeof result === 'object');".to_string()
                            } else {
                                "expect(result).toBeDefined();".to_string()
                            });
                        }
                        return lines;
                    }
                }
            }
        }
        let lit = render_js_value(val, imported_symbols);
        if is_node {
            if val.is_array() || val.is_object() {
                lines.push(format!("assert.deepStrictEqual(result, {});", lit));
            } else {
                lines.push(format!("assert.strictEqual(result, {});", lit));
            }
        } else if val.is_array() || val.is_object() {
            lines.push(format!("expect(result).toEqual({});", lit));
        } else {
            lines.push(format!("expect(result).toBe({});", lit));
        }
        return lines;
    }

    if let Some(ref ty) = expected.expected_type {
        let lower = ty.trim().to_ascii_lowercase();
        match lower.as_str() {
            "string" | "number" | "boolean" | "function" => {
                lines.push(if is_node {
                    format!("assert.strictEqual(typeof result, {});", js_quote_str(&lower))
                } else {
                    format!("expect(typeof result).toBe({});", js_quote_str(&lower))
                });
            }
            "array" => {
                lines.push(if is_node {
                    "assert.ok(Array.isArray(result));".to_string()
                } else {
                    "expect(Array.isArray(result)).toBe(true);".to_string()
                });
            }
            "buffer" => {
                lines.push(if is_node {
                    "assert.ok(Buffer.isBuffer(result));".to_string()
                } else {
                    "expect(Buffer.isBuffer(result)).toBe(true);".to_string()
                });
            }
            "undefined" => {
                lines.push(if is_node {
                    "assert.strictEqual(result, undefined);".to_string()
                } else {
                    "expect(result).toBeUndefined();".to_string()
                });
            }
            "null" => {
                lines.push(if is_node {
                    "assert.strictEqual(result, null);".to_string()
                } else {
                    "expect(result).toBeNull();".to_string()
                });
            }
            "object" | "" => {
                lines.push(if is_node {
                    "assert.ok(result !== undefined);".to_string()
                } else {
                    "expect(result).toBeDefined();".to_string()
                });
            }
            _ => {
                let short = short_name_of(ty);
                if imported_symbols.contains(short) {
                    lines.push(if is_node {
                        format!("assert.ok(result instanceof {});", short)
                    } else {
                        format!("expect(result).toBeInstanceOf({});", short)
                    });
                } else {
                    lines.push(if is_node {
                        "assert.ok(result !== undefined);".to_string()
                    } else {
                        "expect(result).toBeDefined();".to_string()
                    });
                }
            }
        }
    } else {
        lines.push(if is_node {
            "assert.ok(true);".to_string()
        } else {
            "expect(true).toBe(true);".to_string()
        });
    }
    lines
}

fn contains_function_marker(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Array(arr) => arr.iter().any(contains_function_marker),
        serde_json::Value::Object(map) => {
            if let Some(t) = map.get("$type").and_then(|t| t.as_str()) {
                if t == "Function" || t == "Undefined" {
                    return true;
                }
            }
            map.values().any(contains_function_marker)
        }
        _ => false,
    }
}

fn escape_regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(
            ch,
            '\\' | '^' | '$' | '.' | '|' | '?' | '*' | '+' | '(' | ')' | '[' | ']' | '{' | '}'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{
        FixtureException, FixtureReturn, ScenarioMode, SeamConfig, SetupCall, SignatureDefinition,
        SourceMetadata,
    };
    use serde_json::json;

    fn sample_php_doc() -> ScenarioDocument {
        let mut fixtures = BTreeMap::new();
        fixtures.insert(
            "gateway_charge".to_string(),
            FixtureDefinition {
                target: "gateway.charge".to_string(),
                when_args: vec![json!(100)],
                returns: vec![FixtureReturn {
                    return_value: Some(json!("ok-1")),
                    exception: None,
                }],
                mutate_args: BTreeMap::new(),
                expect_calls: Some(1),
            },
        );
        ScenarioDocument {
            schema: None,
            schema_version: "1.0".to_string(),
            source: SourceMetadata {
                file: "src/Service/BillingService.php".to_string(),
                content_hash: "sha256:abc".to_string(),
                analyzer: "test".to_string(),
                dependencies: BTreeMap::new(),
            },
            fixtures,
            targets: vec![TargetDefinition {
                id: "App\\Service\\BillingService::bill".to_string(),
                kind: TargetKind::Method,
                signature: SignatureDefinition {
                    constructor_args: vec![ParameterDefinition {
                        name: "gateway".to_string(),
                        param_type: "App\\Service\\GatewayInterface".to_string(),
                        constraints: vec![],
                        default_value: None,
                    }],
                    parameters: vec![ParameterDefinition {
                        name: "amount".to_string(),
                        param_type: "int".to_string(),
                        constraints: vec![],
                        default_value: None,
                    }],
                    return_type: Some("string".to_string()),
                    ..Default::default()
                },
                detected_side_effects: vec![],
                metadata_keys: vec![],
                relational_constraints: vec![],
                sequential_mock_targets: vec![],
                has_catch_block: false,
                emitted_events: vec![],
                reads_props: vec![],
                writes_props: vec![],
                mock_call_hints: vec![],
                line_range: None,
                required_env_vars: vec![],
                required_constants: vec![],
                process_isolation: false,
                scenarios: vec![
                    ScenarioDefinition {
                        name: "bill_happy_path".to_string(),
                        mode: ScenarioMode::Recorded,
                        locked: false,
                        stale: false,
                        skipped: false,
                        skip_reason: None,
                        tags: vec![],
                        mocks: vec![MockReferenceOrInline::Reference {
                            reference: "#/fixtures/gateway_charge".to_string(),
                        }],
                        setup_calls: vec![],
                        post_calls: vec![],
                        invoke_returned_args: None,
                        factory: None,
                        concrete_class: None,
                        concrete_source_file: None,
                        constructor_overrides: BTreeMap::new(),
                        metadata_seeds: vec![],
                        seams: SeamConfig {
                            constants: BTreeMap::from([("BILLING_ENV".to_string(), json!("prod"))]),
                            env_vars: BTreeMap::from([("MODE".to_string(), "strict".to_string())]),
                            ..Default::default()
                        },
                        inputs: json!({ "amount": 100 }),
                        expected: ExpectedOutcome {
                            outcome: OutcomeKind::Return,
                            expected_type: Some("string".to_string()),
                            value: Some(json!("ok-1")),
                            exception_type: None,
                            message_contains: None,
                            expected_events: vec![],
                        },
                    },
                    ScenarioDefinition {
                        name: "bill_negative_throws".to_string(),
                        mode: ScenarioMode::Recorded,
                        locked: false,
                        stale: false,
                        skipped: false,
                        skip_reason: None,
                        tags: vec![],
                        mocks: vec![],
                        setup_calls: vec![SetupCall {
                            method: "enableStrict".to_string(),
                            args: vec![json!(true)],
                        }],
                        post_calls: vec![],
                        invoke_returned_args: None,
                        factory: None,
                        concrete_class: None,
                        concrete_source_file: None,
                        constructor_overrides: BTreeMap::new(),
                        metadata_seeds: vec![],
                        seams: SeamConfig::default(),
                        inputs: json!({ "amount": -5 }),
                        expected: ExpectedOutcome {
                            outcome: OutcomeKind::Exception,
                            expected_type: None,
                            value: None,
                            exception_type: Some("InvalidArgumentException".to_string()),
                            message_contains: Some("negative".to_string()),
                            expected_events: vec![],
                        },
                    },
                ],
            }],
        }
    }

    fn sample_ts_doc() -> ScenarioDocument {
        ScenarioDocument {
            schema: None,
            schema_version: "1.0".to_string(),
            source: SourceMetadata {
                file: "src/pricing.ts".to_string(),
                content_hash: "sha256:def".to_string(),
                analyzer: "test".to_string(),
                dependencies: BTreeMap::new(),
            },
            fixtures: BTreeMap::new(),
            targets: vec![TargetDefinition {
                id: "PricingService.quote".to_string(),
                kind: TargetKind::Method,
                signature: SignatureDefinition {
                    constructor_args: vec![ParameterDefinition {
                        name: "clock".to_string(),
                        param_type: "Clock".to_string(),
                        constraints: vec![],
                        default_value: None,
                    }],
                    parameters: vec![ParameterDefinition {
                        name: "base".to_string(),
                        param_type: "number".to_string(),
                        constraints: vec![],
                        default_value: None,
                    }],
                    return_type: Some("number".to_string()),
                    ..Default::default()
                },
                detected_side_effects: vec![],
                metadata_keys: vec![],
                relational_constraints: vec![],
                sequential_mock_targets: vec![],
                has_catch_block: false,
                emitted_events: vec![],
                reads_props: vec![],
                writes_props: vec![],
                mock_call_hints: vec![],
                line_range: None,
                required_env_vars: vec![],
                required_constants: vec![],
                process_isolation: false,
                scenarios: vec![ScenarioDefinition {
                    name: "quote_weekend".to_string(),
                    mode: ScenarioMode::Recorded,
                    locked: false,
                    stale: false,
                    skipped: false,
                    skip_reason: None,
                    tags: vec![],
                    mocks: vec![MockReferenceOrInline::Inline(FixtureDefinition {
                        target: "clock.now".to_string(),
                        when_args: vec![],
                        returns: vec![
                            FixtureReturn {
                                return_value: Some(json!(10)),
                                exception: None,
                            },
                            FixtureReturn {
                                return_value: None,
                                exception: Some(FixtureException {
                                    exception_type: "Error".to_string(),
                                    message: Some("clock failed".to_string()),
                                }),
                            },
                        ],
                        mutate_args: BTreeMap::new(),
                        expect_calls: Some(2),
                    })],
                    setup_calls: vec![],
                    post_calls: vec![],
                    invoke_returned_args: None,
                    factory: None,
                    concrete_class: None,
                    concrete_source_file: None,
                    constructor_overrides: BTreeMap::new(),
                    metadata_seeds: vec![],
                    seams: SeamConfig {
                        clock_iso: Some("2025-01-18T10:00:00Z".to_string()),
                        env_vars: BTreeMap::from([("DISCOUNT".to_string(), "10".to_string())]),
                        ..Default::default()
                    },
                    inputs: json!({ "base": 100 }),
                    expected: ExpectedOutcome {
                        outcome: OutcomeKind::Return,
                        expected_type: Some("number".to_string()),
                        value: Some(json!(90)),
                        exception_type: None,
                        message_contains: None,
                        expected_events: vec![],
                    },
                }],
            }],
        }
    }

    #[test]
    fn test_generate_phpunit_suite_from_ir() {
        let doc = sample_php_doc();
        let gen = TestSuiteGenerator::generate_for_document(
            &doc,
            TestFramework::PhpUnit,
            "tests/generated",
        )
        .expect("should generate PHPUnit suite");
        assert_eq!(gen.relative_path, "tests/generated/Service/BillingServiceTest.php");
        assert!(gen.content.contains("namespace Tests\\Generated\\Service;"));
        assert!(gen.content.contains("public function test_bill_happy_path(): void"));
        assert!(gen.content.contains("if (interface_exists(\\App\\Service\\GatewayInterface::class)"));
        assert!(gen.content.contains("$__mock_gateway_1 = $this->createMock(\\App\\Service\\GatewayInterface::class);"));
        assert!(gen.content.contains("->expects($this->exactly(1))->method('charge')->with(100)->willReturn('ok-1')"));
        assert!(gen.content.contains("define('BILLING_ENV', 'prod')"));
        assert!(gen.content.contains("$__instance->bill(100)"));
        assert!(gen.content.contains("$this->assertSame('ok-1', $__result);"));
        assert!(gen.content.contains("$this->expectException(\\InvalidArgumentException::class);"));
        assert!(gen.content.contains("$this->expectExceptionMessage('negative');"));
        assert!(gen.content.contains("$__next = $__instance->enableStrict(true);"));
        assert_eq!(php_fqcn_in_ns("RouterCollector", "Yiisoft\\Router\\Debug"), "\\Yiisoft\\Router\\Debug\\RouterCollector");
        assert_eq!(php_fqcn_in_ns("InvalidArgumentException", "Yiisoft\\Router\\Debug"), "\\InvalidArgumentException");
    }

    #[test]
    fn test_generate_js_and_ts_suites_from_ir() {
        let doc = sample_ts_doc();

        let vitest = TestSuiteGenerator::generate_for_document(&doc, TestFramework::Vitest, "tests/generated")
            .unwrap();
        assert_eq!(vitest.relative_path, "tests/generated/pricing.test.ts");
        assert!(vitest.content.contains("import { describe, it, expect, vi } from 'vitest';"));
        assert!(vitest.content.contains("import { PricingService } from '../../src/pricing';"));
        assert!(vitest.content.contains("vi.useFakeTimers();"));
        assert!(vitest.content.contains("vi.fn().mockReturnValueOnce(10).mockImplementationOnce(() => { throw new Error('clock failed'); })"));
        assert!(vitest.content.contains("const instance: any = new (PricingService as any)(stub_clock_0);"));
        assert!(vitest.content.contains("let result: any = await instance.quote(100);"));
        assert!(vitest.content.contains("expect(stub_clock_0.now).toHaveBeenCalledTimes(2);"));
        assert!(vitest.content.contains("expect(result).toBe(90);"));

        let jest_ts = TestSuiteGenerator::generate_for_document(&doc, TestFramework::JestTs, "tests/generated")
            .unwrap();
        assert!(jest_ts.content.contains("jest.fn().mockReturnValueOnce(10)"));
        assert!(jest_ts.content.contains("jest.useFakeTimers();"));

        let jest_js = TestSuiteGenerator::generate_for_document(&doc, TestFramework::JestJs, "tests/generated")
            .unwrap();
        assert_eq!(jest_js.relative_path, "tests/generated/pricing.test.js");
        assert!(jest_js.content.contains("const { PricingService } = require('../../src/pricing.ts');"));
        assert!(!jest_js.content.contains("as any"));

        let node = TestSuiteGenerator::generate_for_document(&doc, TestFramework::NodeTest, "tests/generated")
            .unwrap();
        assert_eq!(node.relative_path, "tests/generated/pricing.test.mjs");
        assert!(node.content.contains("import { describe, it, mock } from 'node:test';"));
        assert!(node.content.contains("mock.timers.enable({ apis: ['Date'], now: new Date('2025-01-18T10:00:00Z') });"));
        assert!(node.content.contains("assert.strictEqual(stub_clock_0.now.mock.callCount(), 2);"));
        assert!(node.content.contains("assert.strictEqual(result, 90);"));
    }

    #[test]
    fn test_framework_language_mismatch_returns_none() {
        let php_doc = sample_php_doc();
        assert!(TestSuiteGenerator::generate_for_document(
            &php_doc,
            TestFramework::Vitest,
            "tests/generated"
        )
        .is_none());

        let ts_doc = sample_ts_doc();
        assert!(TestSuiteGenerator::generate_for_document(
            &ts_doc,
            TestFramework::PhpUnit,
            "tests/generated"
        )
        .is_none());
    }
}
