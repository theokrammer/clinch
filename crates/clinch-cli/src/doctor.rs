use std::fs;
use std::path::Path;
use std::process::Command;

use serde::Serialize;

use crate::config::{ClinchConfig, LanguageConfig};
use crate::language_driver::{self, LanguageRegistry};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    pub scope: String,
    pub check: String,
    pub status: CheckStatus,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn has_errors(&self) -> bool {
        self.checks.iter().any(|c| c.status == CheckStatus::Error)
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let mut ok = 0;
        let mut warn = 0;
        let mut err = 0;
        for c in &self.checks {
            match c.status {
                CheckStatus::Ok => ok += 1,
                CheckStatus::Warn => warn += 1,
                CheckStatus::Error => err += 1,
            }
        }
        (ok, warn, err)
    }
}

/// Detects the JS package manager used in `dir` from lockfiles / pnpm store.
pub fn detect_js_package_manager(dir: &Path) -> &'static str {
    if dir.join("pnpm-lock.yaml").is_file() || dir.join("node_modules/.pnpm").is_dir() {
        "pnpm"
    } else if dir.join("yarn.lock").is_file() {
        "yarn"
    } else {
        "npm"
    }
}

fn format_js_install_cmd(pm: &str, dev_pkg: &str) -> String {
    match pm {
        "pnpm" => format!("pnpm add -D {}", dev_pkg),
        "yarn" => format!("yarn add -D {}", dev_pkg),
        _ => format!("npm install --save-dev {}", dev_pkg),
    }
}

fn read_pkg_version(pkg_json: &Path) -> Option<String> {
    let raw = fs::read_to_string(pkg_json).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    val.get("version")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
}

fn major_version(ver: &str) -> Option<u32> {
    ver.trim()
        .trim_start_matches(['v', '^', '~', '=', '>'])
        .split('.')
        .next()
        .and_then(|s| s.parse().ok())
}

fn command_in_path(program: &str) -> bool {
    if let Ok(path_var) = std::env::var("PATH") {
        for segment in std::env::split_paths(&path_var) {
            let cand = segment.join(program);
            if cand.is_file() {
                return true;
            }
        }
    }
    false
}

fn detect_php_extensions_if_available() -> Option<(bool, bool)> {
    let out = Command::new("php").arg("-m").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut has_pcov = false;
    let mut has_xdebug = false;
    for line in stdout.lines() {
        let t = line.trim().to_ascii_lowercase();
        if t == "pcov" {
            has_pcov = true;
        } else if t == "xdebug" {
            has_xdebug = true;
        }
    }
    Some((has_pcov, has_xdebug))
}

fn load_doctor_config(dir: &Path) -> anyhow::Result<(ClinchConfig, bool)> {
    let has_toml = dir.join("clinch.toml").is_file();
    if has_toml {
        return Ok((ClinchConfig::load_from_dir(dir)?, true));
    }
    let mut config = ClinchConfig::default();
    let mut detected_names: Vec<&'static str> = Vec::new();
    for driver in LanguageRegistry::all() {
        if driver.detect_project(dir) {
            detected_names.push(driver.name());
            if let Some(cfg) = config.languages.get_mut(driver.name()) {
                driver.configure_init(dir, cfg);
            }
        }
    }
    if !detected_names.is_empty() {
        config
            .languages
            .retain(|k, cfg| detected_names.contains(&k.as_str()) || !cfg.extensions.is_empty());
    }
    Ok((config, false))
}

fn count_scenario_files_and_flags(scenario_dir: &Path) -> (usize, usize, usize, usize) {
    let mut files = 0usize;
    let mut targets = 0usize;
    let mut isolated_targets = 0usize;
    let mut skipped_scenarios = 0usize;
    if !scenario_dir.is_dir() {
        return (0, 0, 0, 0);
    }
    for entry in walkdir::WalkDir::new(scenario_dir)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".clinch.json") || name.contains(".staging.") {
            continue;
        }
        files += 1;
        if let Ok(raw) = fs::read_to_string(p) {
            if let Ok(doc) = serde_json::from_str::<clinch_core::ScenarioDocument>(&raw) {
                for t in &doc.targets {
                    targets += 1;
                    if t.process_isolation {
                        isolated_targets += 1;
                    }
                    for s in &t.scenarios {
                        if s.skipped {
                            skipped_scenarios += 1;
                        }
                    }
                }
            }
        }
    }
    (files, targets, isolated_targets, skipped_scenarios)
}

