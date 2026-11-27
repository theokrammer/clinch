//! Per-language behaviour behind a small trait so new languages plug in without touching the generate pipeline.
use std::fs;
use std::path::{Component, Path};

use autotest_core::{EntrypointScaffolder, LanguageProfile};

use crate::compute_relative_posix_path;
use crate::config::LanguageConfig;

pub trait LanguageDriver: Sync {
    fn name(&self) -> &'static str;
    fn profile(&self) -> LanguageProfile;
    fn extensions(&self) -> &'static [&'static str];
    fn matches_source_file(&self, rel_path: &str) -> bool;
    fn detect_project(&self, dir: &Path) -> bool;
    fn configure_init(&self, dir: &Path, cfg: &mut LanguageConfig);
    /// Test-runner bridge source for this language.
    fn bridge_code(&self, dir: &Path, lang_cfg: &LanguageConfig, scenario_dir: &str, hydrator_install: &str) -> String;
    /// Writes offline vendored hydrator runtime files into `tests/_autotest/` when supported.
    fn scaffold_vendored_hydrator(&self, _dir: &Path) -> anyhow::Result<()> {
        Ok(())
    }
    /// Human-readable reason why a source file yielded no targets.
    fn classify_empty_source(&self, content: &str) -> &'static str;
}

pub fn source_file_matches_extensions(rel_path: &str, extensions: &[String]) -> bool {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    extensions.iter().any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext))
}

fn bridge_depth(bridge_file: &str) -> usize {
    Path::new(bridge_file)
        .parent()
        .map(|p| {
            p.components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count()
        })
        .unwrap_or(1)
}

fn parse_json_file(path: &Path) -> Option<serde_json::Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn pkg_has_dep(pkg: &serde_json::Value, name: &str) -> bool {
    ["dependencies", "devDependencies", "peerDependencies"]
        .iter()
        .any(|sec| pkg.get(sec).and_then(|obj| obj.get(name)).is_some())
}

fn config_prefers_spec(content: &str) -> Option<bool> {
    if content.contains(".spec.") && !content.contains(".test.") {
        Some(true)
    } else if content.contains(".test.") && !content.contains(".spec.") {
        Some(false)
    } else if content.contains("(*.)spec") || content.contains("?(*.)spec") {
        Some(true)
    } else {
        None
    }
}

fn detect_ts_bridge_file(dir: &Path, uses_ts: bool, test_framework: &str) -> String {
    let jest_candidates = ["jest.config.ts", "jest.config.js", "jest.config.mjs"];
    let vitest_candidates = [
        "vitest.config.ts",
        "vitest.config.mts",
        "vitest.config.js",
        "vitest.config.mjs",
        "vite.config.ts",
    ];
    let has_storybook_vitest = vitest_candidates.iter().any(|c| {
        fs::read_to_string(dir.join(c))
            .map(|s| s.contains("storybookTest") || s.contains("@storybook/addon-vitest"))
            .unwrap_or(false)
    });
    let mut cfg_order: Vec<&str> = Vec::new();
    if test_framework == "jest" || has_storybook_vitest {
        cfg_order.extend_from_slice(&jest_candidates);
        cfg_order.extend_from_slice(&vitest_candidates);
    } else {
        cfg_order.extend_from_slice(&vitest_candidates);
        cfg_order.extend_from_slice(&jest_candidates);
    }
    cfg_order.push("package.json");

    let ext = if test_framework == "node" {
        "mjs"
    } else if uses_ts {
        "ts"
    } else {
        "js"
    };

    let base_dir = if dir.join("test").is_dir() && !dir.join("tests").is_dir() {
        "test"
    } else {
        "tests"
    };

    let mut suffix = "test";
    for candidate in &cfg_order {
        if let Ok(content) = fs::read_to_string(dir.join(candidate)) {
            if let Some(is_spec) = config_prefers_spec(&content) {
                suffix = if is_spec { "spec" } else { "test" };
                break;
            }
        }
    }

    let file_name = format!("autotest.bridge.{}.{}", suffix, ext);

    // If jest.config.* scopes `roots` to a single `<rootDir>/<subdir>` (e.g. `roots: ["<rootDir>/lambdas"]`),
    // place the generated bridge inside that directory so Jest discovers it by default.
    for jc in &jest_candidates {
        if let Ok(content) = fs::read_to_string(dir.join(jc)) {
            if let Ok(roots_re) = regex::Regex::new(
                r#"(?s)roots\s*:\s*\[\s*['"]<rootDir>/([A-Za-z0-9_.-]+)['"]\s*,?\s*\]"#,
            ) {
                if let Some(cap) = roots_re.captures(&content) {
                    let sub = &cap[1];
                    if dir.join(sub).is_dir() {
                        return format!("{}/{}", sub, file_name);
                    }
                }
            }
        }
    }

    format!("{}/{}", base_dir, file_name)
}

