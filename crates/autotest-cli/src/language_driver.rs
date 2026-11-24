//! Per-language behaviour behind a small trait so new languages plug in without touching the generate pipeline.
use std::fs;
use std::path::Path;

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

fn detect_ts_bridge_file(dir: &Path) -> String {
    let config_candidates = [
        "vitest.config.ts",
        "vitest.config.mts",
        "vitest.config.js",
        "vitest.config.mjs",
        "vite.config.ts",
        "jest.config.ts",
        "jest.config.js",
        "jest.config.mjs",
        "package.json",
    ];
    for candidate in &config_candidates {
        let path = dir.join(candidate);
        if let Ok(content) = fs::read_to_string(&path) {
            if content.contains(".spec.") && !content.contains(".test.") {
                return "tests/autotest.bridge.spec.ts".to_string();
            }
        }
    }
    "tests/autotest.bridge.test.ts".to_string()
}

pub struct PhpDriver;
pub struct TypeScriptDriver;

/// Detects the installed PHPUnit major version from `vendor/composer/installed.json`.
fn detect_phpunit_major(dir: &Path) -> Option<u32> {
    let raw = fs::read_to_string(dir.join("vendor/composer/installed.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let pkgs = v.get("packages").and_then(|p| p.as_array()).or_else(|| v.as_array())?;
    for p in pkgs {
        if p.get("name").and_then(|n| n.as_str()) == Some("phpunit/phpunit") {
            let ver = p.get("version").and_then(|n| n.as_str())?;
            return ver.trim_start_matches('v').split('.').next()?.parse().ok();
        }
    }
    None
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
        dir.join("composer.json").exists()
    }
    fn configure_init(&self, dir: &Path, cfg: &mut LanguageConfig) {
        if dir.join("src").exists() {
            cfg.source_roots = vec!["src".to_string()];
        } else if dir.join("app").exists() {
            cfg.source_roots = vec!["app".to_string()];
        }
    }
    fn bridge_code(&self, dir: &Path, lang_cfg: &LanguageConfig, scenario_dir: &str, hydrator_install: &str) -> String {
        let vendored = hydrator_install == "vendor";
        let bridge_parent = Path::new(&lang_cfg.bridge_file).parent().unwrap_or_else(|| Path::new(""));
        let rel_php = compute_relative_posix_path(bridge_parent, Path::new("tests/_autotest/php/autoload.php"));
        let is_legacy = detect_phpunit_major(dir).map(|m| m < 10).unwrap_or(false);
        if vendored {
            let code = EntrypointScaffolder::generate_phpunit_bridge_vendored(scenario_dir, &rel_php);
            if is_legacy {
                code.replace(
                    "#[DataProvider('scenarioProvider')]",
                    "/**\n     * @dataProvider scenarioProvider\n     */",
                )
            } else {
                code
            }
        } else if is_legacy {
            EntrypointScaffolder::generate_phpunit_bridge_legacy(scenario_dir)
        } else {
            EntrypointScaffolder::generate_phpunit_bridge(scenario_dir)
        }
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
        dir.join("package.json").exists()
    }
    fn configure_init(&self, dir: &Path, cfg: &mut LanguageConfig) {
        let detected_roots = crate::detect_source_roots(dir);
        if !detected_roots.is_empty() {
            cfg.source_roots = detected_roots;
        }
        if let Ok(pkg_str) = fs::read_to_string(dir.join("package.json")) {
            if pkg_str.contains("\"vitest\"") {
                cfg.test_framework = "vitest".to_string();
                cfg.bridge_file = detect_ts_bridge_file(dir);
            } else if pkg_str.contains("\"jest\"") {
                cfg.test_framework = "jest".to_string();
                let uses_ts = pkg_str.contains("\"typescript\"") || pkg_str.contains("ts-jest");
                cfg.bridge_file = if uses_ts {
                    detect_ts_bridge_file(dir)
                } else if dir.join("test").is_dir() && !dir.join("tests").is_dir() {
                    "test/autotest.bridge.test.js".to_string()
                } else {
                    "tests/autotest.bridge.test.js".to_string()
                };
            } else {
                cfg.test_framework = "node".to_string();
                cfg.bridge_file = "tests/autotest.bridge.test.mjs".to_string();
            }
        } else {
            cfg.bridge_file = detect_ts_bridge_file(dir);
        }
    }
    fn bridge_code(&self, _dir: &Path, lang_cfg: &LanguageConfig, scenario_dir: &str, hydrator_install: &str) -> String {
        let vendored = hydrator_install == "vendor";
        let bridge_parent = Path::new(&lang_cfg.bridge_file).parent().unwrap_or_else(|| Path::new(""));
        let fw = lang_cfg.test_framework.to_lowercase();
        let rel_js = compute_relative_posix_path(bridge_parent, Path::new("tests/_autotest/js/index.js"));
        if fw == "node" {
            if vendored {
                EntrypointScaffolder::generate_node_bridge_vendored(scenario_dir, &rel_js)
            } else {
                EntrypointScaffolder::generate_node_bridge(scenario_dir)
            }
        } else if fw == "jest"
            && (lang_cfg.bridge_file.ends_with(".js") || lang_cfg.bridge_file.ends_with(".cjs"))
        {
            if vendored {
                EntrypointScaffolder::generate_jest_js_bridge_vendored(scenario_dir, &rel_js)
            } else {
                EntrypointScaffolder::generate_jest_js_bridge(scenario_dir)
            }
        } else if vendored {
            EntrypointScaffolder::generate_ts_bridge_vendored(scenario_dir, fw == "vitest", &rel_js)
        } else {
            EntrypointScaffolder::generate_ts_bridge(scenario_dir, fw == "vitest")
        }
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
}