fn check_php_environment(dir: &Path, lang_cfg: &LanguageConfig, isolated_targets: usize) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();
    match Command::new("php").arg("-v").output() {
        Ok(out) if out.status.success() => {
            let line = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("php")
                .trim()
                .to_string();
            checks.push(DoctorCheck {
                scope: "php".to_string(),
                check: "php_binary".to_string(),
                status: CheckStatus::Ok,
                message: line,
                fix: None,
            });
        }
        _ => {
            checks.push(DoctorCheck {
                scope: "php".to_string(),
                check: "php_binary".to_string(),
                status: CheckStatus::Error,
                message: "`php` binary not found or failed to execute".to_string(),
                fix: Some("Install PHP CLI and ensure `php` is in PATH".to_string()),
            });
        }
    }

    let local_phpunit = dir.join("vendor/bin/phpunit");
    if local_phpunit.is_file() {
        let ver_note = language_driver::detect_phpunit_major(dir)
            .map(|m| format!("vendor/bin/phpunit present (major v{})", m))
            .unwrap_or_else(|| "vendor/bin/phpunit present".to_string());
        checks.push(DoctorCheck {
            scope: "php".to_string(),
            check: "phpunit".to_string(),
            status: CheckStatus::Ok,
            message: ver_note,
            fix: None,
        });
    } else if command_in_path("phpunit") {
        checks.push(DoctorCheck {
            scope: "php".to_string(),
            check: "phpunit".to_string(),
            status: CheckStatus::Ok,
            message: "Using global `phpunit` from PATH".to_string(),
            fix: None,
        });
    } else {
        checks.push(DoctorCheck {
            scope: "php".to_string(),
            check: "phpunit".to_string(),
            status: CheckStatus::Error,
            message: "PHPUnit not found (expected vendor/bin/phpunit or `phpunit` in PATH)".to_string(),
            fix: Some("composer require --dev phpunit/phpunit".to_string()),
        });
    }

    if let Some((has_pcov, has_xdebug)) = detect_php_extensions_if_available() {
        if has_pcov || has_xdebug {
            let mut drivers = Vec::new();
            if has_pcov {
                drivers.push("pcov");
            }
            if has_xdebug {
                drivers.push("xdebug");
            }
            checks.push(DoctorCheck {
                scope: "php".to_string(),
                check: "coverage_driver".to_string(),
                status: CheckStatus::Ok,
                message: format!("Available coverage extensions: {}", drivers.join(", ")),
                fix: None,
            });
        } else {
            checks.push(DoctorCheck {
                scope: "php".to_string(),
                check: "coverage_driver".to_string(),
                status: CheckStatus::Warn,
                message: "Neither PCOV nor Xdebug PHP extension detected (`clinch test` coverage disabled)".to_string(),
                fix: Some("Install php-pcov and/or php-xdebug (or pass `--no-coverage`)".to_string()),
            });
        }
    }

    if isolated_targets > 0 && !lang_cfg.process_isolation {
        checks.push(DoctorCheck {
            scope: "php".to_string(),
            check: "process_isolation".to_string(),
            status: CheckStatus::Ok,
            message: format!(
                "{} target(s) call exit()/die() — Clinch will isolate them automatically",
                isolated_targets
            ),
            fix: None,
        });
    }

    checks
}