pub struct PhpDriver;
pub struct TypeScriptDriver;

fn collect_php_autoload_roots(dir: &Path) -> (Vec<String>, Vec<String>) {
    let mut roots = Vec::new();
    let mut excludes = Vec::new();
    let Some(composer) = parse_json_file(&dir.join("composer.json")) else {
        return (roots, excludes);
    };
    let Some(autoload) = composer.get("autoload") else {
        return (roots, excludes);
    };

    let mut push_root = |raw: &str| {
        let norm = raw.replace('\\', "/");
        let trimmed = norm.trim().trim_start_matches("./").trim_end_matches('/');
        let root_val = if trimmed.is_empty() { "." } else { trimmed };
        if matches!(root_val.to_ascii_lowercase().as_str(), "tests" | "test") {
            return;
        }
        if (root_val == "." || dir.join(root_val).is_dir()) && !roots.iter().any(|r| r == root_val) {
            roots.push(root_val.to_string());
        }
    };

    for section in ["psr-4", "psr-0"] {
        if let Some(map) = autoload.get(section).and_then(|v| v.as_object()) {
            for val in map.values() {
                if let Some(s) = val.as_str() {
                    push_root(s);
                } else if let Some(arr) = val.as_array() {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            push_root(s);
                        }
                    }
                }
            }
        }
    }
    if let Some(arr) = autoload.get("classmap").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                let norm = s.trim().trim_start_matches("./").trim_end_matches('/');
                if !norm.ends_with(".php") {
                    push_root(norm);
                }
            }
        }
    }
    if let Some(arr) = autoload.get("exclude-from-classmap").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                let norm = s.replace('\\', "/");
                let cleaned = norm.trim().trim_matches('/');
                if !cleaned.is_empty() && !excludes.iter().any(|e| e == cleaned) {
                    excludes.push(cleaned.to_string());
                }
            }
        }
    }
    roots.sort();
    excludes.sort();
    (roots, excludes)
}

fn detect_php_test_dir(dir: &Path) -> String {
    for cfg in ["phpunit.xml", "phpunit.xml.dist"] {
        if let Ok(content) = fs::read_to_string(dir.join(cfg)) {
            if let Ok(re) = regex::Regex::new(
                r"<testsuite[^>]*>[\s\S]*?<directory[^>]*>\s*(?:\./)?([A-Za-z0-9_.-]+)/?\s*</directory>",
            ) {
                if let Some(cap) = re.captures(&content) {
                    let cand = cap[1].trim();
                    if !cand.is_empty() && cand.eq_ignore_ascii_case("tests") || cand.eq_ignore_ascii_case("test") {
                        return cand.to_string();
                    }
                }
            }
        }
    }
    if dir.join("Tests").is_dir() && !dir.join("tests").is_dir() {
        "Tests".to_string()
    } else if dir.join("test").is_dir() && !dir.join("tests").is_dir() {
        "test".to_string()
    } else {
        "tests".to_string()
    }
}

