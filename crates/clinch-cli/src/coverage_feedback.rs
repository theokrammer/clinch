use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use regex::Regex;
use serde_json::{json, Map, Value};
use clinch_core::{
    invalid_sample_from_regex, sample_from_regex, FixtureDefinition, FixtureException, FixtureReturn,
    MockReferenceOrInline, ProjectIndex, ScenarioDefinition, ScenarioDocument, SetupCall,
    TargetDefinition,
};
use crate::{
    build_vitest_alias_entries, handle_approve, handle_record_execution_with_options,
    prepare_embedded_js_hydrator, should_run_language_cfg, ClinchConfig, RecordOptions,
};

const MAX_SCENARIOS_PER_TARGET_PER_ITER: usize = 5;
const MAX_TOTAL_SCENARIOS_PER_ITER: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BranchKind {
    If,
    CondExpr,
    BinaryExpr,
    DefaultArg,
    Switch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UncoveredTarget {
    line: usize,
    kind: Option<BranchKind>,
    missed_arm: Option<usize>,
    is_partial: bool,
}

impl UncoveredTarget {
    fn line_only(line: usize) -> Self {
        Self {
            line,
            kind: None,
            missed_arm: None,
            is_partial: false,
        }
    }
}

fn merge_uncovered_target(targets: &mut Vec<UncoveredTarget>, cand: UncoveredTarget) {
    if cand.missed_arm.is_some() {
        targets.retain(|t| !(t.line == cand.line && t.missed_arm.is_none()));
        if let Some(existing) = targets
            .iter_mut()
            .find(|t| t.line == cand.line && t.missed_arm == cand.missed_arm)
        {
            existing.is_partial |= cand.is_partial;
            if existing.kind.is_none() {
                existing.kind = cand.kind;
            }
            return;
        }
        targets.push(cand);
    } else if !targets.iter().any(|t| t.line == cand.line) {
        targets.push(cand);
    }
}

fn finalize_uncovered_targets(targets: &mut [UncoveredTarget]) {
    targets.sort_by_key(|t| (!t.is_partial, t.kind.is_none(), t.line, t.missed_arm));
}

pub fn run_coverage_guided_loop(
    dir: &Path,
    config: &ClinchConfig,
    index: &ProjectIndex,
    max_iterations: usize,
) -> anyhow::Result<()> {
    if max_iterations == 0 {
        return Ok(());
    }

    let scenario_dir = dir.join(&config.project.scenario_dir);
    if !scenario_dir.exists() {
        return Ok(());
    }

    // Ensure any pending staged recordings from initial --record are approved before measuring baseline coverage
    let _ = handle_approve(dir, None);

    let mut prev_uncovered_total: Option<usize> = None;

    for iter in 1..=max_iterations {
        println!("\n[coverage-guided] Iteration {}/{}: measuring coverage...", iter, max_iterations);
        let uncovered_by_file = collect_uncovered_lines(dir, config)?;
        let total_uncovered: usize = uncovered_by_file.values().map(|v| v.len()).sum();

        if uncovered_by_file.is_empty() || total_uncovered == 0 {
            println!("[coverage-guided] No uncovered lines detected (or no coverage provider available); stopping.");
            break;
        }

        if let Some(prev) = prev_uncovered_total {
            if total_uncovered >= prev {
                println!(
                    "[coverage-guided] Coverage plateaued ({} uncovered targets >= {}); stopping.",
                    total_uncovered, prev
                );
                break;
            }
        }
        prev_uncovered_total = Some(total_uncovered);

        println!(
            "[coverage-guided] Found {} uncovered branch/line targets across {} files. Synthesizing targeted scenarios...",
            total_uncovered,
            uncovered_by_file.len()
        );

        let added = synthesize_targeted_scenarios_from_coverage(dir, &scenario_dir, &uncovered_by_file, index)?;
        if added == 0 {
            println!("[coverage-guided] 0 new targeted scenarios synthesized; stopping.");
            break;
        }

        println!(
            "[coverage-guided] Added {} targeted scenarios; recording & approving...",
            added
        );
        let _ = handle_record_execution_with_options(
            dir,
            config,
            None,
            &RecordOptions {
                minimize: config.minimization.enabled,
                branch_exact: config
                    .minimization
                    .php_driver
                    .eq_ignore_ascii_case("hybrid"),
                ..Default::default()
            },
        )?;
        let _ = handle_approve(dir, None);
    }

    Ok(())
}

fn collect_uncovered_lines(dir: &Path, config: &ClinchConfig) -> anyhow::Result<BTreeMap<String, Vec<UncoveredTarget>>> {
    let mut uncovered: BTreeMap<String, Vec<UncoveredTarget>> = BTreeMap::new();
    let sandbox_runner = clinch_sandbox::SandboxRunner::new(clinch_sandbox::SandboxConfig {
        mode: config.sandbox.mode.clone(),
        timeout_ms: config.sandbox.timeout_ms.max(180_000),
        block_network: config.sandbox.block_network,
        allow_temp_fs_only: config.sandbox.allow_temp_fs_only,
    });

    for (lang_name, lang_cfg) in &config.languages {
        if !should_run_language_cfg(dir, lang_name, lang_cfg) {
            continue;
        }
        if let (Some(ref cov_cmd), Some(ref cov_fmt)) = (&lang_cfg.coverage_command, &lang_cfg.coverage_format) {
            let out_file = std::env::temp_dir().join(format!(
                "clinch_cov_{}_{}.out",
                lang_name,
                std::process::id()
            ));
            let _ = fs::remove_file(&out_file);
            let out_str = out_file.to_string_lossy().to_string();
            let mut words = crate::external_extractor::split_shell_words(cov_cmd);
            if !words.is_empty() {
                for w in &mut words {
                    *w = w
                        .replace("{out}", &out_str)
                        .replace("{bridge}", &lang_cfg.bridge_file)
                        .replace("{scenarios}", &config.project.scenario_dir);
                }
                let prog = words.remove(0);
                let arg_refs: Vec<&str> = words.iter().map(|s| s.as_str()).collect();
                if let Ok(res) = sandbox_runner.run_command_with_env(&prog, &arg_refs, dir, &[]) {
                    let raw = if out_file.is_file() {
                        fs::read_to_string(&out_file).unwrap_or_default()
                    } else {
                        res.stdout
                    };
                    match cov_fmt.trim().to_ascii_lowercase().as_str() {
                        "lcov" => parse_lcov_uncovered(dir, &raw, &mut uncovered),
                        "clover" => parse_clover_uncovered(dir, &raw, &mut uncovered),
                        "istanbul" | "json" => parse_istanbul_uncovered(dir, &raw, &mut uncovered),
                        _ => {}
                    }
                }
            }
            let _ = fs::remove_file(&out_file);
            continue;
        }
        let bridge_path = dir.join(&lang_cfg.bridge_file);
        if !bridge_path.exists() {
            continue;
        }

        match lang_name.as_str() {
            "php" => {
                let local_phpunit = dir.join("vendor/bin/phpunit");
                if !local_phpunit.exists() || !php_has_coverage_driver() {
                    continue;
                }
                let clover_path = std::env::temp_dir().join(format!("clinch_clover_{}.xml", std::process::id()));
                let _ = fs::remove_file(&clover_path);
                let phpunit_str = local_phpunit.to_string_lossy().to_string();
                let clover_str = clover_path.to_string_lossy().to_string();
                let _ = sandbox_runner.run_command_with_env(
                    &phpunit_str,
                    &["--coverage-clover", &clover_str, &lang_cfg.bridge_file],
                    dir,
                    &[],
                );
                if clover_path.exists() {
                    if let Ok(xml) = fs::read_to_string(&clover_path) {
                        parse_clover_uncovered(dir, &xml, &mut uncovered);
                    }
                    let _ = fs::remove_file(&clover_path);
                }
            }
            "typescript" | "javascript" => {
                let fw = lang_cfg.test_framework.to_lowercase();
                if fw == "node" {
                    let vendored_js = dir.join("tests/_clinch/js/index.js");
                    let js_hydrator =
                        if config.project.hydrator_install == "vendor" && vendored_js.is_file() {
                            vendored_js
                        } else {
                            prepare_embedded_js_hydrator()?
                        };
                    let emb_str = js_hydrator.to_string_lossy().to_string();
                    if let Ok(res) = sandbox_runner.run_command_with_env(
                        "node",
                        &[
                            "--test",
                            "--experimental-test-coverage",
                            "--test-reporter=lcov",
                            &lang_cfg.bridge_file,
                        ],
                        dir,
                        &[("CLINCH_JS_HYDRATOR", &emb_str)],
                    ) {
                        parse_lcov_uncovered(dir, &res.stdout, &mut uncovered);
                    }
                } else if fw == "jest" {
                    let local_jest = dir.join("node_modules/.bin/jest");
                    if !local_jest.exists() {
                        continue;
                    }
                    let cov_dir = std::env::temp_dir().join(format!("clinch-jest-cov-{}", std::process::id()));
                    let _ = fs::remove_dir_all(&cov_dir);
                    let jest_str = local_jest.to_string_lossy().to_string();
                    let cov_dir_flag = format!("--coverageDirectory={}", cov_dir.display());
                    let match_flag = format!("<rootDir>/{}", lang_cfg.bridge_file.trim_start_matches('/'));
                    let mut jest_args = vec![
                        "--coverage".to_string(),
                        "--coverageReporters=json".to_string(),
                        cov_dir_flag,
                    ];
                    if !crate::jest_config_has_projects(dir) {
                        jest_args.push("--testMatch".to_string());
                        jest_args.push(match_flag);
                    }
                    jest_args.push("--runTestsByPath".to_string());
                    jest_args.push(lang_cfg.bridge_file.clone());
                    let jest_arg_refs: Vec<&str> = jest_args.iter().map(|s| s.as_str()).collect();
                    let _ = sandbox_runner.run_command_with_env(
                        &jest_str,
                        &jest_arg_refs,
                        dir,
                        &[],
                    );
                    let cov_json = cov_dir.join("coverage-final.json");
                    if let Ok(raw) = fs::read_to_string(&cov_json) {
                        parse_istanbul_uncovered(dir, &raw, &mut uncovered);
                    }
                    let _ = fs::remove_dir_all(&cov_dir);
                } else if fw == "vitest" {
                    let local_vitest = dir.join("node_modules/.bin/vitest");
                    if !local_vitest.exists() {
                        continue;
                    }
                    let cov_dir = std::env::temp_dir().join(format!("clinch-vitest-cov-{}", std::process::id()));
                    let _ = fs::remove_dir_all(&cov_dir);
                    fs::create_dir_all(&cov_dir)?;
                    if let Ok(cfg_path) = prepare_vitest_coverage_config(dir, &lang_cfg.bridge_file, &cov_dir) {
                        let vitest_str = local_vitest.to_string_lossy().to_string();
                        let cfg_str = cfg_path.to_string_lossy().to_string();
                        let _ = sandbox_runner.run_command_with_env(
                            &vitest_str,
                            &["run", "--config", &cfg_str, "--coverage", &lang_cfg.bridge_file],
                            dir,
                            &[],
                        );
                        let cov_json = cov_dir.join("coverage-final.json");
                        if cov_json.exists() {
                            if let Ok(raw) = fs::read_to_string(&cov_json) {
                                parse_istanbul_uncovered(dir, &raw, &mut uncovered);
                            }
                        }
                    }
                    let _ = fs::remove_dir_all(&cov_dir);
                }
            }
            _ => {}
        }
    }

    Ok(uncovered)
}

fn php_has_coverage_driver() -> bool {
    if let Ok(out) = Command::new("php").arg("-m").output() {
        let mods = String::from_utf8_lossy(&out.stdout).to_lowercase();
        return mods.contains("pcov") || mods.contains("xdebug");
    }
    false
}

fn prepare_vitest_coverage_config(dir: &Path, bridge_file: &str, cov_dir: &Path) -> anyhow::Result<PathBuf> {
    let config_path = std::env::temp_dir().join(format!("clinch.vitest.cov.{}.config.mjs", std::process::id()));
    let escaped_bridge = serde_json::to_string(bridge_file)?;
    let escaped_cov_dir = serde_json::to_string(&cov_dir.to_string_lossy().to_string())?;

    let (alias_entry, array_alias) = build_vitest_alias_entries(dir)?;

    let existing_candidates = [
        "vitest.config.ts",
        "vitest.config.mts",
        "vitest.config.js",
        "vitest.config.mjs",
        "vite.config.ts",
    ];
    let existing_cfg = existing_candidates
        .iter()
        .map(|name| dir.join(name))
        .find(|p| p.is_file());

    let content = if let Some(user_cfg_path) = existing_cfg {
        let abs = user_cfg_path.canonicalize().unwrap_or(user_cfg_path);
        let escaped_import = serde_json::to_string(&abs.to_string_lossy().to_string())?;
        format!(
            r#"import userConfigExport from {escaped_import};

export default async (env) => {{
  const base = typeof userConfigExport === "function"
    ? await userConfigExport(env)
    : (userConfigExport || {{}});
  const baseTest = base.test || {{}};
  const baseResolve = base.resolve || {{}};
  const baseAlias = baseResolve.alias || {{}};
  const existingInclude = Array.isArray(baseTest.include) ? baseTest.include : [];
  const mergedAlias = Array.isArray(baseAlias)
    ? [...baseAlias{array_alias}]
    : {{ ...baseAlias, {alias_entry} }};
  const {{ projects: _projects, workspace: _workspace, ...restTest }} = baseTest;
  return {{
    ...base,
    resolve: {{ ...baseResolve, alias: mergedAlias }},
    test: {{
      ...restTest,
      typecheck: {{ ...(baseTest.typecheck || {{}}), enabled: false }},
      include: Array.from(new Set([...existingInclude, {escaped_bridge}])),
      coverage: {{
        ...(baseTest.coverage || {{}}),
        enabled: true,
        reportOnFailure: true,
        provider: "v8",
        reporter: ["json"],
        reportsDirectory: {escaped_cov_dir},
      }},
    }},
  }};
}};
"#,
            array_alias = array_alias
        )
    } else {
        format!(
            r#"export default {{
  resolve: {{ alias: {{ {alias_entry} }} }},
  test: {{
    include: [{escaped_bridge}],
    coverage: {{
      enabled: true,
      reportOnFailure: true,
      provider: "v8",
      reporter: ["json"],
      reportsDirectory: {escaped_cov_dir},
    }},
  }},
}};
"#
        )
    };

    fs::write(&config_path, content)?;
    Ok(config_path)
}