fn vitest_plugin_version_check(dir: &Path, pm: &str) -> DoctorCheck {
    let vitest_ver = read_pkg_version(&dir.join("node_modules/vitest/package.json"));
    let v8_ver = read_pkg_version(&dir.join("node_modules/@vitest/coverage-v8/package.json"));
    let ist_ver = read_pkg_version(&dir.join("node_modules/@vitest/coverage-istanbul/package.json"));

    let Some(ref v_ver) = vitest_ver else {
        return DoctorCheck {
            scope: "typescript".to_string(),
            check: "vitest_coverage_plugin".to_string(),
            status: CheckStatus::Warn,
            message: "vitest/package.json version could not be inspected".to_string(),
            fix: None,
        };
    };
    let v_major = major_version(v_ver);
    let installed_plugin = v8_ver
        .as_ref()
        .map(|v| ("@vitest/coverage-v8", v.clone()))
        .or_else(|| ist_ver.as_ref().map(|v| ("@vitest/coverage-istanbul", v.clone())));

    match installed_plugin {
        Some((pkg, p_ver)) => {
            let p_major = major_version(&p_ver);
            if v_major.is_some() && p_major.is_some() && v_major != p_major {
                let target_spec = format!("{}@{}", pkg, v_ver);
                DoctorCheck {
                    scope: "typescript".to_string(),
                    check: "vitest_coverage_plugin".to_string(),
                    status: CheckStatus::Error,
                    message: format!(
                        "Major version mismatch: vitest is {} but {} is {}",
                        v_ver, pkg, p_ver
                    ),
                    fix: Some(format_js_install_cmd(pm, &target_spec)),
                }
            } else {
                DoctorCheck {
                    scope: "typescript".to_string(),
                    check: "vitest_coverage_plugin".to_string(),
                    status: CheckStatus::Ok,
                    message: format!("vitest {} + {} {}", v_ver, pkg, p_ver),
                    fix: None,
                }
            }
        }
        None => {
            let target_spec = format!("@vitest/coverage-v8@{}", v_ver);
            DoctorCheck {
                scope: "typescript".to_string(),
                check: "vitest_coverage_plugin".to_string(),
                status: CheckStatus::Warn,
                message: format!(
                    "No Vitest coverage plugin (@vitest/coverage-v8 or @vitest/coverage-istanbul) found for vitest {}",
                    v_ver
                ),
                fix: Some(format_js_install_cmd(pm, &target_spec)),
            }
        }
    }
}

fn tsconfig_requires_js_dts(dir: &Path, lang_cfg: &LanguageConfig) -> bool {
    let ts_rel = lang_cfg.tsconfig.as_deref().unwrap_or("tsconfig.json");
    let ts_path = dir.join(ts_rel);
    if !ts_path.is_file() {
        return false;
    }
    let Ok(raw) = fs::read_to_string(&ts_path) else {
        return false;
    };
    raw.contains("\"strict\"") && !raw.contains("\"allowJs\": true")
}