/// Detects the installed PHPUnit major version from `vendor/composer/installed.json`,
/// falling back to `composer.json` constraints when vendor is not yet installed.
fn detect_phpunit_major(dir: &Path) -> Option<u32> {
    if let Some(v) = parse_json_file(&dir.join("vendor/composer/installed.json")) {
        if let Some(pkgs) = v.get("packages").and_then(|p| p.as_array()).or_else(|| v.as_array()) {
            for p in pkgs {
                if p.get("name").and_then(|n| n.as_str()) == Some("phpunit/phpunit") {
                    if let Some(ver) = p.get("version").and_then(|n| n.as_str()) {
                        if let Some(maj) = ver.trim_start_matches('v').split('.').next().and_then(|s| s.parse().ok()) {
                            return Some(maj);
                        }
                    }
                }
            }
        }
    }
    let composer = parse_json_file(&dir.join("composer.json"))?;
    for sec in ["require-dev", "require"] {
        if let Some(constraint) = composer
            .get(sec)
            .and_then(|m| m.get("phpunit/phpunit"))
            .and_then(|v| v.as_str())
        {
            if let Some(cap) = regex::Regex::new(r"\d+").ok().and_then(|re| re.find(constraint)) {
                if let Ok(maj) = cap.as_str().parse::<u32>() {
                    return Some(maj);
                }
            }
        }
    }
    None
}

fn dir_has_root_php_files(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.filter_map(|e| e.ok()).any(|e| {
        let p = e.path();
        if !p.is_file() {
            return false;
        }
        let fname = e.file_name().to_string_lossy().to_string();
        fname.to_ascii_lowercase().ends_with(".php")
            && !fname.ends_with("Test.php")
            && !fname.ends_with(".config.php")
            && fname != "phpunit-bootstrap.php"
    })
}

