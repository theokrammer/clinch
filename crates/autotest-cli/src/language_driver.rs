//! Per-language behaviour behind a small trait so new languages plug in without touching the generate pipeline.
use std::fs;
use std::path::Path;

use autotest_core::{EntrypointScaffolder, LanguageProfile};

use crate::compute_relative_posix_path;
use crate::config::LanguageConfig;

pub trait LanguageDriver: Sync {
    fn name(&self) -> &'static str;
    fn profile(&self) -> LanguageProfile;
    /// Test-runner bridge source for this language.
    fn bridge_code(&self, dir: &Path, lang_cfg: &LanguageConfig, scenario_dir: &str, hydrator_install: &str) -> String;
    /// Human-readable reason why a source file yielded no targets.
    fn classify_empty_source(&self, content: &str) -> &'static str;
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
    /// `typescript` / `javascript` share a driver; unknown names fall back to PHP only for `php`.
    pub fn driver_for(lang_name: &str) -> &'static dyn LanguageDriver {
        match lang_name {
            "typescript" | "javascript" => &TS,
            _ => &PHP,
        }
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
        assert_eq!(LanguageRegistry::driver_for("javascript").name(), "typescript");
        assert_eq!(LanguageRegistry::driver_for("php").name(), "php");
        assert_eq!(LanguageRegistry::all().len(), 2);
        assert_eq!(
            PhpDriver.classify_empty_source("<?php interface A {}"),
            "interface only (not directly executable)"
        );
        assert_eq!(TypeScriptDriver.classify_empty_source("export * from './a'"), "re-export / barrel file");
    }
}