fn check_js_environment(dir: &Path, config: &ClinchConfig, lang_cfg: &LanguageConfig) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();
    let pm = detect_js_package_manager(dir);

    match Command::new("node").arg("-v").output() {
        Ok(out) if out.status.success() => {
            let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
            checks.push(DoctorCheck {
                scope: "typescript".to_string(),
                check: "node_binary".to_string(),
                status: CheckStatus::Ok,
                message: format!("node {}", ver),
                fix: None,
            });
        }
        _ => {
            checks.push(DoctorCheck {
                scope: "typescript".to_string(),
                check: "node_binary".to_string(),
                status: CheckStatus::Error,
                message: "`node` binary not found or failed to execute".to_string(),
                fix: Some("Install Node.js (>=18) and ensure `node` is in PATH".to_string()),
            });
        }
    }

    let fw = lang_cfg.test_framework.to_ascii_lowercase();
    if fw == "vitest" {
        let local = dir.join("node_modules/.bin/vitest");
        if local.is_file() || command_in_path("vitest") {
            checks.push(DoctorCheck {
                scope: "typescript".to_string(),
                check: "test_runner".to_string(),
                status: CheckStatus::Ok,
                message: if local.is_file() {
                    "node_modules/.bin/vitest present".to_string()
                } else {
                    "global `vitest` in PATH".to_string()
                },
                fix: None,
            });
            checks.push(vitest_plugin_version_check(dir, pm));
        } else {
            let unlinked_pnpm = dir.join("node_modules/.pnpm").is_dir() && !dir.join("node_modules/.bin").is_dir();
            let msg = if unlinked_pnpm {
                "node_modules/.pnpm exists but top-level node_modules/.bin/vitest is missing".to_string()
            } else {
                "Vitest binary not found (expected node_modules/.bin/vitest)".to_string()
            };
            checks.push(DoctorCheck {
                scope: "typescript".to_string(),
                check: "test_runner".to_string(),
                status: CheckStatus::Error,
                message: msg,
                fix: Some(format!("{} install", pm)),
            });
        }
    } else if fw == "jest" {
        let local = dir.join("node_modules/.bin/jest");
        if local.is_file() || command_in_path("jest") {
            checks.push(DoctorCheck {
                scope: "typescript".to_string(),
                check: "test_runner".to_string(),
                status: CheckStatus::Ok,
                message: if local.is_file() {
                    "node_modules/.bin/jest present".to_string()
                } else {
                    "global `jest` in PATH".to_string()
                },
                fix: None,
            });
        } else {
            let unlinked_pnpm = dir.join("node_modules/.pnpm").is_dir() && !dir.join("node_modules/.bin").is_dir();
            let msg = if unlinked_pnpm {
                "node_modules/.pnpm exists but top-level node_modules/.bin/jest is missing".to_string()
            } else {
                "Jest binary not found (expected node_modules/.bin/jest)".to_string()
            };
            checks.push(DoctorCheck {
                scope: "typescript".to_string(),
                check: "test_runner".to_string(),
                status: CheckStatus::Error,
                message: msg,
                fix: Some(format!("{} install", pm)),
            });
        }

        let uses_ts_jest = ["jest.config.js", "jest.config.cjs", "jest.config.mjs", "jest.config.ts"]
            .iter()
            .any(|name| {
                fs::read_to_string(dir.join(name))
                    .map(|s| s.contains("ts-jest"))
                    .unwrap_or(false)
            });
        if uses_ts_jest && !dir.join("node_modules/ts-jest").exists() {
            checks.push(DoctorCheck {
                scope: "typescript".to_string(),
                check: "ts_jest".to_string(),
                status: CheckStatus::Warn,
                message: "Jest config references `ts-jest`, but node_modules/ts-jest is missing".to_string(),
                fix: Some(format_js_install_cmd(pm, "ts-jest")),
            });
        }
    } else {
        checks.push(DoctorCheck {
            scope: "typescript".to_string(),
            check: "test_runner".to_string(),
            status: CheckStatus::Ok,
            message: format!("Using built-in `{}` test runner", if fw.is_empty() { "node" } else { &fw }),
            fix: None,
        });
    }

    if config.project.hydrator_install == "vendor" && tsconfig_requires_js_dts(dir, lang_cfg) {
        let dts = dir.join("tests/_clinch/js/index.d.ts");
        if dts.is_file() {
            checks.push(DoctorCheck {
                scope: "typescript".to_string(),
                check: "hydrator_types".to_string(),
                status: CheckStatus::Ok,
                message: "tests/_clinch/js/index.d.ts present for strict TypeScript compilation".to_string(),
                fix: None,
            });
        } else {
            checks.push(DoctorCheck {
                scope: "typescript".to_string(),
                check: "hydrator_types".to_string(),
                status: CheckStatus::Warn,
                message: "tests/_clinch/js/index.d.ts missing (strict TS without allowJs may hit TS7016)".to_string(),
                fix: Some("clinch sync-tests".to_string()),
            });
        }
    }

    checks
}