impl LanguageDriver for PhpDriver {
    fn name(&self) -> &'static str {
        "php"
    }
    fn profile(&self) -> LanguageProfile {
        LanguageProfile::php()
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["php"]
    }
    fn matches_source_file(&self, rel_path: &str) -> bool {
        let file_name = Path::new(rel_path).file_name().and_then(|s| s.to_str()).unwrap_or("");
        rel_path.to_ascii_lowercase().ends_with(".php") && !file_name.ends_with("Test.php")
    }
    fn detect_project(&self, dir: &Path) -> bool {
        if dir.join("composer.json").is_file() {
            return true;
        }
        !dir.join("package.json").is_file()
            && (dir_has_root_php_files(dir)
                || crate::dir_contains_source_files_with_exts(&dir.join("src"), &["php"])
                || crate::dir_contains_source_files_with_exts(&dir.join("app"), &["php"]))
    }
    fn configure_init(&self, dir: &Path, cfg: &mut LanguageConfig) {
        let (autoload_roots, excludes) = collect_php_autoload_roots(dir);
        if !autoload_roots.is_empty() {
            cfg.source_roots = autoload_roots;
        } else if dir.join("src").is_dir() {
            cfg.source_roots = vec!["src".to_string()];
        } else if dir.join("app").is_dir() {
            cfg.source_roots = vec!["app".to_string()];
        } else if dir_has_root_php_files(dir) {
            cfg.source_roots = vec![".".to_string()];
        }
        for ex in excludes {
            if !cfg.exclude_paths.iter().any(|p| p == &ex) {
                cfg.exclude_paths.push(ex);
            }
        }
        let test_dir = detect_php_test_dir(dir);
        cfg.bridge_file = format!("{}/AutotestBridgeTest.php", test_dir);
    }
    fn bridge_code(&self, dir: &Path, lang_cfg: &LanguageConfig, scenario_dir: &str, hydrator_install: &str) -> String {
        let vendored = hydrator_install == "vendor";
        let depth = bridge_depth(&lang_cfg.bridge_file);
        let bridge_parent = Path::new(&lang_cfg.bridge_file).parent().unwrap_or_else(|| Path::new(""));
        let rel_php = compute_relative_posix_path(bridge_parent, Path::new("tests/_autotest/php/autoload.php"));
        let is_legacy = detect_phpunit_major(dir).map(|m| m < 10).unwrap_or(false);
        if vendored {
            let code = EntrypointScaffolder::generate_phpunit_bridge_vendored_with_depth(
                scenario_dir,
                &rel_php,
                depth,
            );
            if is_legacy {
                code.replace(
                    "#[DataProvider('scenarioProvider')]",
                    "/**\n     * @dataProvider scenarioProvider\n     */",
                )
            } else {
                code
            }
        } else if is_legacy {
            EntrypointScaffolder::generate_phpunit_bridge_legacy_with_depth(scenario_dir, depth)
        } else {
            EntrypointScaffolder::generate_phpunit_bridge_with_depth(scenario_dir, depth)
        }
    }
    fn scaffold_vendored_hydrator(&self, dir: &Path) -> anyhow::Result<()> {
        let php_dir = dir.join("tests/_autotest/php");
        fs::create_dir_all(&php_dir)?;
        for (name, content) in crate::EMBEDDED_PHP_HYDRATOR_FILES {
            fs::write(php_dir.join(name), content)?;
        }
        let autoload = "<?php\ndeclare(strict_types=1);\n\n\
require_once __DIR__ . '/Loader.php';\n\
require_once __DIR__ . '/DtoHydrator.php';\n\
require_once __DIR__ . '/MockBinder.php';\n\
require_once __DIR__ . '/TargetInvoker.php';\n\
require_once __DIR__ . '/OutcomeAsserter.php';\n\
require_once __DIR__ . '/RecorderHook.php';\n\
require_once __DIR__ . '/SeamController.php';\n\
require_once __DIR__ . '/AutotestHydrator.php';\n";
        fs::write(php_dir.join("autoload.php"), autoload)?;
        Ok(())
    }
    fn classify_empty_source(&self, content: &str) -> &'static str {
        let has_class = content.contains("class ");
        if !has_class && content.contains("interface ") {
            "interface only (not directly executable)"
        } else if !has_class && content.contains("trait ") {
            "trait only (not directly executable)"
        } else if !has_class && content.contains("enum ") {
            "enum only (no testable methods)"
        } else if content.contains("abstract class ") {
            "abstract class (no concrete public methods)"
        } else if has_class {
            "class with no public non-magic methods (e.g. exception/DTO/marker class)"
        } else {
            "no extractable classes or functions"
        }
    }
}