fn normalize_rel_path(dir: &Path, raw_file: &str) -> String {
    let p = Path::new(raw_file);
    if let Ok(rel) = p.strip_prefix(dir) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    if let Ok(canon_dir) = dir.canonicalize() {
        if let Ok(rel) = p.strip_prefix(&canon_dir) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    raw_file.trim_start_matches("./").replace('\\', "/")
}

fn parse_clover_uncovered(dir: &Path, xml: &str, out: &mut BTreeMap<String, Vec<UncoveredTarget>>) {
    let file_re = Regex::new(r#"<file\s+name="([^"]+)""#).unwrap();
    let num_re = Regex::new(r#"<line\s+num="(\d+)""#).unwrap();
    let count_zero_re = Regex::new(r#"\bcount="0""#).unwrap();
    let true_count_re = Regex::new(r#"\btruecount="(\d+)""#).unwrap();
    let false_count_re = Regex::new(r#"\bfalsecount="(\d+)""#).unwrap();

    let mut current_file: Option<String> = None;
    for raw_line in xml.lines() {
        if let Some(cap) = file_re.captures(raw_line) {
            current_file = Some(normalize_rel_path(dir, &cap[1]));
        } else if raw_line.contains("</file>") {
            if let Some(f) = current_file.take() {
                if let Some(list) = out.get_mut(&f) {
                    finalize_uncovered_targets(list);
                }
            }
        } else if let Some(ref f) = current_file {
            let Some(ncap) = num_re.captures(raw_line) else {
                continue;
            };
            let Ok(num) = ncap[1].parse::<usize>() else {
                continue;
            };
            let list = out.entry(f.clone()).or_default();
            if raw_line.contains(r#"type="cond""#) {
                let tc = true_count_re
                    .captures(raw_line)
                    .and_then(|c| c[1].parse::<u64>().ok())
                    .unwrap_or(1);
                let fc = false_count_re
                    .captures(raw_line)
                    .and_then(|c| c[1].parse::<u64>().ok())
                    .unwrap_or(1);
                let any_hit = tc > 0 || fc > 0;
                if tc == 0 {
                    merge_uncovered_target(
                        list,
                        UncoveredTarget {
                            line: num,
                            kind: Some(BranchKind::If),
                            missed_arm: Some(0),
                            is_partial: any_hit,
                        },
                    );
                }
                if fc == 0 {
                    merge_uncovered_target(
                        list,
                        UncoveredTarget {
                            line: num,
                            kind: Some(BranchKind::If),
                            missed_arm: Some(1),
                            is_partial: any_hit,
                        },
                    );
                }
            } else if count_zero_re.is_match(raw_line) {
                merge_uncovered_target(list, UncoveredTarget::line_only(num));
            }
        }
    }
    if let Some(f) = current_file.take() {
        if let Some(list) = out.get_mut(&f) {
            finalize_uncovered_targets(list);
        }
    }
}

fn parse_lcov_uncovered(dir: &Path, lcov: &str, out: &mut BTreeMap<String, Vec<UncoveredTarget>>) {
    let mut current_file: Option<String> = None;
    let mut current_da_zeros: HashSet<usize> = HashSet::new();
    let mut current_brda: BTreeMap<(usize, String), Vec<(usize, bool)>> = BTreeMap::new();

    let flush = |file_opt: &mut Option<String>,
                 da_zeros: &mut HashSet<usize>,
                 brda_map: &mut BTreeMap<(usize, String), Vec<(usize, bool)>>,
                 out: &mut BTreeMap<String, Vec<UncoveredTarget>>| {
        if let Some(f) = file_opt.take() {
            let entry = out.entry(f).or_default();
            for ((ln, _blk), arms) in brda_map.iter() {
                let any_hit = arms.iter().any(|(_, hit)| *hit);
                for (arm_idx, hit) in arms {
                    if !*hit {
                        merge_uncovered_target(
                            entry,
                            UncoveredTarget {
                                line: *ln,
                                kind: Some(BranchKind::If),
                                missed_arm: Some(*arm_idx),
                                is_partial: any_hit,
                            },
                        );
                    }
                }
            }
            for ln in da_zeros.iter() {
                merge_uncovered_target(entry, UncoveredTarget::line_only(*ln));
            }
            finalize_uncovered_targets(entry);
            if entry.is_empty() {
                // Keep map tidy if nothing uncovered
            }
        }
        da_zeros.clear();
        brda_map.clear();
    };

    for line in lcov.lines() {
        let trimmed = line.trim();
        if let Some(sf) = trimmed.strip_prefix("SF:") {
            flush(&mut current_file, &mut current_da_zeros, &mut current_brda, out);
            current_file = Some(normalize_rel_path(dir, sf));
        } else if trimmed == "end_of_record" {
            flush(&mut current_file, &mut current_da_zeros, &mut current_brda, out);
        } else if let Some(da) = trimmed.strip_prefix("DA:") {
            if current_file.is_some() {
                let mut parts = da.split(',');
                if let (Some(l_str), Some(c_str)) = (parts.next(), parts.next()) {
                    if c_str.trim() == "0" {
                        if let Ok(num) = l_str.trim().parse::<usize>() {
                            current_da_zeros.insert(num);
                        }
                    }
                }
            }
        } else if let Some(brda) = trimmed.strip_prefix("BRDA:") {
            if current_file.is_some() {
                let parts: Vec<&str> = brda.split(',').collect();
                if parts.len() >= 4 {
                    if let (Ok(ln), Ok(arm_idx)) = (
                        parts[0].trim().parse::<usize>(),
                        parts[2].trim().parse::<usize>(),
                    ) {
                        let taken = parts[3].trim();
                        let hit = taken != "0" && taken != "-";
                        current_brda
                            .entry((ln, parts[1].trim().to_string()))
                            .or_default()
                            .push((arm_idx, hit));
                    }
                }
            }
        }
    }
    flush(&mut current_file, &mut current_da_zeros, &mut current_brda, out);
    out.retain(|_, v| !v.is_empty());
}

fn parse_istanbul_uncovered(dir: &Path, raw_json: &str, out: &mut BTreeMap<String, Vec<UncoveredTarget>>) {
    let Ok(Value::Object(files_map)) = serde_json::from_str::<Value>(raw_json) else {
        return;
    };
    for (abs_path, file_cov) in files_map {
        let rel = normalize_rel_path(dir, &abs_path);
        let mut targets: Vec<UncoveredTarget> = Vec::new();
        if let (Some(branch_map), Some(b_counts)) = (
            file_cov.get("branchMap").and_then(|v| v.as_object()),
            file_cov.get("b").and_then(|v| v.as_object()),
        ) {
            for (id, arms_val) in b_counts {
                let Some(arm_counts) = arms_val.as_array() else {
                    continue;
                };
                let any_hit = arm_counts.iter().any(|v| v.as_u64().unwrap_or(0) > 0);
                let meta = branch_map.get(id);
                let kind = meta
                    .and_then(|m| m.get("type"))
                    .and_then(|t| t.as_str())
                    .map(|t| match t {
                        "if" => BranchKind::If,
                        "cond-expr" => BranchKind::CondExpr,
                        "binary-expr" => BranchKind::BinaryExpr,
                        "default-arg" => BranchKind::DefaultArg,
                        "switch" => BranchKind::Switch,
                        _ => BranchKind::If,
                    });
                for (arm_idx, c_val) in arm_counts.iter().enumerate() {
                    if c_val.as_u64() == Some(0) {
                        let line_num = meta
                            .and_then(|b| b.get("locations"))
                            .and_then(|locs| locs.as_array())
                            .and_then(|locs| locs.get(arm_idx))
                            .and_then(|loc| loc.get("start"))
                            .and_then(|s| s.get("line"))
                            .and_then(|l| l.as_u64())
                            .or_else(|| {
                                meta.and_then(|b| b.get("loc"))
                                    .and_then(|loc| loc.get("start"))
                                    .and_then(|s| s.get("line"))
                                    .and_then(|l| l.as_u64())
                            });
                        if let Some(ln) = line_num {
                            merge_uncovered_target(
                                &mut targets,
                                UncoveredTarget {
                                    line: ln as usize,
                                    kind: kind.or(Some(BranchKind::If)),
                                    missed_arm: Some(arm_idx),
                                    is_partial: any_hit,
                                },
                            );
                        }
                    }
                }
            }
        }
        if let (Some(stmt_map), Some(s_counts)) = (
            file_cov.get("statementMap").and_then(|v| v.as_object()),
            file_cov.get("s").and_then(|v| v.as_object()),
        ) {
            for (id, count_val) in s_counts {
                if count_val.as_u64() == Some(0) {
                    if let Some(line_num) = stmt_map
                        .get(id)
                        .and_then(|st| st.get("start"))
                        .and_then(|s| s.get("line"))
                        .and_then(|l| l.as_u64())
                    {
                        merge_uncovered_target(&mut targets, UncoveredTarget::line_only(line_num as usize));
                    }
                }
            }
        }
        if !targets.is_empty() {
            finalize_uncovered_targets(&mut targets);
            out.insert(rel, targets);
        }
    }
}

fn synthesize_targeted_scenarios_from_coverage(
    dir: &Path,
    scenario_dir: &Path,
    uncovered_by_file: &BTreeMap<String, Vec<UncoveredTarget>>,
    index: &ProjectIndex,
) -> anyhow::Result<usize> {
    let mut total_added = 0usize;

    for entry in walkdir::WalkDir::new(scenario_dir)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if total_added >= MAX_TOTAL_SCENARIOS_PER_ITER {
            break;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if !fname.ends_with(".clinch.json") || fname.contains(".staging.") {
            continue;
        }

        let content = fs::read_to_string(path)?;
        let Ok(mut doc) = serde_json::from_str::<ScenarioDocument>(&content) else {
            continue;
        };
        let src_rel = doc.source.file.replace('\\', "/");
        let Some(uncovered_lines) = uncovered_by_file.get(&src_rel) else {
            continue;
        };
        if uncovered_lines.is_empty() {
            continue;
        }

        let src_path = dir.join(&src_rel);
        let Ok(src_content) = fs::read_to_string(&src_path) else {
            continue;
        };
        let src_lines: Vec<&str> = src_content.lines().collect();
        let method_ranges = index_method_line_ranges(&src_lines);

        let mut doc_modified = false;
        for target in &mut doc.targets {
            if total_added >= MAX_TOTAL_SCENARIOS_PER_ITER {
                break;
            }
            if target.scenarios.is_empty() {
                continue;
            }

            let short_cls_method = {
                let normalized = target.id.replace("::", ".");
                if let Some((cls_part, m_part)) = normalized.rsplit_once('.') {
                    let short_cls = cls_part.rsplit('\\').next().unwrap_or(cls_part);
                    Some(format!("{}.{}", short_cls, m_part))
                } else {
                    None
                }
            };
            let method_name = target
                .id
                .rsplit(|c| c == ':' || c == '.')
                .next()
                .unwrap_or(&target.id);
            let Some((start_line, end_line)) = target
                .line_range
                .map(|[a, b]| (a, b))
                .or_else(|| {
                    short_cls_method
                        .as_deref()
                        .and_then(|k| method_ranges.get(k))
                        .or_else(|| method_ranges.get(method_name))
                        .copied()
                })
            else {
                continue;
            };

            let target_uncovered: Vec<&UncoveredTarget> = uncovered_lines
                .iter()
                .filter(|t| t.line >= start_line && t.line <= end_line)
                .collect();
            if target_uncovered.is_empty() {
                continue;
            }

            let mut seen_fps: HashSet<String> = target
                .scenarios
                .iter()
                .map(coverage_scenario_fingerprint)
                .collect();
            let mut added_for_target = 0usize;
            for cov_tgt in target_uncovered {
                let ln = cov_tgt.line;
                if added_for_target >= MAX_SCENARIOS_PER_TARGET_PER_ITER
                    || total_added >= MAX_TOTAL_SCENARIOS_PER_ITER
                {
                    break;
                }
                let idx = ln.saturating_sub(1);
                if idx >= src_lines.len() {
                    continue;
                }
                let lo = idx.saturating_sub(1);
                let hi = (idx + 2).min(src_lines.len());
                let raw_snippet = src_lines[lo..hi].join("\n");
                let enclosing = extract_enclosing_condition(&src_lines, start_line, ln);
                let context_snippet = if enclosing.header.is_empty() {
                    raw_snippet.clone()
                } else {
                    format!("{}\n{}", enclosing.header, raw_snippet)
                };

                if let Some(sc) = synthesize_scenario_for_snippet(
                    target,
                    &src_rel,
                    &context_snippet,
                    &enclosing,
                    &src_content,
                    cov_tgt,
                    index,
                ) {
                    if !target.scenarios.iter().any(|s| s.name == sc.name)
                        && seen_fps.insert(coverage_scenario_fingerprint(&sc))
                    {
                        target.scenarios.push(sc);
                        added_for_target += 1;
                        total_added += 1;
                        doc_modified = true;
                    }
                }
            }
        }

        if doc_modified {
            fs::write(path, serde_json::to_string_pretty(&doc)?)?;
        }
    }

    Ok(total_added)
}

#[derive(Debug, Clone, Default)]
struct EnclosingCondition {
    header: String,
    cond_expr: String,
    in_else: bool,
}

fn extract_balanced_cond_from(src_lines: &[&str], start_line_idx: usize) -> (String, String) {
    let first_trimmed = src_lines[start_line_idx].trim();
    let after_kw = first_trimmed
        .strip_prefix("} else if ")
        .or_else(|| first_trimmed.strip_prefix("else if "))
        .or_else(|| first_trimmed.strip_prefix("elif "))
        .or_else(|| first_trimmed.strip_prefix("if "));
    if let Some(rest) = after_kw {
        if !rest.trim_start().starts_with('(') {
            let mut combined = String::new();
            let max_hi = (start_line_idx + 4).min(src_lines.len());
            for l in &src_lines[start_line_idx..max_hi] {
                if !combined.is_empty() {
                    combined.push(' ');
                }
                combined.push_str(l.trim());
                let t = l.trim();
                if t.ends_with(':') || t.ends_with('{') {
                    break;
                }
            }
            let c_trim = combined.trim();
            let stripped_kw = c_trim
                .strip_prefix("} else if ")
                .or_else(|| c_trim.strip_prefix("else if "))
                .or_else(|| c_trim.strip_prefix("elif "))
                .or_else(|| c_trim.strip_prefix("if "))
                .unwrap_or(c_trim);
            let mut cond = stripped_kw
                .trim_end_matches(|ch: char| ch == ':' || ch == '{' || ch.is_whitespace())
                .trim();
            if c_trim.ends_with('{') {
                if let Some((_, rhs)) = cond.rsplit_once(';') {
                    cond = rhs.trim();
                }
            }
            return (c_trim.to_string(), cond.to_string());
        }
    }

    let mut combined = String::new();
    let max_hi = (start_line_idx + 6).min(src_lines.len());
    for l in &src_lines[start_line_idx..max_hi] {
        combined.push_str(l.trim());
        combined.push(' ');
    }
    let Some(open_pos) = combined.find('(') else {
        return (combined.trim().to_string(), String::new());
    };
    let mut depth = 0usize;
    let mut close_pos = None;
    for (idx, ch) in combined[open_pos..].char_indices() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                close_pos = Some(open_pos + idx);
                break;
            }
        }
    }
    if let Some(cp) = close_pos {
        let header = combined[..=cp].trim().to_string();
        let cond = combined[open_pos + 1..cp].trim().to_string();
        (header, cond)
    } else {
        (src_lines[start_line_idx].trim().to_string(), String::new())
    }
}

fn line_indent(raw: &str) -> usize {
    raw.chars().take_while(|c| *c == ' ' || *c == '\t').count()
}

fn extract_enclosing_condition(src_lines: &[&str], method_start: usize, uncovered_line: usize) -> EnclosingCondition {
    let min_idx = method_start.saturating_sub(1);
    let unc_idx = uncovered_line.saturating_sub(1).min(src_lines.len().saturating_sub(1));
    let floor = unc_idx.saturating_sub(24).max(min_idx);

    let slice = &src_lines[floor..=unc_idx];
    let has_braces = slice.iter().any(|l| {
        let t = l.trim();
        t.ends_with('{') || t.starts_with('}')
    });
    let has_colon_ctrl = slice.iter().any(|l| {
        let t = l.trim();
        t.ends_with(':')
            && (t.starts_with("if ")
                || t.starts_with("elif ")
                || t == "else:"
                || t.starts_with("except")
                || t.starts_with("case ")
                || t.starts_with("match "))
    });
    if !has_braces && has_colon_ctrl {
        let unc_trimmed = src_lines[unc_idx].trim();
        let mut cur_indent = if unc_trimmed.is_empty() {
            usize::MAX
        } else {
            line_indent(src_lines[unc_idx])
        };
        let mut in_else = false;
        let mut else_indent: Option<usize> = None;
        let mut cur = unc_idx;
        while cur >= floor {
            let raw = src_lines[cur];
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                let ind = line_indent(raw);
                let is_header = trimmed.starts_with("if ")
                    || trimmed.starts_with("elif ")
                    || trimmed == "else:"
                    || trimmed.starts_with("except")
                    || trimmed.starts_with("case ")
                    || trimmed.starts_with("match ");
                let is_enclosing = if let Some(ei) = else_indent {
                    ind == ei && (trimmed.starts_with("if ") || trimmed.starts_with("elif "))
                } else {
                    is_header && (ind < cur_indent || (cur == unc_idx && ind <= cur_indent))
                };
                if is_enclosing {
                    if trimmed == "else:" {
                        in_else = true;
                        else_indent = Some(ind);
                        cur_indent = ind;
                    } else if trimmed.starts_with("if ") || trimmed.starts_with("elif ") {
                        let (header, cond_expr) = extract_balanced_cond_from(src_lines, cur);
                        return EnclosingCondition {
                            header,
                            cond_expr,
                            in_else,
                        };
                    } else {
                        return EnclosingCondition {
                            header: src_lines[cur..=unc_idx.min(cur + 1)].join("\n"),
                            cond_expr: String::new(),
                            in_else,
                        };
                    }
                } else if ind < cur_indent && !trimmed.starts_with("def ") {
                    cur_indent = ind;
                }
            }
            if cur == 0 || cur == floor {
                break;
            }
            cur -= 1;
        }
        return EnclosingCondition::default();
    }

    let mut cur = unc_idx;
    let mut skipped_blocks: isize = 0;
    let mut in_else = false;

    while cur >= floor {
        let trimmed = src_lines[cur].trim();
        let line_opens = trimmed.chars().filter(|&c| c == '{').count() as isize;
        let line_closes = trimmed.chars().filter(|&c| c == '}').count() as isize;

        let is_else_start = (trimmed.starts_with("else") || trimmed.starts_with("} else"))
            && !trimmed.starts_with("else if")
            && !trimmed.starts_with("} else if");

        if is_else_start && skipped_blocks <= 0 {
            in_else = true;
            // Continue walking upward to find the corresponding `if (...)` header!
            if cur == 0 || cur == floor {
                break;
            }
            cur -= 1;
            skipped_blocks += 1;
            continue;
        }

        let is_if_hdr = trimmed.starts_with("if ")
            || trimmed.starts_with("if(")
            || trimmed.starts_with("} else if")
            || trimmed.starts_with("else if")
            || trimmed.starts_with("elseif")
            || trimmed.starts_with("elif ");

        if skipped_blocks <= 0 && (is_if_hdr || trimmed.starts_with("case ") || trimmed.contains("match (") || trimmed.contains("match(") || trimmed.contains("catch (") || trimmed.contains("catch(") || trimmed.starts_with("except")) {
            if is_if_hdr {
                let (header, cond_expr) = extract_balanced_cond_from(src_lines, cur);
                return EnclosingCondition {
                    header,
                    cond_expr,
                    in_else,
                };
            }
            return EnclosingCondition {
                header: src_lines[cur..=unc_idx.min(cur + 1)].join("\n"),
                cond_expr: String::new(),
                in_else,
            };
        }

        if cur != unc_idx {
            // Unclosed `{` on this line means we walked into an enclosing block; only count closed blocks
            skipped_blocks += line_closes - line_opens;
            if is_if_hdr && skipped_blocks == 0 && in_else {
                let (header, cond_expr) = extract_balanced_cond_from(src_lines, cur);
                return EnclosingCondition {
                    header,
                    cond_expr,
                    in_else: true,
                };
            }
        }

        if cur == 0 || cur == floor {
            break;
        }
        cur -= 1;
    }
    EnclosingCondition::default()
}

fn index_method_line_ranges(lines: &[&str]) -> BTreeMap<String, (usize, usize)> {
    let mut ranges = BTreeMap::new();
    let class_re = Regex::new(
        r"(?:export\s+)?(?:abstract\s+|final\s+|readonly\s+)*class\s+([A-Za-z_][A-Za-z0-9_]*)"
    ).unwrap();
    let fn_re = Regex::new(
        r"(?:public|protected|private|static|async|export|function|\s)*\b([A-Za-z_][A-Za-z0-9_]*)\s*(?:<[^>]*>)?\s*\([^)]*\)"
    ).unwrap();
    let go_fn_re = Regex::new(
        r"^func\s+(?:\([^)]+\)\s*)?([A-Za-z_][A-Za-z0-9_]*)\s*\("
    ).unwrap();
    let rust_fn_re = Regex::new(
        r"^(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:<[^>]*>)?\s*\("
    ).unwrap();
    let py_def_re = Regex::new(
        r"^(?:async\s+)?def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\("
    ).unwrap();
    let arrow_re = Regex::new(
        r"(?:export\s+)?(?:const|let|var)\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?:async\s*)?\([^)]*\)(?:\s*:\s*[^=]+)?\s*=>"
    ).unwrap();

    // First pass for Python indentation-based `def` blocks when the file uses `def name(...):` without braces
    let mut py_class: Option<(String, usize)> = None;
    for (idx, raw_line) in lines.iter().enumerate() {
        let trimmed = raw_line.trim();
        let ind = line_indent(raw_line);
        if let Some((_, c_ind)) = py_class {
            if !trimmed.is_empty() && !trimmed.starts_with('#') && ind <= c_ind && !trimmed.starts_with("class ") {
                py_class = None;
            }
        }
        if let Some(c_cap) = class_re.captures(trimmed) {
            if trimmed.ends_with(':') {
                py_class = Some((c_cap[1].to_string(), ind));
            }
        }
        if let Some(d_cap) = py_def_re.captures(trimmed) {
            let name = d_cap[1].to_string();
            let start = idx + 1;
            let mut end = start;
            for j in (idx + 1)..lines.len() {
                let t = lines[j].trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                if line_indent(lines[j]) <= ind {
                    break;
                }
                end = j + 1;
            }
            if let Some((ref cls, _)) = py_class {
                ranges.entry(format!("{}.{}", cls, name)).or_insert((start, end));
            }
            ranges.entry(name).or_insert((start, end));
        }
    }

    let mut current_class: Option<String> = None;
    let mut class_brace_depth: isize = 0;
    let mut class_seen_open = false;
    let mut brace_depth: isize = 0;

    let mut i = 0usize;
    while i < lines.len() {
        let raw_line = lines[i];
        let line = raw_line.trim();

        if current_class.is_none() {
            if let Some(c_cap) = class_re.captures(line) {
                current_class = Some(c_cap[1].to_string());
                class_brace_depth = brace_depth;
                class_seen_open = raw_line.contains('{');
            }
        }

        let is_control = line.starts_with("if")
            || line.starts_with("for")
            || line.starts_with("while")
            || line.starts_with("switch")
            || line.starts_with("catch")
            || line.starts_with("return");
        let name_opt = if is_control {
            None
        } else if let Some(cap) = go_fn_re.captures(line) {
            Some(cap[1].to_string())
        } else if let Some(cap) = rust_fn_re.captures(line) {
            Some(cap[1].to_string())
        } else if let Some(cap) = arrow_re.captures(line) {
            Some(cap[1].to_string())
        } else if line.contains("function ")
            || line.starts_with("public ")
            || line.starts_with("protected ")
            || line.starts_with("private ")
            || line.starts_with("static ")
            || line.starts_with("async ")
            || line.starts_with("export ")
            || ((line.ends_with('{') || line.contains("): ")) && line.contains('(') && !line.contains('='))
        {
            fn_re.captures(line).map(|c| c[1].to_string())
        } else {
            None
        };

        if let Some(name) = name_opt {
            if !matches!(name.as_str(), "if" | "for" | "while" | "switch" | "catch" | "__construct" | "constructor" | "else") {
                let start = i + 1;
                let mut depth = 0isize;
                let mut seen_open = false;
                let mut end = start;
                for j in i..lines.len() {
                    for ch in lines[j].chars() {
                        if ch == '{' {
                            depth += 1;
                            seen_open = true;
                        } else if ch == '}' {
                            depth -= 1;
                        }
                    }
                    if seen_open && depth <= 0 {
                        end = j + 1;
                        break;
                    }
                }
                if seen_open {
                    if let Some(ref cls) = current_class {
                        ranges.entry(format!("{}.{}", cls, name)).or_insert((start, end));
                    }
                    ranges.entry(name).or_insert((start, end));
                }
            }
        }

        for ch in raw_line.chars() {
            if ch == '{' {
                brace_depth += 1;
                if current_class.is_some() && brace_depth > class_brace_depth {
                    class_seen_open = true;
                }
            } else if ch == '}' {
                brace_depth -= 1;
                if current_class.is_some() && class_seen_open && brace_depth <= class_brace_depth {
                    current_class = None;
                    class_seen_open = false;
                }
            }
        }
        i += 1;
    }
    ranges
}

fn extract_ternary_condition(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut q_idx = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'?' {
            let next = bytes.get(i + 1).copied();
            if next == Some(b'.') || next == Some(b'?') {
                i += 2;
                continue;
            }
            q_idx = Some(i);
            break;
        }
        i += 1;
    }
    let qi = q_idx?;
    let after = &line[qi + 1..];
    if !after.contains(':') {
        return None;
    }
    let prefix = line[..qi].trim();
    let cond = prefix
        .strip_prefix("return ")
        .unwrap_or(prefix)
        .rsplit('=')
        .next()
        .unwrap_or(prefix)
        .trim();
    (!cond.is_empty()).then_some(cond)
}

fn synthesize_scenario_for_snippet(
    target: &TargetDefinition,
    src_rel: &str,
    snippet: &str,
    enclosing: &EnclosingCondition,
    full_source: &str,
    target_cov: &UncoveredTarget,
    index: &ProjectIndex,
) -> Option<ScenarioDefinition> {
    let base = target.scenarios.first()?.clone();
    let target_prefix = target.id.replace("::", "_").replace('\\', "_").replace('.', "_");
    let profile = clinch_core::LanguageProfile::infer(src_rel, &target.id);
    let is_php = profile.is_php();
    let line_num = target_cov.line;
    let arm_suffix = target_cov
        .missed_arm
        .map(|a| format!("_a{}", a))
        .unwrap_or_default();
    let cur_line = full_source
        .lines()
        .nth(line_num.saturating_sub(1))
        .unwrap_or_else(|| snippet.lines().next().unwrap_or(""))
        .trim();
    let want_true = match target_cov.missed_arm {
        Some(1) => false,
        Some(0) => true,
        _ => !enclosing.in_else,
    };

    // 1. Uncovered `catch (...)` / `except ...` block -> force a mockable dependency to throw an exception
    if snippet.contains("catch (") || snippet.contains("catch(") || snippet.contains("except ") || snippet.contains("except:") {
        let is_already_throwing = |eff_target: &str| -> bool {
            target.scenarios.iter().any(|s| {
                s.mocks.iter().any(|m| match m {
                    MockReferenceOrInline::Inline(f) => {
                        f.target == eff_target && f.returns.iter().any(|r| r.exception.is_some())
                    }
                    _ => false,
                })
            })
        };
        if let Some(eff) = target
            .detected_side_effects
            .iter()
            .find(|e| {
                e.mockable
                    && (e.effect_type == "interface_call" || e.effect_type == "service_call")
                    && !is_already_throwing(&e.target)
            })
            .or_else(|| {
                target.detected_side_effects.iter().find(|e| {
                    e.mockable && (e.effect_type == "interface_call" || e.effect_type == "service_call")
                })
            })
        {
            let mut sc = base.clone();
            sc.name = format!("{}_cov_catch_L{}", target_prefix, line_num);
            sc.locked = false;
            sc.stale = false;
            sc.tags = vec!["coverage_guided".to_string(), "exception_path".to_string()];
            sc.mocks = vec![MockReferenceOrInline::Inline(FixtureDefinition {
                target: eff.target.clone(),
                when_args: Vec::new(),
                returns: vec![FixtureReturn {
                    return_value: None,
                    exception: Some(FixtureException {
                        exception_type: profile.default_exception_type.to_string(),
                        message: Some("simulated coverage failure".to_string()),
                    }),
                }],
                mutate_args: BTreeMap::new(),
                expect_calls: None,
            })];
            return Some(sc);
        }
    }

    // 1b-pre. Inline ternary (`cond ? a : b`), nullish/optional-chain (`param?.prop ?? b`, `param ?? b`), and `isNaN(param)`
    if let Some(tcond) = extract_ternary_condition(cur_line) {
        if let Some(assigns) = clinch_core::solve_condition_for_params(
            tcond,
            &target.signature.parameters,
            want_true,
        ) {
            if !assigns.is_empty() {
                if let Value::Object(mut map) = base.inputs.clone() {
                    for (k, v) in assigns {
                        map.insert(k, v);
                    }
                    let mut sc = base.clone();
                    sc.name = format!("{}_cov_ternary_L{}{}", target_prefix, line_num, arm_suffix);
                    sc.locked = false;
                    sc.stale = false;
                    sc.tags = vec!["coverage_guided".to_string(), "ternary_branch".to_string()];
                    sc.inputs = Value::Object(map);
                    return Some(sc);
                }
            }
        }
    }

    if profile.has_js_special_numbers {
        let nan_re = Regex::new(r"\b(?:Number\.)?isNaN\s*\(\s*([A-Za-z_][A-Za-z0-9_]*)").unwrap();
        if want_true {
            if let Some(cap) = nan_re.captures(cur_line).or_else(|| nan_re.captures(snippet)) {
                let pname = &cap[1];
                if target.signature.parameters.iter().any(|p| p.name == pname) {
                    if let Value::Object(mut map) = base.inputs.clone() {
                        map.insert(pname.to_string(), json!({ "$type": "Number", "value": "NaN" }));
                        let mut sc = base.clone();
                        sc.name = format!("{}_cov_nan_{}_L{}{}", target_prefix, pname, line_num, arm_suffix);
                        sc.locked = false;
                        sc.stale = false;
                        sc.tags = vec!["coverage_guided".to_string(), "nan_branch".to_string()];
                        sc.inputs = Value::Object(map);
                        return Some(sc);
                    }
                }
            }
        }

        // Optional chaining / nullish fallback (`opts?.prop ?? fallback` or `opts?.prop`)
        let opt_prop_re = Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*)\??\.([A-Za-z_][A-Za-z0-9_]*)\s*(?:\?\?|\|\|)").unwrap();
        let opt_chain_only_re = Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*)\?\.([A-Za-z_][A-Za-z0-9_]*)").unwrap();
        if let Some(cap) = opt_prop_re.captures(cur_line).or_else(|| {
            matches!(target_cov.kind, Some(BranchKind::CondExpr | BranchKind::BinaryExpr))
                .then(|| opt_chain_only_re.captures(cur_line))
                .flatten()
        }) {
            let pname = &cap[1];
            let field = &cap[2];
            if target.signature.parameters.iter().any(|p| p.name == pname) {
                if let Value::Object(mut map) = base.inputs.clone() {
                    let val = if !want_true {
                        json!({})
                    } else {
                        let mut obj = match map.get(pname) {
                            Some(Value::Object(m)) => m.clone(),
                            _ => Map::new(),
                        };
                        obj.insert(field.to_string(), json!("test"));
                        Value::Object(obj)
                    };
                    map.insert(pname.to_string(), val);
                    let mut sc = base.clone();
                    sc.name = format!(
                        "{}_cov_optprop_{}_{}_L{}{}",
                        target_prefix, pname, field, line_num, arm_suffix
                    );
                    sc.locked = false;
                    sc.stale = false;
                    sc.tags = vec!["coverage_guided".to_string(), "nullish_branch".to_string()];
                    sc.inputs = Value::Object(map);
                    return Some(sc);
                }
            }
        }

        // Top-level parameter nullish/falsy fallback (`param ?? default` or `param || default`)
        let top_nullish_re = Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*(?:\?\?|\|\|)").unwrap();
        if !want_true {
            for cap in top_nullish_re.captures_iter(cur_line) {
                let pname = &cap[1];
                if target.signature.parameters.iter().any(|p| p.name == pname) {
                    if let Value::Object(mut map) = base.inputs.clone() {
                        map.insert(pname.to_string(), Value::Null);
                        let mut sc = base.clone();
                        sc.name = format!("{}_cov_nullish_{}_L{}{}", target_prefix, pname, line_num, arm_suffix);
                        sc.locked = false;
                        sc.stale = false;
                        sc.tags = vec!["coverage_guided".to_string(), "nullish_branch".to_string()];
                        sc.inputs = Value::Object(map);
                        return Some(sc);
                    }
                }
            }
        }
    }

    // 1b. Joint multi-parameter / compound / arithmetic / else / implicit-else branch condition solver
    if !enclosing.cond_expr.is_empty() {
        let ce = &enclosing.cond_expr;
        let is_multi_param = ce.contains("&&")
            || ce.contains("||")
            || ce.contains(" and ")
            || ce.contains(" or ")
            || ce.contains('+')
            || ce.contains('-')
            || ce.contains('*')
            || enclosing.in_else
            || target_cov.missed_arm == Some(1)
            || target
                .signature
                .parameters
                .iter()
                .filter(|p| !p.name.is_empty() && ce.contains(&p.name))
                .count()
                >= 2;
        if is_multi_param {
            if let Some(assigns) = clinch_core::solve_condition_for_params(
                ce,
                &target.signature.parameters,
                want_true,
            ) {
                if !assigns.is_empty() {
                    if let Value::Object(mut map) = base.inputs.clone() {
                        for (k, v) in assigns {
                            map.insert(k, v);
                        }
                        let mut sc = base.clone();
                        sc.name = format!("{}_cov_joint_L{}{}", target_prefix, line_num, arm_suffix);
                        sc.locked = false;
                        sc.stale = false;
                        sc.tags = vec!["coverage_guided".to_string(), "joint_branch".to_string()];
                        sc.inputs = Value::Object(map);
                        return Some(sc);
                    }
                }
            }
        }
    }

    // 2. Regex branch (`preg_match`, `.test(`, `.exec(`, `.match(`)
    let rx_const_re = Regex::new(
        r"(?:preg_match\s*\(\s*(?:self::|static::)?([A-Z0-9_]+)\s*,\s*\$?([A-Za-z_][A-Za-z0-9_]*)\b|\b([A-Za-z_][A-Za-z0-9_]*)\.(?:test|exec)\s*\(\s*([A-Za-z_][A-Za-z0-9_]*))"
    ).unwrap();
    if let Some(cap) = rx_const_re.captures(snippet) {
        let (rx_name, param_name) = if let (Some(rc), Some(pn)) = (cap.get(1), cap.get(2)) {
            (rc.as_str(), pn.as_str())
        } else if let (Some(rc), Some(pn)) = (cap.get(3), cap.get(4)) {
            (rc.as_str(), pn.as_str())
        } else {
            ("", "")
        };
        if !rx_name.is_empty() && target.signature.parameters.iter().any(|p| p.name == param_name) {
            let pat_re = Regex::new(&format!(
                r#"(?s)(?:const|let|var)\s+{}\s*=\s*(?:'([/#~][^']+)'|"([/#~][^"]+)"|/([^/\n\\]+(?:\\.[^/\n\\]*)*)/[gimsuy]*)"#,
                regex::escape(rx_name)
            )).unwrap();
            if let Some(pcap) = pat_re.captures(full_source) {
                let raw_pat = pcap.get(1).or_else(|| pcap.get(2)).or_else(|| pcap.get(3)).map(|m| m.as_str()).unwrap_or("");
                let negated = snippet.contains("!preg_match") || snippet.contains(&format!("!{}.test", rx_name)) || snippet.contains("=== false") || snippet.contains("=== 0");
                let sample = if negated {
                    invalid_sample_from_regex(raw_pat).or_else(|| sample_from_regex(raw_pat))
                } else {
                    sample_from_regex(raw_pat)
                };
                if let Some(s_val) = sample {
                    if let Value::Object(mut map) = base.inputs.clone() {
                        map.insert(param_name.to_string(), json!(s_val));
                        let mut sc = base.clone();
                        sc.name = format!("{}_cov_regex_{}_L{}", target_prefix, param_name, line_num);
                        sc.locked = false;
                        sc.stale = false;
                        sc.tags = vec!["coverage_guided".to_string(), "regex_branch".to_string()];
                        sc.inputs = Value::Object(map);
                        return Some(sc);
                    }
                }
            }
        }
    }
    let rx_inline_re = Regex::new(
        r#"(?:preg_match\s*\(\s*['"](/[^'"]+/)['"]\s*,\s*\$([A-Za-z_][A-Za-z0-9_]*)|/([^/\n\\]+(?:\\.[^/\n\\]*)*)/[gimsuy]*\.(?:test|exec)\s*\(\s*([A-Za-z_][A-Za-z0-9_]*))"#,
    ).unwrap();
    if let Some(cap) = rx_inline_re.captures(snippet) {
        let (pat, param_name) = if let (Some(p), Some(pn)) = (cap.get(1), cap.get(2)) {
            (p.as_str(), pn.as_str())
        } else if let (Some(p), Some(pn)) = (cap.get(3), cap.get(4)) {
            (p.as_str(), pn.as_str())
        } else {
            ("", "")
        };
        if !pat.is_empty() && target.signature.parameters.iter().any(|p| p.name == param_name) {
            let negated = snippet.contains("!preg_match") || snippet.contains("!.test(");
            let sample = if negated {
                invalid_sample_from_regex(pat).or_else(|| sample_from_regex(pat))
            } else {
                sample_from_regex(pat)
            };
            if let Some(s_val) = sample {
                if let Value::Object(mut map) = base.inputs.clone() {
                    map.insert(param_name.to_string(), json!(s_val));
                    let mut sc = base.clone();
                    sc.name = format!("{}_cov_regex_{}_L{}", target_prefix, param_name, line_num);
                    sc.locked = false;
                    sc.stale = false;
                    sc.tags = vec!["coverage_guided".to_string(), "regex_branch".to_string()];
                    sc.inputs = Value::Object(map);
                    return Some(sc);
                }
            }
        }
    }

    // 3. Constructor-state literal / boolean comparison & truthy/falsy guards (`$this->prop === 'lit'`, `this.prop`, `self.prop`)
    let ctor_lit_re = Regex::new(
        r#"(?:\$this->|this\.|self\.)([A-Za-z_][A-Za-z0-9_]*)\s*(?:===?|!==?)\s*(?:'([A-Za-z0-9_./:-]{1,32})'|"([A-Za-z0-9_./:-]{1,32})"|(true|false|True|False)|(-?\d+))"#
    ).unwrap();
    if let Some(cap) = ctor_lit_re.captures(snippet) {
        let prop = &cap[1];
        if target.signature.constructor_args.iter().any(|c| c.name == prop) {
            let val = if let Some(s) = cap.get(2).or_else(|| cap.get(3)) {
                json!(s.as_str())
            } else if let Some(b) = cap.get(4) {
                json!(b.as_str().eq_ignore_ascii_case("true"))
            } else if let Some(n) = cap.get(5) {
                json!(n.as_str().parse::<i64>().unwrap_or(0))
            } else {
                Value::Null
            };
            let mut sc = base.clone();
            sc.name = format!("{}_cov_ctor_{}_L{}{}", target_prefix, prop, line_num, arm_suffix);
            sc.locked = false;
            sc.stale = false;
            sc.tags = vec!["coverage_guided".to_string(), "ctor_state".to_string()];
            sc.constructor_overrides.insert(prop.to_string(), val);
            return Some(sc);
        }
    }
    let ctor_bool_re = Regex::new(r"(?:if|elif)\s*\(?\s*(!\s*|not\s+)?(?:\$this->|this\.|self\.)([A-Za-z_][A-Za-z0-9_]*)\s*\)?:?").unwrap();
    if let Some(cap) = ctor_bool_re.captures(cur_line).or_else(|| ctor_bool_re.captures(snippet)) {
        let negated = cap.get(1).is_some();
        let prop = &cap[2];
        if let Some(cp) = target.signature.constructor_args.iter().find(|c| c.name == prop) {
            let desired_present = if negated { !want_true } else { want_true };
            let cpl = cp.param_type.to_ascii_lowercase();
            let val = if !desired_present {
                if cpl == "bool" || cpl == "boolean" {
                    json!(false)
                } else {
                    Value::Null
                }
            } else if cpl == "string" {
                json!("test")
            } else if cpl.contains("array") || cpl.ends_with("[]") {
                json!(["test"])
            } else {
                json!(true)
            };
            let mut sc = base.clone();
            sc.name = format!("{}_cov_ctorbool_{}_L{}{}", target_prefix, prop, line_num, arm_suffix);
            sc.locked = false;
            sc.stale = false;
            sc.tags = vec!["coverage_guided".to_string(), "ctor_state".to_string()];
            sc.constructor_overrides.insert(prop.to_string(), val);
            return Some(sc);
        }
    }

    // 4. Lookup-table / key-existence branch (`TABLE[p]`, `isset($table[$p])`, `array_key_exists($p, $table)`)
    let tbl_re = Regex::new(
        r"(?:\$this->|(?:self|static)::\$?)?([A-Za-z_][A-Za-z0-9_]*)\[\s*\$?([A-Za-z_][A-Za-z0-9_]*)\s*\]|array_key_exists\s*\(\s*\$([A-Za-z_][A-Za-z0-9_]*)\s*,\s*(?:\$this->|(?:self|static)::\$?)?([A-Za-z_][A-Za-z0-9_]*)\s*\)"
    ).unwrap();
    for cap in tbl_re.captures_iter(snippet) {
        let (tbl, pname) = if let (Some(t), Some(p)) = (cap.get(1), cap.get(2)) {
            (t.as_str(), p.as_str())
        } else if let (Some(p), Some(t)) = (cap.get(3), cap.get(4)) {
            (t.as_str(), p.as_str())
        } else {
            continue;
        };
        if target.signature.parameters.iter().any(|p| p.name == pname) {
            if let Some(keys) = index.lookup_keys_for_file(src_rel, tbl) {
                if let Some(first_key) = keys.first() {
                    if let Value::Object(mut map) = base.inputs.clone() {
                        map.insert(pname.to_string(), json!(first_key));
                        let mut sc = base.clone();
                        sc.name = format!("{}_cov_tbl_{}_L{}", target_prefix, pname, line_num);
                        sc.locked = false;
                        sc.stale = false;
                        sc.tags = vec!["coverage_guided".to_string(), "lookup_branch".to_string()];
                        sc.inputs = Value::Object(map);
                        return Some(sc);
                    }
                }
            }
        }
    }
    let key_in_re = Regex::new(
        r#"['"]([A-Za-z0-9_.-]+)['"]\s+in\s+([A-Za-z_][A-Za-z0-9_]*)|isset\s*\(\s*\$([A-Za-z_][A-Za-z0-9_]*)\[['"]([A-Za-z0-9_.-]+)['"]\]"#
    ).unwrap();
    if let Some(cap) = key_in_re.captures(snippet) {
        let (pname, key) = if let (Some(k), Some(p)) = (cap.get(1), cap.get(2)) {
            (p.as_str(), k.as_str())
        } else if let (Some(p), Some(k)) = (cap.get(3), cap.get(4)) {
            (p.as_str(), k.as_str())
        } else {
            ("", "")
        };
        if !pname.is_empty() && target.signature.parameters.iter().any(|p| p.name == pname) {
            if let Value::Object(mut map) = base.inputs.clone() {
                let mut obj = match map.get(pname) {
                    Some(Value::Object(m)) => m.clone(),
                    _ => Map::new(),
                };
                if !obj.contains_key(key) {
                    obj.insert(key.to_string(), json!("test"));
                    map.insert(pname.to_string(), Value::Object(obj));
                    let mut sc = base.clone();
                    sc.name = format!("{}_cov_key_{}_L{}", target_prefix, key, line_num);
                    sc.locked = false;
                    sc.stale = false;
                    sc.tags = vec!["coverage_guided".to_string(), "key_branch".to_string()];
                    sc.inputs = Value::Object(map);
                    return Some(sc);
                }
            }
        }
    }

    // 5. Type-guard / instanceof branch (polarity-aware for missed true or missed false arm)
    let inst_re = Regex::new(r"\$?([A-Za-z_][A-Za-z0-9_]*)\s+instanceof\s+([A-Za-z0-9_\\]+)").unwrap();
    if let Some(cap) = inst_re.captures(snippet) {
        let pname = &cap[1];
        let raw_cls_name = &cap[2];
        let resolved_php_use = if is_php && !raw_cls_name.contains('\\') {
            Regex::new(&format!(r"(?m)^\s*use\s+([A-Za-z0-9_\\]+\\{})\s*;", regex::escape(raw_cls_name)))
                .ok()
                .and_then(|re| re.captures(full_source))
                .map(|c| c[1].trim_start_matches('\\').to_string())
        } else {
            None
        };
        let cls_name = resolved_php_use.as_deref().unwrap_or(raw_cls_name);
        if target.signature.parameters.iter().any(|p| p.name == pname) {
            let dto = if !want_true {
                json!("non_instance")
            } else if let Some(cls) = index.resolve_class(cls_name).or_else(|| index.resolve_implementer(cls_name)) {
                let mut obj = if cls.private_constructor && !cls.static_factories.is_empty() {
                    let factory = cls
                        .static_factories
                        .iter()
                        .find(|f| {
                            !f.parameters.iter().any(|p| {
                                let pt = p.param_type.trim();
                                pt == cls.short_name || pt.ends_with(&format!("\\{}", cls.short_name))
                            })
                        })
                        .unwrap_or(&cls.static_factories[0]);
                    json!({ "$type": cls.name, "$factory": factory.name, "$ctor": [] })
                } else {
                    json!({ "$type": cls.name, "$ctor": [] })
                };
                if profile.emit_dto_source_file && !cls.source_file.is_empty() {
                    obj["$source_file"] = json!(cls.source_file);
                }
                obj
            } else {
                json!({ "$type": "AutoMock", "class": cls_name.trim_start_matches('\\') })
            };
            if let Value::Object(mut map) = base.inputs.clone() {
                map.insert(pname.to_string(), dto);
                let mut sc = base.clone();
                sc.name = format!("{}_cov_inst_{}_L{}{}", target_prefix, sanitize_tag(cls_name), line_num, arm_suffix);
                sc.locked = false;
                sc.stale = false;
                sc.tags = vec!["coverage_guided".to_string(), "type_guard".to_string()];
                sc.inputs = Value::Object(map);
                return Some(sc);
            }
        }
    }
    let type_fn_re = Regex::new(
        r#"(?:typeof\s+([A-Za-z_][A-Za-z0-9_]*)\s*(===?|!==?)\s*['"]([a-z]+)['"]|(Array\.isArray|is_array|is_string|is_int|is_float|is_bool|is_callable|is_numeric|is_object|callable)\s*\(\s*\$?([A-Za-z_][A-Za-z0-9_]*)\s*\)|isinstance\s*\(\s*([A-Za-z_][A-Za-z0-9_]*)\s*,\s*([A-Za-z_][A-Za-z0-9_]*)\s*\))"#
    ).unwrap();
    if let Some(cap) = type_fn_re.captures(snippet) {
        let (pname, val) = if let (Some(p), Some(op), Some(t)) = (cap.get(1), cap.get(2), cap.get(3)) {
            let match_desired = if op.as_str().starts_with('!') { !want_true } else { want_true };
            let v = if !match_desired {
                match t.as_str() {
                    "string" => json!(123),
                    "number" | "boolean" | "object" | "function" => json!("non_matching_type"),
                    _ => Value::Null,
                }
            } else {
                match t.as_str() {
                    "string" => json!("test"),
                    "number" => json!(1),
                    "boolean" => json!(true),
                    "object" => json!({}),
                    "function" => json!({ "$type": "Callback", "returns": null }),
                    _ => Value::Null,
                }
            };
            (p.as_str(), v)
        } else if let (Some(f), Some(p)) = (cap.get(4), cap.get(5)) {
            let v = if !want_true {
                match f.as_str() {
                    "is_string" | "is_numeric" => json!(123),
                    "Array.isArray" | "is_array" | "is_int" | "is_float" | "is_bool" | "is_callable" | "is_object" | "callable" => {
                        json!("non_matching_type")
                    }
                    _ => Value::Null,
                }
            } else {
                match f.as_str() {
                    "Array.isArray" | "is_array" => json!(["test"]),
                    "is_string" => json!("test"),
                    "is_int" => json!(1),
                    "is_float" => json!(1.5),
                    "is_bool" => json!(true),
                    "is_callable" | "callable" => json!({ "$type": "Callback", "returns": null }),
                    "is_numeric" => json!("42"),
                    "is_object" => json!({}),
                    _ => Value::Null,
                }
            };
            (p.as_str(), v)
        } else if let (Some(p), Some(cls)) = (cap.get(6), cap.get(7)) {
            let v = if !want_true {
                match cls.as_str() {
                    "str" => json!(123),
                    _ => json!("non_matching_type"),
                }
            } else {
                match cls.as_str() {
                    "str" => json!("test"),
                    "int" => json!(1),
                    "float" => json!(1.5),
                    "bool" => json!(true),
                    "list" => json!(["test"]),
                    "dict" => json!({}),
                    other => json!({ "$type": "AutoMock", "class": other }),
                }
            };
            (p.as_str(), v)
        } else {
            ("", Value::Null)
        };
        if !pname.is_empty() && !val.is_null() && target.signature.parameters.iter().any(|p| p.name == pname) {
            if let Value::Object(mut map) = base.inputs.clone() {
                map.insert(pname.to_string(), val);
                let mut sc = base.clone();
                sc.name = format!("{}_cov_type_{}_L{}{}", target_prefix, pname, line_num, arm_suffix);
                sc.locked = false;
                sc.stale = false;
                sc.tags = vec!["coverage_guided".to_string(), "type_guard".to_string()];
                sc.inputs = Value::Object(map);
                return Some(sc);
            }
        }
    }

    // 5b. Collection / string length guards (`count($p) > N`, `p.length === N`, `len(p) > N`)
    let len_cmp_re = Regex::new(
        r"(?:count\s*\(\s*\$([A-Za-z_][A-Za-z0-9_]*)\s*\)|len\s*\(\s*([A-Za-z_][A-Za-z0-9_]*)\s*\)|\b([A-Za-z_][A-Za-z0-9_]*)\.length)\s*(===|!==|<=|>=|==|!=|<|>)\s*(\d+)"
    ).unwrap();
    if let Some(cap) = len_cmp_re.captures(snippet) {
        let pname = cap.get(1).or_else(|| cap.get(2)).or_else(|| cap.get(3)).map(|m| m.as_str()).unwrap_or("");
        let op = &cap[4];
        if let (Some(param), Ok(n)) = (
            target.signature.parameters.iter().find(|p| p.name == pname),
            cap[5].parse::<usize>(),
        ) {
            let k = if (matches!(op, "===" | "==") && n == 0)
                || (op == "<=" && n == 0)
                || (op == "<" && n <= 1)
            {
                0
            } else if matches!(op, ">" | "!=" | "!==") {
                (n + 1).min(8)
            } else if matches!(op, ">=" | "===" | "==" | "<=") {
                n.min(8)
            } else {
                // `<` with n > 1
                n.saturating_sub(1).min(8)
            };
            let pt_lower = param.param_type.to_lowercase();
            let is_string = pt_lower.contains("string")
                && !pt_lower.contains("[]")
                && !pt_lower.contains("array<");
            let val = if is_string {
                json!("a".repeat(k))
            } else {
                let elem = if pt_lower.contains("number") || pt_lower.contains("int") {
                    json!(1)
                } else {
                    json!("test")
                };
                Value::Array(vec![elem; k])
            };
            if let Value::Object(mut map) = base.inputs.clone() {
                map.insert(pname.to_string(), val);
                let mut sc = base.clone();
                sc.name = format!("{}_cov_len_{}_{}_L{}", target_prefix, pname, k, line_num);
                sc.locked = false;
                sc.stale = false;
                sc.tags = vec!["coverage_guided".to_string(), "length_branch".to_string()];
                sc.inputs = Value::Object(map);
                return Some(sc);
            }
        }
    }

    // 6. Numeric comparison branch (`p < N`, `p <= N`, `p > N`, `p >= N`, `p === N`)
    let num_cmp_re = Regex::new(
        r"\$?([A-Za-z_][A-Za-z0-9_]*)\b\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+(?:\.\d+)?)"
    ).unwrap();
    if let Some(cap) = num_cmp_re.captures(snippet) {
        let pname = &cap[1];
        let op = &cap[2];
        if target.signature.parameters.iter().any(|p| p.name == pname) {
            if let Ok(n) = cap[3].parse::<i64>() {
                let target_val = match op {
                    "<" => n - 1,
                    ">" => n + 1,
                    "!=" | "!==" => n + 1,
                    _ => n,
                };
                if let Value::Object(mut map) = base.inputs.clone() {
                    map.insert(pname.to_string(), json!(target_val));
                    let mut sc = base.clone();
                    sc.name = format!("{}_cov_num_{}_{}_L{}", target_prefix, pname, target_val, line_num);
                    sc.locked = false;
                    sc.stale = false;
                    sc.tags = vec!["coverage_guided".to_string(), "numeric_branch".to_string()];
                    sc.inputs = Value::Object(map);
                    return Some(sc);
                }
            }
        }
    }

    // 6b. Cross-parameter equality / inequality (`$p1 === $p2`, `p1 !== p2`)
    let peq_re = Regex::new(
        r"(?:^|[^A-Za-z0-9_.>])\$?([A-Za-z_][A-Za-z0-9_]*)\s*(===|!==|==|!=)\s*\$?([A-Za-z_][A-Za-z0-9_]*)\b"
    ).unwrap();
    for cap in peq_re.captures_iter(snippet) {
        let p1 = &cap[1];
        let op = &cap[2];
        let p2 = &cap[3];
        if p1 != p2
            && target.signature.parameters.iter().any(|p| p.name == p1)
            && target.signature.parameters.iter().any(|p| p.name == p2)
        {
            if let Value::Object(mut map) = base.inputs.clone() {
                let updated = if op == "===" || op == "==" {
                    if let Some(v1) = map.get(p1).cloned() {
                        if !v1.is_null() || map.get(p2) != Some(&v1) {
                            map.insert(p2.to_string(), v1);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    let v1 = map.get(p1).cloned();
                    let v2 = map.get(p2).cloned();
                    if v1 == v2 {
                        let diff = match v1 {
                            Some(Value::String(s)) => json!(format!("{}_diff", s)),
                            Some(Value::Number(n)) => {
                                if let Some(i) = n.as_i64() {
                                    json!(i + 1)
                                } else if let Some(f) = n.as_f64() {
                                    json!(f + 1.0)
                                } else {
                                    json!("diff")
                                }
                            }
                            Some(Value::Bool(b)) => json!(!b),
                            Some(Value::Array(mut arr)) => {
                                arr.push(json!("diff"));
                                Value::Array(arr)
                            }
                            _ => json!("diff"),
                        };
                        map.insert(p2.to_string(), diff);
                        true
                    } else {
                        false
                    }
                };
                if updated {
                    let mut sc = base.clone();
                    sc.name = format!("{}_cov_peq_{}_{}_L{}", target_prefix, p1, p2, line_num);
                    sc.locked = false;
                    sc.stale = false;
                    sc.tags = vec!["coverage_guided".to_string(), "param_eq_branch".to_string()];
                    sc.inputs = Value::Object(map);
                    return Some(sc);
                }
            }
        }
    }

    // 7. Negated boolean / falsy guard (`if (!$p)`, `if (!p)`, `if not p:`, `p === false`, `p is True`)
    let neg_bool_re = Regex::new(
        r"(?:(?:if|elif)\s*(?:\(\s*!\$?|\s+not\s+)([A-Za-z_][A-Za-z0-9_]*)\s*(?:\)|:)|\$?([A-Za-z_][A-Za-z0-9_]*)\s*(?:===?|is)\s*(true|false|True|False))"
    ).unwrap();
    if let Some(cap) = neg_bool_re.captures(snippet) {
        let (pname, desired) = if let Some(p) = cap.get(1) {
            (p.as_str(), false)
        } else if let (Some(p), Some(b)) = (cap.get(2), cap.get(3)) {
            (p.as_str(), b.as_str().eq_ignore_ascii_case("true"))
        } else {
            ("", false)
        };
        if !pname.is_empty() && target.signature.parameters.iter().any(|p| p.name == pname) {
            if let Value::Object(mut map) = base.inputs.clone() {
                map.insert(pname.to_string(), json!(desired));
                let mut sc = base.clone();
                sc.name = format!("{}_cov_bool_{}_{}_L{}", target_prefix, pname, desired, line_num);
                sc.locked = false;
                sc.stale = false;
                sc.tags = vec!["coverage_guided".to_string(), "bool_branch".to_string()];
                sc.inputs = Value::Object(map);
                return Some(sc);
            }
        }
    }

    // 8. Uncovered literal comparison (`=== 'lit'` or `'lit' =>` or `case 'lit':`)
    let lit_re = Regex::new(r#"(?:===?\s*|case\s+|['"]\s*=>|includes\(|startsWith\()\s*['"]([A-Za-z0-9_./:-]{1,32})['"]"#).unwrap();
    if let Some(cap) = lit_re.captures(snippet) {
        let lit = &cap[1];
        for p in &target.signature.parameters {
            if p.param_type.to_lowercase().contains("string") || p.param_type == "mixed" || p.param_type == "any" {
                let mut sc = base.clone();
                sc.name = format!("{}_cov_lit_{}_L{}", target_prefix, sanitize_tag(lit), line_num);
                sc.locked = false;
                sc.stale = false;
                sc.tags = vec!["coverage_guided".to_string(), "literal_branch".to_string()];
                if let Value::Object(mut map) = sc.inputs.clone() {
                    map.insert(p.name.clone(), json!(lit));
                    sc.inputs = Value::Object(map);
                    return Some(sc);
                }
            }
        }
        // Also check if a mocked dependency method (like request->getMethod()) is compared to lit
        if let Some(eff) = target.detected_side_effects.iter().find(|e| {
            e.mockable
                && (e.effect_type == "interface_call" || e.effect_type == "service_call")
                && snippet.contains(e.target.split('.').last().unwrap_or(""))
        }) {
            let mut sc = base.clone();
            sc.name = format!("{}_cov_mocklit_{}_L{}", target_prefix, sanitize_tag(lit), line_num);
            sc.locked = false;
            sc.stale = false;
            sc.tags = vec!["coverage_guided".to_string(), "mock_literal".to_string()];
            sc.mocks.push(MockReferenceOrInline::Inline(FixtureDefinition {
                target: eff.target.clone(),
                when_args: Vec::new(),
                returns: vec![FixtureReturn {
                    return_value: Some(json!(lit)),
                    exception: None,
                }],
                mutate_args: BTreeMap::new(),
                expect_calls: None,
            }));
            return Some(sc);
        }
    }

    // 9. Uncovered repeated-call / "already set" / cache hit guard
    if (snippet.contains("already") || snippet.contains("Cache") || snippet.contains("cache"))
        && target.kind == clinch_core::TargetKind::Method
    {
        if let Some(method_name) = target.id.rsplit(|c| c == ':' || c == '.').next() {
            let mut sc = base.clone();
            sc.name = format!("{}_cov_repeat_L{}", target_prefix, line_num);
            sc.locked = false;
            sc.stale = false;
            sc.tags = vec!["coverage_guided".to_string(), "stateful_repeat".to_string()];
            let args: Vec<Value> = if let Value::Object(ref map) = sc.inputs {
                target
                    .signature
                    .parameters
                    .iter()
                    .filter_map(|p| map.get(&p.name).cloned())
                    .collect()
            } else {
                Vec::new()
            };
            sc.setup_calls.push(SetupCall {
                method: method_name.to_string(),
                args,
            });
            return Some(sc);
        }
    }

    // 10. Uncovered null / None / nil check (`=== null`, `=== undefined`, `is None`, `is not None`, `== nil`, `!= nil`, `isNull(...)`)
    let null_cmp_re = Regex::new(
        r"(?:\b([A-Za-z_][A-Za-z0-9_]*)\s*(===?|!==?|is not|is)\s*(null|undefined|None|nil)\b|\$?([A-Za-z_][A-Za-z0-9_]*)\s*(?:===?|!==?)\s*(null|undefined|nil))"
    ).unwrap();
    if let Some(cap) = null_cmp_re.captures(snippet) {
        let pname = cap.get(1).or_else(|| cap.get(4)).map(|m| m.as_str()).unwrap_or("");
        let op = cap.get(2).map(|m| m.as_str()).unwrap_or("==");
        let neg_op = op.starts_with('!') || op == "is not";
        let want_null = if neg_op { !want_true } else { want_true };
        if let Some(param) = target.signature.parameters.iter().find(|p| p.name == pname).or_else(|| target.signature.parameters.first()) {
            let mut sc = base.clone();
            sc.name = format!("{}_cov_null_L{}{}", target_prefix, line_num, arm_suffix);
            sc.locked = false;
            sc.stale = false;
            sc.tags = vec!["coverage_guided".to_string(), "null_branch".to_string()];
            if let Value::Object(mut map) = sc.inputs.clone() {
                map.insert(param.name.clone(), if want_null { Value::Null } else { json!("test") });
                sc.inputs = Value::Object(map);
                return Some(sc);
            }
        }
    } else if snippet.contains("isNull(") {
        if let Some(p) = target.signature.parameters.first() {
            let mut sc = base.clone();
            sc.name = format!("{}_cov_null_L{}", target_prefix, line_num);
            sc.locked = false;
            sc.stale = false;
            sc.tags = vec!["coverage_guided".to_string(), "null_branch".to_string()];
            if let Value::Object(mut map) = sc.inputs.clone() {
                map.insert(p.name.clone(), Value::Null);
                sc.inputs = Value::Object(map);
                return Some(sc);
            }
        }
    }

    // 11. Uncovered property access on object parameter (`param.field`)
    for p in &target.signature.parameters {
        let prop_re = Regex::new(&format!(r"\b{}\??\.([A-Za-z_][A-Za-z0-9_]*)", regex::escape(&p.name))).unwrap();
        if let Some(cap) = prop_re.captures(snippet) {
            let field = &cap[1];
            let mut sc = base;
            sc.name = format!("{}_cov_prop_{}_L{}", target_prefix, field, line_num);
            sc.locked = false;
            sc.stale = false;
            sc.tags = vec!["coverage_guided".to_string(), "prop_branch".to_string()];
            if let Value::Object(mut map) = sc.inputs.clone() {
                let mut obj = match map.get(&p.name) {
                    Some(Value::Object(m)) => m.clone(),
                    _ => Map::new(),
                };
                if !obj.contains_key(field) {
                    obj.insert(field.to_string(), json!("test"));
                    map.insert(p.name.clone(), Value::Object(obj));
                    sc.inputs = Value::Object(map);
                    return Some(sc);
                }
            }
            break;
        }
    }

    None
}

fn coverage_scenario_fingerprint(sc: &ScenarioDefinition) -> String {
    serde_json::to_string(&(
        &sc.inputs,
        &sc.mocks,
        &sc.setup_calls,
        &sc.post_calls,
        &sc.constructor_overrides,
        &sc.seams,
        &sc.concrete_class,
    ))
    .unwrap_or_default()
}

fn sanitize_tag(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use clinch_core::{
        ExpectedOutcome, OutcomeKind, ParameterDefinition, ScenarioMode, SeamConfig,
        SignatureDefinition, TargetKind,
    };

    fn sample_target(id: &str, params: Vec<ParameterDefinition>) -> TargetDefinition {
        TargetDefinition {
            id: id.to_string(),
            kind: TargetKind::Method,
            signature: SignatureDefinition {
                constructor_args: vec![ParameterDefinition {
                    name: "mode".to_string(),
                    param_type: "string".to_string(),
                    constraints: vec![],
                    default_value: None,
                }],
                parameters: params,
                return_type: Some("bool".to_string()),
                static_factories: vec![],
                implements: vec![],
                private_constructor: false,
                is_abstract: false,
                returned_callable_params: vec![],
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
                name: "base".to_string(),
                mode: ScenarioMode::SymbolicContract,
                locked: false,
                stale: false,
                skipped: false,
                skip_reason: None,
                tags: vec![],
                mocks: vec![],
                setup_calls: vec![],
                post_calls: vec![],
                invoke_returned_args: None,
                factory: None,
                concrete_class: None,
                concrete_source_file: None,
                constructor_overrides: BTreeMap::new(),
                metadata_seeds: vec![],
                seams: SeamConfig::default(),
                inputs: json!({ "val": 0, "code": "", "flag": true, "obj": {} }),
                expected: ExpectedOutcome {
                    outcome: OutcomeKind::Return,
                    expected_type: Some("bool".to_string()),
                    value: Some(json!(true)),
                    exception_type: None,
                    message_contains: None,
                    expected_events: vec![],
                },
            }],
        }
    }

    #[test]
    fn test_enclosing_condition_and_targeted_coverage_synthesizers() {
        let src = r#"
export const CODE_RX = /^[A-Z]{3}$/;
export const LOOKUP = { EU: 19, US: 0 };

export const processVal = (val: number, code: string, flag: boolean, obj: any): boolean => {
  if (val > 10) {
    return true;
  }
  if (!flag) {
    return false;
  }
  if (CODE_RX.test(code)) {
    return true;
  }
  return false;
}
"#;
        let lines: Vec<&str> = src.lines().collect();
        let ranges = index_method_line_ranges(&lines);
        assert!(ranges.contains_key("processVal"));
        let (m_start, _) = ranges["processVal"];
        let cond = extract_enclosing_condition(&lines, m_start, m_start + 2);
        assert!(cond.header.contains("val > 10"));

        let mut idx = ProjectIndex::new();
        idx.index_source_metadata_with_dir(None, "src/proc.ts", src, false);
        idx.classes.insert(
            "User".to_string(),
            clinch_core::ClassIndexEntry {
                name: "User".to_string(),
                short_name: "User".to_string(),
                source_file: "src/User.ts".to_string(),
                ..Default::default()
            },
        );

        let tgt = sample_target(
            "processVal",
            vec![
                ParameterDefinition { name: "val".to_string(), param_type: "number".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "code".to_string(), param_type: "string".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "flag".to_string(), param_type: "boolean".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "obj".to_string(), param_type: "any".to_string(), constraints: vec![], default_value: None },
            ],
        );
        let empty_enc = EnclosingCondition::default();

        let num_sc = synthesize_scenario_for_snippet(&tgt, "src/proc.ts", "if (val > 10) {\n  return true;", &empty_enc, src, &UncoveredTarget::line_only(7), &idx).unwrap();
        assert_eq!(num_sc.inputs["val"], 11);

        let bool_sc = synthesize_scenario_for_snippet(&tgt, "src/proc.ts", "if (!flag) {\n  return false;", &empty_enc, src, &UncoveredTarget::line_only(10), &idx).unwrap();
        assert_eq!(bool_sc.inputs["flag"], false);

        let rx_sc = synthesize_scenario_for_snippet(&tgt, "src/proc.ts", "if (CODE_RX.test(code)) {", &empty_enc, src, &UncoveredTarget::line_only(13), &idx).unwrap();
        assert_eq!(rx_sc.inputs["code"], "AAA");

        let tbl_sc = synthesize_scenario_for_snippet(&tgt, "src/proc.ts", "return LOOKUP[code];", &empty_enc, src, &UncoveredTarget::line_only(14), &idx).unwrap();
        assert_eq!(tbl_sc.inputs["code"], "EU");

        let inst_sc = synthesize_scenario_for_snippet(&tgt, "src/proc.ts", "if (obj instanceof User) {", &empty_enc, src, &UncoveredTarget::line_only(15), &idx).unwrap();
        assert_eq!(inst_sc.inputs["obj"]["$type"], "User");
        assert_eq!(inst_sc.inputs["obj"]["$source_file"], "src/User.ts");

        let ctor_sc = synthesize_scenario_for_snippet(&tgt, "src/proc.ts", "if (this.mode === 'strict') {", &empty_enc, src, &UncoveredTarget::line_only(16), &idx).unwrap();
        assert_eq!(ctor_sc.constructor_overrides.get("mode"), Some(&json!("strict")));

        // Verify duplicate structural fingerprints are rejected during coverage synthesis
        let tmp = tempfile::tempdir().unwrap();
        let sc_dir = tmp.path().join("tests/scenarios");
        fs::create_dir_all(tmp.path().join("src")).unwrap();
        fs::create_dir_all(&sc_dir).unwrap();
        fs::write(tmp.path().join("src/proc.ts"), src).unwrap();
        let mut doc = ScenarioDocument {
            schema: None,
            schema_version: "1.0".to_string(),
            source: clinch_core::SourceMetadata {
                file: "src/proc.ts".to_string(),
                content_hash: "sha256:x".to_string(),
                analyzer: "test".to_string(),
                dependencies: BTreeMap::new(),
            },
            fixtures: BTreeMap::new(),
            targets: vec![tgt],
        };
        // Pre-seed scenario with identical fingerprint to `if (val > 10)` (val=11)
        let mut pre_sc = doc.targets[0].scenarios[0].clone();
        pre_sc.name = "existing_val_11".to_string();
        pre_sc.inputs["val"] = json!(11);
        doc.targets[0].scenarios.push(pre_sc);
        fs::write(sc_dir.join("proc.clinch.json"), serde_json::to_string_pretty(&doc).unwrap()).unwrap();

        let mut uncov = BTreeMap::new();
        uncov.insert("src/proc.ts".to_string(), vec![UncoveredTarget::line_only(7)]);
        let added = synthesize_targeted_scenarios_from_coverage(tmp.path(), &sc_dir, &uncov, &idx).unwrap();
        assert_eq!(added, 0, "Duplicate structural fingerprint should be skipped");
    }

    #[test]
    fn test_class_scoped_method_line_ranges() {
        let src = r#"
export class A {
  public run(): number {
    return 1;
  }
}

export class B {
  public run(): number {
    return 2;
  }
}

export function topFn(): number {
  return 3;
}
"#;
        let lines: Vec<&str> = src.lines().collect();
        let ranges = index_method_line_ranges(&lines);
        assert_eq!(ranges.get("A.run"), Some(&(3, 5)));
        assert_eq!(ranges.get("B.run"), Some(&(9, 11)));
        assert_eq!(ranges.get("topFn"), Some(&(14, 16)));
    }

    #[test]
    fn test_branch_parsers_multiline_else_and_joint_solver() {
        let tmp = tempfile::tempdir().unwrap();
        let lcov = "SF:src/foo.js\nDA:1,1\nBRDA:4,0,0,1\nBRDA:4,0,1,0\nend_of_record\n";
        let mut out_lcov = BTreeMap::new();
        parse_lcov_uncovered(tmp.path(), lcov, &mut out_lcov);
        assert_eq!(
            out_lcov.get("src/foo.js"),
            Some(&vec![UncoveredTarget {
                line: 4,
                kind: Some(BranchKind::If),
                missed_arm: Some(1),
                is_partial: true,
            }])
        );

        let istanbul = serde_json::json!({
            "src/bar.ts": {
                "statementMap": {},
                "s": {},
                "branchMap": {
                    "0": {
                        "type": "if",
                        "locations": [
                            { "start": { "line": 10 } },
                            { "start": { "line": 12 } }
                        ]
                    }
                },
                "b": { "0": [2, 0] }
            }
        });
        let mut out_ist = BTreeMap::new();
        parse_istanbul_uncovered(tmp.path(), &istanbul.to_string(), &mut out_ist);
        assert_eq!(
            out_ist.get("src/bar.ts"),
            Some(&vec![UncoveredTarget {
                line: 12,
                kind: Some(BranchKind::If),
                missed_arm: Some(1),
                is_partial: true,
            }])
        );

        let src = r#"
export function check(a: number, b: number): number {
  if (
    a > 0
    && b < 5
  ) {
    return 1;
  } else {
    return 0;
  }
}
"#;
        let lines: Vec<&str> = src.lines().collect();
        let ranges = index_method_line_ranges(&lines);
        let (m_start, _) = ranges["check"];
        // Line 9 is `return 0;` inside the `else` branch!
        let enc_else = extract_enclosing_condition(&lines, m_start, 9);
        assert!(enc_else.in_else);
        assert!(enc_else.cond_expr.contains("a > 0"));
        assert!(enc_else.cond_expr.contains("b < 5"));

        let tgt = sample_target(
            "check",
            vec![
                ParameterDefinition { name: "a".to_string(), param_type: "number".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "b".to_string(), param_type: "number".to_string(), constraints: vec![], default_value: None },
            ],
        );
        let joint_true = extract_enclosing_condition(&lines, m_start, 7);
        let sc_true = synthesize_scenario_for_snippet(&tgt, "src/check.ts", &joint_true.header, &joint_true, src, &UncoveredTarget::line_only(7), &ProjectIndex::default()).unwrap();
        assert!(sc_true.inputs["a"].as_i64().unwrap() > 0);
        assert!(sc_true.inputs["b"].as_i64().unwrap() < 5);

        let sc_else = synthesize_scenario_for_snippet(&tgt, "src/check.ts", &enc_else.header, &enc_else, src, &UncoveredTarget::line_only(9), &ProjectIndex::default()).unwrap();
        let a_v = sc_else.inputs["a"].as_i64().unwrap_or(0);
        let b_v = sc_else.inputs["b"].as_i64().unwrap_or(0);
        assert!(!(a_v > 0 && b_v < 5), "Else scenario must falsify (a > 0 && b < 5), got a={}, b={}", a_v, b_v);
    }

    #[test]
    fn test_stage7_length_cross_param_type_guards_and_fingerprint() {
        let empty_enc = EnclosingCondition::default();
        let idx = ProjectIndex::default();

        // 1. Gap A: Collection / string length guards (`count($arr) > 2`, `items.length === 3`)
        let mut len_tgt = sample_target(
            "lenCheck",
            vec![
                ParameterDefinition { name: "arr".to_string(), param_type: "array".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "items".to_string(), param_type: "number[]".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "text".to_string(), param_type: "string".to_string(), constraints: vec![], default_value: None },
            ],
        );
        len_tgt.scenarios[0].inputs = json!({ "arr": [], "items": [], "text": "" });

        let sc_php_len = synthesize_scenario_for_snippet(
            &len_tgt,
            "src/Len.php",
            "if (count($arr) > 2) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(10),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_php_len.inputs["arr"], json!(["test", "test", "test"]));
        assert!(sc_php_len.tags.contains(&"length_branch".to_string()));
        assert!(sc_php_len.name.ends_with("_cov_len_arr_3_L10"));

        let sc_js_len = synthesize_scenario_for_snippet(
            &len_tgt,
            "src/len.ts",
            "if (items.length === 3) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(12),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_js_len.inputs["items"], json!([1, 1, 1]));
        assert!(sc_js_len.name.ends_with("_cov_len_items_3_L12"));

        let sc_str_len = synthesize_scenario_for_snippet(
            &len_tgt,
            "src/len.ts",
            "if (text.length >= 4) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(14),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_str_len.inputs["text"], json!("aaaa"));

        let sc_zero_len = synthesize_scenario_for_snippet(
            &len_tgt,
            "src/len.ts",
            "if (items.length < 1) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(16),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_zero_len.inputs["items"], json!([]));

        let sc_cap_len = synthesize_scenario_for_snippet(
            &len_tgt,
            "src/len.ts",
            "if (text.length > 20) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(18),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_cap_len.inputs["text"], json!("aaaaaaaa"));

        // 2. Gap B: Cross-parameter equality / inequality (`$a === $b`, `$a !== $b`)
        let mut peq_tgt = sample_target(
            "compareParams",
            vec![
                ParameterDefinition { name: "a".to_string(), param_type: "string".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "b".to_string(), param_type: "string".to_string(), constraints: vec![], default_value: None },
            ],
        );
        peq_tgt.scenarios[0].inputs = json!({ "a": "alpha", "b": "beta" });

        let sc_eq = synthesize_scenario_for_snippet(
            &peq_tgt,
            "src/Cmp.php",
            "if ($a === $b) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(20),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_eq.inputs["a"], json!("alpha"));
        assert_eq!(sc_eq.inputs["b"], json!("alpha"));
        assert!(sc_eq.tags.contains(&"param_eq_branch".to_string()));
        assert!(sc_eq.name.ends_with("_cov_peq_a_b_L20"));

        peq_tgt.scenarios[0].inputs = json!({ "a": "same", "b": "same" });
        let sc_neq_str = synthesize_scenario_for_snippet(
            &peq_tgt,
            "src/Cmp.php",
            "if ($a !== $b) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(22),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_neq_str.inputs["a"], json!("same"));
        assert_eq!(sc_neq_str.inputs["b"], json!("same_diff"));

        peq_tgt.scenarios[0].inputs = json!({ "a": 7, "b": 7 });
        let sc_neq_num = synthesize_scenario_for_snippet(
            &peq_tgt,
            "src/Cmp.php",
            "if ($a !== $b) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(24),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_neq_num.inputs["b"], json!(8));

        peq_tgt.scenarios[0].inputs = json!({ "a": true, "b": true });
        let sc_neq_bool = synthesize_scenario_for_snippet(
            &peq_tgt,
            "src/Cmp.php",
            "if ($a !== $b) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(26),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_neq_bool.inputs["b"], json!(false));

        peq_tgt.scenarios[0].inputs = json!({ "a": ["x"], "b": ["x"] });
        let sc_neq_arr = synthesize_scenario_for_snippet(
            &peq_tgt,
            "src/Cmp.php",
            "if ($a !== $b) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(28),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_neq_arr.inputs["b"], json!(["x", "diff"]));

        // 3. Gap C: Runtime type-guard completeness (`typeof fn === 'function'`, `is_callable($cb)`, `is_float($x)`, `is_numeric`, `is_object`)
        let mut guard_tgt = sample_target(
            "guardCheck",
            vec![
                ParameterDefinition { name: "fn".to_string(), param_type: "any".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "cb".to_string(), param_type: "mixed".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "x".to_string(), param_type: "mixed".to_string(), constraints: vec![], default_value: None },
            ],
        );
        guard_tgt.scenarios[0].inputs = json!({ "fn": null, "cb": null, "x": null });

        let sc_fn = synthesize_scenario_for_snippet(
            &guard_tgt,
            "src/guard.ts",
            "if (typeof fn === 'function') {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(30),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_fn.inputs["fn"], json!({ "$type": "Callback", "returns": null }));
        assert!(sc_fn.tags.contains(&"type_guard".to_string()));

        let sc_callable = synthesize_scenario_for_snippet(
            &guard_tgt,
            "src/Guard.php",
            "if (is_callable($cb)) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(32),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_callable.inputs["cb"], json!({ "$type": "Callback", "returns": null }));

        let sc_float = synthesize_scenario_for_snippet(
            &guard_tgt,
            "src/Guard.php",
            "if (is_float($x)) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(34),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_float.inputs["x"], json!(1.5));

        let sc_numeric = synthesize_scenario_for_snippet(
            &guard_tgt,
            "src/Guard.php",
            "if (is_numeric($x)) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(36),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_numeric.inputs["x"], json!("42"));

        let sc_object = synthesize_scenario_for_snippet(
            &guard_tgt,
            "src/Guard.php",
            "if (is_object($x)) {",
            &empty_enc,
            "",
            &UncoveredTarget::line_only(38),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_object.inputs["x"], json!({}));

        // 4. Fingerprint includes `post_calls` and `concrete_class`
        let base_sc = guard_tgt.scenarios[0].clone();
        let fp_base = coverage_scenario_fingerprint(&base_sc);

        let mut sc_with_post = base_sc.clone();
        sc_with_post.post_calls.push(SetupCall {
            method: "flush".to_string(),
            args: vec![],
        });
        assert_ne!(
            fp_base,
            coverage_scenario_fingerprint(&sc_with_post),
            "Fingerprint must include post_calls"
        );

        let mut sc_with_concrete = base_sc;
        sc_with_concrete.concrete_class = Some("ConcreteHandler".to_string());
        assert_ne!(
            fp_base,
            coverage_scenario_fingerprint(&sc_with_concrete),
            "Fingerprint must include concrete_class"
        );
    }

    #[test]
    fn test_branch_arm_polarity_ternary_nullish_nan_and_negated_guards() {
        let empty_enc = EnclosingCondition::default();
        let idx = ProjectIndex::default();

        // 1. Implicit-else on `if (x > 5)` when `missed_arm == Some(1)`
        let imp_src = "export function f(x: number): number {\n  if (x > 5) {\n    return 1;\n  }\n  return 0;\n}\n";
        let imp_tgt = sample_target(
            "f",
            vec![ParameterDefinition {
                name: "x".to_string(),
                param_type: "number".to_string(),
                constraints: vec![],
                default_value: None,
            }],
        );
        let enc_if = extract_enclosing_condition(&imp_src.lines().collect::<Vec<_>>(), 1, 2);
        let sc_imp_else = synthesize_scenario_for_snippet(
            &imp_tgt,
            "src/imp.ts",
            "if (x > 5) {",
            &enc_if,
            imp_src,
            &UncoveredTarget {
                line: 2,
                kind: Some(BranchKind::If),
                missed_arm: Some(1),
                is_partial: true,
            },
            &idx,
        )
        .unwrap();
        assert!(sc_imp_else.inputs["x"].as_i64().unwrap() <= 5);

        // 2. Inline ternary both arms
        let ter_src = "export function grade(x: number): string {\n  return x > 10 ? 'high' : 'low';\n}\n";
        let sc_ter_false = synthesize_scenario_for_snippet(
            &imp_tgt,
            "src/ter.ts",
            "return x > 10 ? 'high' : 'low';",
            &empty_enc,
            ter_src,
            &UncoveredTarget {
                line: 2,
                kind: Some(BranchKind::CondExpr),
                missed_arm: Some(1),
                is_partial: true,
            },
            &idx,
        )
        .unwrap();
        assert!(sc_ter_false.inputs["x"].as_i64().unwrap() <= 10);

        // 3. Nullish / optional-chain property both arms
        let mut opt_tgt = sample_target(
            "readOpt",
            vec![
                ParameterDefinition {
                    name: "opts".to_string(),
                    param_type: "object".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "n".to_string(),
                    param_type: "number".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
            ],
        );
        opt_tgt.scenarios[0].inputs = json!({ "opts": { "locale": "en" }, "n": 1 });
        let opt_src = "export function readOpt(opts: any, n: number): string {\n  if (isNaN(n)) return 'nan';\n  return opts?.locale ?? 'UTC';\n}\n";
        let sc_opt_empty = synthesize_scenario_for_snippet(
            &opt_tgt,
            "src/opt.ts",
            "return opts?.locale ?? 'UTC';",
            &empty_enc,
            opt_src,
            &UncoveredTarget {
                line: 3,
                kind: Some(BranchKind::BinaryExpr),
                missed_arm: Some(1),
                is_partial: true,
            },
            &idx,
        )
        .unwrap();
        assert_eq!(sc_opt_empty.inputs["opts"], json!({}));

        let sc_nan = synthesize_scenario_for_snippet(
            &opt_tgt,
            "src/opt.ts",
            "if (isNaN(n)) return 'nan';",
            &empty_enc,
            opt_src,
            &UncoveredTarget {
                line: 2,
                kind: Some(BranchKind::If),
                missed_arm: Some(0),
                is_partial: true,
            },
            &idx,
        )
        .unwrap();
        assert_eq!(sc_nan.inputs["n"], json!({ "$type": "Number", "value": "NaN" }));

        // 4. Negated type guard & constructor property truthy/falsy guard
        let guard_src = "export function g(x: any): number {\n  if (typeof x === 'string') return 1;\n  return 0;\n}\n";
        let g_tgt = sample_target(
            "g",
            vec![ParameterDefinition {
                name: "x".to_string(),
                param_type: "any".to_string(),
                constraints: vec![],
                default_value: None,
            }],
        );
        let sc_neg_tg = synthesize_scenario_for_snippet(
            &g_tgt,
            "src/g.ts",
            "if (typeof x === 'string') return 1;",
            &empty_enc,
            guard_src,
            &UncoveredTarget {
                line: 2,
                kind: Some(BranchKind::If),
                missed_arm: Some(1),
                is_partial: true,
            },
            &idx,
        )
        .unwrap();
        assert_eq!(sc_neg_tg.inputs["x"], json!(123));

        let ctor_src = "export function c(): number {\n  if (!this.mode) return 0;\n  return 1;\n}\n";
        let sc_ctor_neg = synthesize_scenario_for_snippet(
            &g_tgt,
            "src/c.ts",
            "if (!this.mode) return 0;",
            &empty_enc,
            ctor_src,
            &UncoveredTarget {
                line: 2,
                kind: Some(BranchKind::If),
                missed_arm: Some(0),
                is_partial: true,
            },
            &idx,
        )
        .unwrap();
        assert_eq!(sc_ctor_neg.constructor_overrides.get("mode"), Some(&Value::Null));

        // 5. Python indentation-based condition extraction + synthesis & Go brace-free-paren synthesis
        let py_src = "\
def evaluate(amount: int, items: list, flag: bool, tag: str | None) -> str:
    if amount > 10 and items is not None:
        return 'ok'
    elif tag is None:
        return 'no_tag'
    else:
        return 'fallback'
";
        let py_lines: Vec<&str> = py_src.lines().collect();
        let py_ranges = index_method_line_ranges(&py_lines);
        assert_eq!(py_ranges.get("evaluate"), Some(&(1, 7)));
        let py_enc_else = extract_enclosing_condition(&py_lines, 1, 7);
        assert!(py_enc_else.in_else);
        assert!(py_enc_else.cond_expr.contains("tag is None"));

        let mut py_tgt = sample_target(
            "evaluate",
            vec![
                ParameterDefinition { name: "amount".to_string(), param_type: "int".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "items".to_string(), param_type: "list".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "flag".to_string(), param_type: "bool".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "tag".to_string(), param_type: "str".to_string(), constraints: vec![], default_value: None },
            ],
        );
        py_tgt.kind = TargetKind::Function;
        py_tgt.detected_side_effects = vec![clinch_core::DetectedSideEffect {
            effect_type: "interface_call".to_string(),
            target: "repo.save".to_string(),
            mockable: true,
        }];
        let py_enc_if = extract_enclosing_condition(&py_lines, 1, 3);
        let sc_py_joint = synthesize_scenario_for_snippet(
            &py_tgt,
            "src/eval.py",
            "return 'ok'",
            &py_enc_if,
            py_src,
            &UncoveredTarget { line: 2, kind: Some(BranchKind::If), missed_arm: Some(0), is_partial: true },
            &idx,
        )
        .unwrap();
        assert_eq!(sc_py_joint.inputs["amount"], json!(11));

        let sc_py_len = synthesize_scenario_for_snippet(
            &py_tgt,
            "src/eval.py",
            "if len(items) > 2:",
            &empty_enc,
            "if len(items) > 2:\n  pass\n",
            &UncoveredTarget::line_only(1),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_py_len.inputs["items"].as_array().map(|a| a.len()), Some(3));

        let sc_py_isinstance = synthesize_scenario_for_snippet(
            &py_tgt,
            "src/eval.py",
            "if isinstance(amount, int):",
            &empty_enc,
            "if isinstance(amount, int):\n  pass\n",
            &UncoveredTarget::line_only(1),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_py_isinstance.inputs["amount"], json!(1));

        let sc_py_not_flag = synthesize_scenario_for_snippet(
            &py_tgt,
            "src/eval.py",
            "if not flag:",
            &empty_enc,
            "if not flag:\n  pass\n",
            &UncoveredTarget::line_only(1),
            &idx,
        )
        .unwrap();
        assert_eq!(sc_py_not_flag.inputs["flag"], json!(false));

        let sc_py_except = synthesize_scenario_for_snippet(
            &py_tgt,
            "src/eval.py",
            "except Exception:",
            &empty_enc,
            "except Exception:\n  pass\n",
            &UncoveredTarget::line_only(1),
            &idx,
        )
        .unwrap();
        assert!(!sc_py_except.mocks.is_empty());

        let go_lines = vec![
            "func Check(err string) bool {",
            "    if err != nil {",
            "        return false",
            "    }",
            "    return true",
            "}",
        ];
        assert_eq!(index_method_line_ranges(&go_lines).get("Check"), Some(&(1, 6)));
        let go_enc = extract_enclosing_condition(&go_lines, 1, 3);
        assert_eq!(go_enc.cond_expr, "err != nil");
        let go_tgt = sample_target(
            "Check",
            vec![ParameterDefinition { name: "err".to_string(), param_type: "string".to_string(), constraints: vec![], default_value: None }],
        );
        let sc_go_nil = synthesize_scenario_for_snippet(
            &go_tgt,
            "pkg/check.go",
            "if err != nil {",
            &go_enc,
            &go_lines.join("\n"),
            &UncoveredTarget { line: 2, kind: Some(BranchKind::If), missed_arm: Some(1), is_partial: true },
            &idx,
        )
        .unwrap();
        assert_eq!(sc_go_nil.inputs["err"], Value::Null);
    }
}