pub fn run_doctor_checks(dir: &Path) -> anyhow::Result<DoctorReport> {
    let mut report = DoctorReport::default();
    let (config, has_toml) = load_doctor_config(dir)?;

    report.checks.push(DoctorCheck {
        scope: "project".to_string(),
        check: "clinch_toml".to_string(),
        status: if has_toml { CheckStatus::Ok } else { CheckStatus::Warn },
        message: if has_toml {
            "clinch.toml found".to_string()
        } else {
            "clinch.toml missing (using autodetected defaults)".to_string()
        },
        fix: if has_toml { None } else { Some("clinch init".to_string()) },
    });

    let scenario_dir = dir.join(&config.project.scenario_dir);
    let (sc_files, sc_targets, isolated_targets, skipped_scenarios) =
        count_scenario_files_and_flags(&scenario_dir);
    if scenario_dir.is_dir() {
        let mut msg = format!("{} scenario file(s), {} target(s)", sc_files, sc_targets);
        if skipped_scenarios > 0 {
            msg.push_str(&format!(", {} skipped", skipped_scenarios));
        }
        report.checks.push(DoctorCheck {
            scope: "project".to_string(),
            check: "scenarios".to_string(),
            status: CheckStatus::Ok,
            message: msg,
            fix: None,
        });
    } else {
        report.checks.push(DoctorCheck {
            scope: "project".to_string(),
            check: "scenarios".to_string(),
            status: CheckStatus::Warn,
            message: format!("Scenario directory {} does not exist yet", config.project.scenario_dir),
            fix: Some("clinch generate --record".to_string()),
        });
    }

    for (lang_name, lang_cfg) in &config.languages {
        if !crate::should_run_language_cfg(dir, lang_name, lang_cfg) {
            continue;
        }
        let lang_lower = lang_name.to_ascii_lowercase();
        let canon = match lang_lower.as_str() {
            "js" | "javascript" | "ts" | "typescript" => "typescript",
            other => other,
        };

        if !lang_cfg.bridge_file.is_empty() {
            let bp = dir.join(&lang_cfg.bridge_file);
            report.checks.push(DoctorCheck {
                scope: lang_name.clone(),
                check: "bridge_file".to_string(),
                status: if bp.is_file() { CheckStatus::Ok } else { CheckStatus::Warn },
                message: if bp.is_file() {
                    format!("Bridge file {} present", lang_cfg.bridge_file)
                } else {
                    format!("Bridge file {} missing", lang_cfg.bridge_file)
                },
                fix: if bp.is_file() { None } else { Some("clinch sync-tests".to_string()) },
            });
        }

        if config.project.hydrator_install == "vendor" {
            let hydrator_ok = if canon == "php" {
                dir.join("tests/_clinch/php/autoload.php").is_file()
            } else {
                dir.join("tests/_clinch/js/index.js").is_file()
            };
            report.checks.push(DoctorCheck {
                scope: lang_name.clone(),
                check: "vendored_hydrator".to_string(),
                status: if hydrator_ok { CheckStatus::Ok } else { CheckStatus::Warn },
                message: if hydrator_ok {
                    format!("Vendored {} hydrator present", canon)
                } else {
                    format!("Vendored {} hydrator missing under tests/_clinch/", canon)
                },
                fix: if hydrator_ok { None } else { Some("clinch sync-tests".to_string()) },
            });
        }

        if canon == "php" {
            report
                .checks
                .extend(check_php_environment(dir, lang_cfg, isolated_targets));
        } else if canon == "typescript" {
            report
                .checks
                .extend(check_js_environment(dir, &config, lang_cfg));
        }
    }

    Ok(report)
}

pub fn handle_doctor(dir: &Path, json: bool) -> anyhow::Result<()> {
    let report = run_doctor_checks(dir)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        for c in &report.checks {
            let badge = match c.status {
                CheckStatus::Ok => "OK",
                CheckStatus::Warn => "WARN",
                CheckStatus::Error => "ERROR",
            };
            println!("[{}] ({}::{}) {}", badge, c.scope, c.check, c.message);
            if let Some(ref fix) = c.fix {
                println!("      Fix: {}", fix);
            }
        }
        let (ok, warn, err) = report.counts();
        println!("\nSummary: {} ok, {} warning(s), {} error(s).", ok, warn, err);
    }
    if report.has_errors() {
        anyhow::bail!("clinch doctor found environment errors (see above).");
    }
    Ok(())
}