impl LanguageDriver for TypeScriptDriver {
    fn name(&self) -> &'static str {
        "typescript"
    }
    fn profile(&self) -> LanguageProfile {
        LanguageProfile::typescript()
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["ts", "tsx", "js", "mjs", "cjs", "mts", "cts", "jsx"]
    }
    fn matches_source_file(&self, rel_path: &str) -> bool {
        let file_name = Path::new(rel_path).file_name().and_then(|s| s.to_str()).unwrap_or("");
        let ext = Path::new(rel_path).extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        self.extensions().contains(&ext.as_str())
            && !file_name.ends_with(".d.ts")
            && !file_name.contains(".test.")
            && !file_name.contains(".spec.")
            && !file_name.contains(".min.")
    }
    fn detect_project(&self, dir: &Path) -> bool {
        if !dir.join("package.json").is_file() {
            return false;
        }
        if !dir.join("composer.json").is_file() {
            return true;
        }
        if dir.join("tsconfig.json").is_file() {
            return true;
        }
        if let Some(pkg) = parse_json_file(&dir.join("package.json")) {
            if pkg_has_dep(&pkg, "vitest")
                || pkg_has_dep(&pkg, "jest")
                || pkg_has_dep(&pkg, "ts-jest")
            {
                return true;
            }
        }
        let js_exts = ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];
        ["src", "lib", "lambdas", "renderer", "packages", "pkgs", "assets/js"]
            .iter()
            .any(|sub| crate::dir_contains_source_files_with_exts(&dir.join(sub), &js_exts))
    }
    fn configure_init(&self, dir: &Path, cfg: &mut LanguageConfig) {
        let detected_roots = crate::detect_source_roots(dir);
        if !detected_roots.is_empty() {
            cfg.source_roots = detected_roots;
        }
        let vitest_cfgs = [
            "vitest.config.ts",
            "vitest.config.mts",
            "vitest.config.js",
            "vitest.config.mjs",
        ];
        let jest_cfgs = ["jest.config.ts", "jest.config.js", "jest.config.mjs"];
        let has_jest_cfg = jest_cfgs.iter().any(|c| dir.join(c).is_file());
        let has_vitest_cfg = vitest_cfgs.iter().any(|c| dir.join(c).is_file());
        let storybook_only_vitest = has_jest_cfg
            && vitest_cfgs.iter().any(|c| {
                fs::read_to_string(dir.join(c))
                    .map(|s| s.contains("storybookTest") || s.contains("@storybook/addon-vitest"))
                    .unwrap_or(false)
            });

        let pkg = parse_json_file(&dir.join("package.json"));
        let has_vitest_dep = pkg.as_ref().is_some_and(|p| pkg_has_dep(p, "vitest"));
        let has_jest_dep = pkg
            .as_ref()
            .is_some_and(|p| pkg_has_dep(p, "jest") || pkg_has_dep(p, "ts-jest"));
        let test_script = pkg
            .as_ref()
            .and_then(|p| p.get("scripts"))
            .and_then(|s| s.get("test"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let has_tsconfig = dir.join("tsconfig.json").is_file();
        cfg.tsconfig = if has_tsconfig {
            Some("tsconfig.json".to_string())
        } else {
            None
        };
        let uses_ts = has_tsconfig
            || pkg.as_ref().is_some_and(|p| {
                pkg_has_dep(p, "typescript")
                    || pkg_has_dep(p, "ts-jest")
                    || pkg_has_dep(p, "tsx")
            });

        if (has_vitest_dep || (has_vitest_cfg && !storybook_only_vitest) || test_script.contains("vitest"))
            && !storybook_only_vitest
        {
            cfg.test_framework = "vitest".to_string();
        } else if has_jest_dep || has_jest_cfg || test_script.contains("jest") {
            cfg.test_framework = "jest".to_string();
        } else {
            cfg.test_framework = "node".to_string();
        }
        cfg.bridge_file = detect_ts_bridge_file(dir, uses_ts, &cfg.test_framework);
    }
    fn bridge_code(&self, _dir: &Path, lang_cfg: &LanguageConfig, scenario_dir: &str, hydrator_install: &str) -> String {
        let vendored = hydrator_install == "vendor";
        let depth = bridge_depth(&lang_cfg.bridge_file);
        let bridge_parent = Path::new(&lang_cfg.bridge_file).parent().unwrap_or_else(|| Path::new(""));
        let fw = lang_cfg.test_framework.to_lowercase();
        let rel_js = compute_relative_posix_path(bridge_parent, Path::new("tests/_autotest/js/index.js"));
        if fw == "node" {
            if vendored {
                EntrypointScaffolder::generate_node_bridge_vendored_with_depth(scenario_dir, &rel_js, depth)
            } else {
                EntrypointScaffolder::generate_node_bridge_with_depth(scenario_dir, depth)
            }
        } else if fw == "jest"
            && (lang_cfg.bridge_file.ends_with(".js") || lang_cfg.bridge_file.ends_with(".cjs"))
        {
            if vendored {
                EntrypointScaffolder::generate_jest_js_bridge_vendored_with_depth(scenario_dir, &rel_js, depth)
            } else {
                EntrypointScaffolder::generate_jest_js_bridge_with_depth(scenario_dir, depth)
            }
        } else if vendored {
            EntrypointScaffolder::generate_ts_bridge_vendored_with_depth(
                scenario_dir,
                fw == "vitest",
                &rel_js,
                depth,
            )
        } else {
            EntrypointScaffolder::generate_ts_bridge_with_depth(scenario_dir, fw == "vitest", depth)
        }
    }
    fn scaffold_vendored_hydrator(&self, dir: &Path) -> anyhow::Result<()> {
        let js_dir = dir.join("tests/_autotest/js");
        fs::create_dir_all(&js_dir)?;
        for (name, content) in crate::EMBEDDED_JS_HYDRATOR_FILES {
            fs::write(js_dir.join(name), content)?;
        }
        // Explicitly mark vendored JS hydrator directory as CommonJS so root `"type": "module"` projects can `require()` it.
        let pkg_json = r#"{
  "name": "@autotest/jest-vendored",
  "private": true,
  "type": "commonjs",
  "main": "index.js"
}
"#;
        fs::write(js_dir.join("package.json"), pkg_json)?;
        Ok(())
    }
    fn classify_empty_source(&self, content: &str) -> &'static str {
        if !content.contains("class ") && !content.contains("function ") && !content.contains("=>") {
            if content.contains("interface ") || content.contains("type ") {
                "type/interface definitions only"
            } else if content.contains("export *") || content.contains("export {") {
                "re-export / barrel file"
            } else {
                "no extractable public classes or functions"
            }
        } else {
            "no extractable public classes or functions"
        }
    }
}

pub struct LanguageRegistry;

static PHP: PhpDriver = PhpDriver;
static TS: TypeScriptDriver = TypeScriptDriver;

impl LanguageRegistry {
    pub fn driver_for(lang_name: &str) -> Option<&'static dyn LanguageDriver> {
        match lang_name.trim().to_ascii_lowercase().as_str() {
            "php" => Some(&PHP),
            "typescript" | "javascript" | "ts" | "js" => Some(&TS),
            _ => None,
        }
    }

    pub fn profile_for(lang_name: &str) -> LanguageProfile {
        LanguageProfile::from_lang_name(lang_name)
    }

    pub fn driver_for_file(rel_path: &str) -> Option<&'static dyn LanguageDriver> {
        Self::all().into_iter().find(|d| d.matches_source_file(rel_path))
    }

    pub fn all() -> [&'static dyn LanguageDriver; 2] {
        [&PHP, &TS]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_routes_languages_and_classifies_empty_sources() {
        assert_eq!(LanguageRegistry::driver_for("javascript").unwrap().name(), "typescript");
        assert_eq!(LanguageRegistry::driver_for("php").unwrap().name(), "php");
        assert!(LanguageRegistry::driver_for("python").is_none());
        assert_eq!(
            LanguageRegistry::profile_for("python").id,
            autotest_core::LangId::Custom("python".to_string())
        );
        assert_eq!(LanguageRegistry::driver_for_file("src/App.php").unwrap().name(), "php");
        assert_eq!(LanguageRegistry::driver_for_file("src/index.ts").unwrap().name(), "typescript");
        assert!(LanguageRegistry::driver_for_file("src/app.py").is_none());
        assert_eq!(LanguageRegistry::all().len(), 2);
        assert_eq!(
            PhpDriver.classify_empty_source("<?php interface A {}"),
            "interface only (not directly executable)"
        );
        assert_eq!(TypeScriptDriver.classify_empty_source("export * from './a'"), "re-export / barrel file");
    }

    #[test]
    fn ts_configure_init_prefers_jest_over_storybook_vitest_and_respects_roots() {
        let tmp = std::env::temp_dir().join(format!("autotest-ld-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("lambdas")).unwrap();
        fs::write(
            tmp.join("package.json"),
            r#"{"devDependencies":{"jest":"30.0.0","vitest":"4.0.0","typescript":"5.9.0"}}"#,
        )
        .unwrap();
        fs::write(
            tmp.join("vitest.config.ts"),
            "import { storybookTest } from '@storybook/addon-vitest/vitest-plugin';",
        )
        .unwrap();
        fs::write(
            tmp.join("jest.config.js"),
            r#"module.exports = { roots: ["<rootDir>/lambdas"], testMatch: ["**/*.spec.ts"] };"#,
        )
        .unwrap();
        let mut cfg = LanguageConfig::default();
        TypeScriptDriver.configure_init(&tmp, &mut cfg);
        assert_eq!(cfg.source_roots, vec!["lambdas".to_string()]);
        assert_eq!(cfg.test_framework, "jest");
        assert_eq!(cfg.bridge_file, "lambdas/autotest.bridge.spec.ts");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn php_configure_init_reads_composer_autoload_phpunit_xml_and_version() {
        let tmp = std::env::temp_dir().join(format!("autotest-php-ld-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("Tests")).unwrap();
        fs::write(
            tmp.join("composer.json"),
            r#"{
              "require-dev": { "phpunit/phpunit": "^9.6.39" },
              "autoload": {
                "psr-4": { "Symfony\\Component\\HttpFoundation\\": "" },
                "exclude-from-classmap": [ "/Tests/" ]
              }
            }"#,
        )
        .unwrap();
        fs::write(
            tmp.join("phpunit.xml.dist"),
            r#"<phpunit><testsuites><testsuite name="Test Suite"><directory>./Tests/</directory></testsuite></testsuites></phpunit>"#,
        )
        .unwrap();
        let mut cfg = LanguageConfig::default();
        PhpDriver.configure_init(&tmp, &mut cfg);
        assert_eq!(cfg.source_roots, vec!["."]);
        assert_eq!(cfg.exclude_paths, vec!["Tests"]);
        assert_eq!(cfg.bridge_file, "Tests/AutotestBridgeTest.php");
        assert_eq!(detect_phpunit_major(&tmp), Some(9));

        // Build-only package.json alongside composer.json does not falsely enable TypeScript
        fs::write(tmp.join("package.json"), r#"{"devDependencies":{"esbuild":"^0.20.0"}}"#).unwrap();
        assert!(PhpDriver.detect_project(&tmp));
        assert!(!TypeScriptDriver.detect_project(&tmp));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn js_configure_init_clears_tsconfig_and_avoids_substring_false_positives() {
        let tmp = std::env::temp_dir().join(format!("autotest-js-ld-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("test")).unwrap();
        fs::write(
            tmp.join("package.json"),
            r#"{"devDependencies":{"eslint-plugin-jest":"28.0.0","@storybook/addon-vitest":"1.0.0"}}"#,
        )
        .unwrap();
        let mut cfg = LanguageConfig::default();
        cfg.tsconfig = Some("tsconfig.json".to_string());
        TypeScriptDriver.configure_init(&tmp, &mut cfg);
        assert_eq!(cfg.tsconfig, None);
        assert_eq!(cfg.test_framework, "node");
        assert_eq!(cfg.bridge_file, "test/autotest.bridge.test.mjs");

        // Now add real jest + js tests -> picks test/autotest.bridge.test.js with tsconfig = None
        fs::write(
            tmp.join("package.json"),
            r#"{"devDependencies":{"jest":"29.7.0"}}"#,
        )
        .unwrap();
        TypeScriptDriver.configure_init(&tmp, &mut cfg);
        assert_eq!(cfg.tsconfig, None);
        assert_eq!(cfg.test_framework, "jest");
        assert_eq!(cfg.bridge_file, "test/autotest.bridge.test.js");

        let _ = fs::remove_dir_all(&tmp);
    }
}