/// Fast pre-flight validation invoked by `clinch test` / `clinch record` before launching external runners.
pub fn preflight_check_for_lang(
    dir: &Path,
    lang_name: &str,
    lang_cfg: &LanguageConfig,
    coverage: bool,
    require_local_runner: bool,
) -> anyhow::Result<()> {
    let lang_lower = lang_name.trim().to_ascii_lowercase();
    let canon = match lang_lower.as_str() {
        "js" | "javascript" | "ts" | "typescript" => "typescript",
        other => other,
    };
    if canon != "typescript" {
        return Ok(());
    }
    let pm = detect_js_package_manager(dir);
    let fw = lang_cfg.test_framework.to_ascii_lowercase();
    let unlinked_pnpm = dir.join("node_modules/.pnpm").is_dir() && !dir.join("node_modules/.bin").is_dir();

    if fw == "vitest" {
        let local = dir.join("node_modules/.bin/vitest");
        if !local.is_file() && !command_in_path("vitest") {
            let hint = if unlinked_pnpm {
                format!(
                    "node_modules/.pnpm exists, but node_modules/.bin/vitest is missing. Run `{pm} install`."
                )
            } else {
                format!("Vitest binary not found. Install it with `{pm} add -D vitest`.")
            };
            if require_local_runner {
                anyhow::bail!("[clinch preflight] {}", hint);
            } else if unlinked_pnpm {
                eprintln!("[clinch preflight] Warning: {} Falling back to standalone runner.", hint);
            }
        }
        if coverage && (local.is_file() || command_in_path("vitest")) {
            let chk = vitest_plugin_version_check(dir, pm);
            if chk.status == CheckStatus::Error {
                let fix = chk.fix.unwrap_or_default();
                anyhow::bail!("[clinch preflight] {} Run `{}`.", chk.message, fix);
            }
            if chk.status == CheckStatus::Warn {
                if let Some(fix) = chk.fix {
                    eprintln!("[clinch preflight] Warning: {} Fix: `{}`", chk.message, fix);
                }
            }
        }
    } else if fw == "jest" {
        let local = dir.join("node_modules/.bin/jest");
        if !local.is_file() && !command_in_path("jest") {
            let hint = if unlinked_pnpm {
                format!(
                    "node_modules/.pnpm exists, but node_modules/.bin/jest is missing. Run `{pm} install`."
                )
            } else {
                format!("Jest binary not found. Install it with `{pm} add -D jest`.")
            };
            if require_local_runner {
                anyhow::bail!("[clinch preflight] {}", hint);
            } else if unlinked_pnpm {
                eprintln!("[clinch preflight] Warning: {} Falling back to standalone runner.", hint);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_detects_vitest_coverage_version_mismatch_and_provides_fix() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        fs::create_dir_all(d.join("src")).unwrap();
        fs::create_dir_all(d.join("node_modules/.bin")).unwrap();
        fs::create_dir_all(d.join("node_modules/vitest")).unwrap();
        fs::create_dir_all(d.join("node_modules/@vitest/coverage-v8")).unwrap();
        fs::write(d.join("src/index.ts"), "export const x = 1;").unwrap();
        fs::write(d.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
        fs::write(d.join("package.json"), r#"{"devDependencies":{"vitest":"^4.1.5"}}"#).unwrap();
        fs::write(d.join("node_modules/.bin/vitest"), "#!/bin/sh\n").unwrap();
        fs::write(d.join("node_modules/vitest/package.json"), r#"{"version":"4.1.5"}"#).unwrap();
        fs::write(
            d.join("node_modules/@vitest/coverage-v8/package.json"),
            r#"{"version":"5.1.1"}"#,
        )
        .unwrap();

        let report = run_doctor_checks(d).unwrap();
        let mismatch = report
            .checks
            .iter()
            .find(|c| c.check == "vitest_coverage_plugin")
            .unwrap();
        assert_eq!(mismatch.status, CheckStatus::Error);
        assert!(mismatch.message.contains("4.1.5"));
        assert!(mismatch.message.contains("5.1.1"));
        assert_eq!(
            mismatch.fix.as_deref(),
            Some("pnpm add -D @vitest/coverage-v8@4.1.5")
        );
        assert!(report.has_errors());
        assert!(preflight_check_for_lang(d, "typescript", &LanguageConfig {
            test_framework: "vitest".to_string(),
            ..Default::default()
        }, true, true).is_err());
    }

    #[test]
    fn doctor_detects_unlinked_pnpm_and_missing_phpunit() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        fs::create_dir_all(d.join("src")).unwrap();
        fs::create_dir_all(d.join("node_modules/.pnpm")).unwrap();
        fs::write(d.join("src/App.ts"), "export function f() { return 1; }").unwrap();
        fs::write(d.join("src/App.php"), "<?php class App {}").unwrap();
        fs::write(d.join("composer.json"), r#"{"autoload":{"psr-4":{"App\\":"src/"}}}"#).unwrap();
        fs::write(d.join("package.json"), r#"{"devDependencies":{"jest":"30.0.0"}}"#).unwrap();

        let report = run_doctor_checks(d).unwrap();
        let js_runner = report
            .checks
            .iter()
            .find(|c| c.scope == "typescript" && c.check == "test_runner")
            .unwrap();
        assert_eq!(js_runner.status, CheckStatus::Error);
        assert!(js_runner.message.contains("node_modules/.pnpm"));
        assert_eq!(js_runner.fix.as_deref(), Some("pnpm install"));

        let phpunit = report
            .checks
            .iter()
            .find(|c| c.scope == "php" && c.check == "phpunit")
            .unwrap();
        assert_eq!(phpunit.status, CheckStatus::Error);
        assert_eq!(
            phpunit.fix.as_deref(),
            Some("composer require --dev phpunit/phpunit")
        );
    }

    #[test]
    fn doctor_reports_healthy_project_without_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        fs::create_dir_all(d.join("src")).unwrap();
        fs::create_dir_all(d.join("tests/_clinch/js")).unwrap();
        fs::create_dir_all(d.join("tests/scenarios")).unwrap();
        fs::create_dir_all(d.join("node_modules/.bin")).unwrap();
        fs::create_dir_all(d.join("node_modules/vitest")).unwrap();
        fs::create_dir_all(d.join("node_modules/@vitest/coverage-v8")).unwrap();
        fs::write(d.join("src/index.ts"), "export const x = 1;").unwrap();
        fs::write(d.join("package.json"), r#"{"devDependencies":{"vitest":"4.1.5"}}"#).unwrap();
        fs::write(d.join("tsconfig.json"), r#"{"compilerOptions":{"strict":true}}"#).unwrap();
        fs::write(d.join("clinch.toml"), "[languages.typescript]\nsource_roots = [\"src\"]\ntest_framework = \"vitest\"\nbridge_file = \"tests/clinch.bridge.test.ts\"\n").unwrap();
        fs::write(d.join("tests/clinch.bridge.test.ts"), "// bridge\n").unwrap();
        fs::write(d.join("tests/_clinch/js/index.js"), "// js\n").unwrap();
        fs::write(d.join("tests/_clinch/js/index.d.ts"), "// dts\n").unwrap();
        fs::write(d.join("node_modules/.bin/vitest"), "#!/bin/sh\n").unwrap();
        fs::write(d.join("node_modules/vitest/package.json"), r#"{"version":"4.1.5"}"#).unwrap();
        fs::write(d.join("node_modules/@vitest/coverage-v8/package.json"), r#"{"version":"4.1.5"}"#).unwrap();

        let report = run_doctor_checks(d).unwrap();
        assert!(!report.has_errors(), "unexpected errors: {:?}", report.checks);
        let json = serde_json::to_string_pretty(&report).unwrap();
        assert!(json.contains("\"vitest_coverage_plugin\""));
        assert!(handle_doctor(d, true).is_ok());
    }
}
