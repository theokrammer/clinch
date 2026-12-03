use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use clinch_core::{ScenarioDocument, ScenarioMode, TargetDefinition};
use clinch_php_extractor::PhpExtractor;
use clinch_sandbox::{StagingCoverage, StagingEntry, StagingManager};
use serde_json::{json, Value};

use crate::config::ClinchConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhpCoverageDriver {
    Pcov,
    Hybrid,
    None,
}

impl PhpCoverageDriver {
    pub fn from_str_opt(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "hybrid" | "xdebug" | "branch_exact" => Self::Hybrid,
            "none" | "off" => Self::None,
            _ => Self::Pcov,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MinimizeConfig {
    pub enabled: bool,
    pub php_driver: PhpCoverageDriver,
    pub max_scenarios_per_target: Option<usize>,
    pub inline_branch_tiebreak_cap: usize,
}

impl Default for MinimizeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            php_driver: PhpCoverageDriver::Pcov,
            max_scenarios_per_target: None,
            inline_branch_tiebreak_cap: 3,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct MinimizeSummary {
    pub total_scenarios: usize,
    pub kept_scenarios: usize,
    pub pruned_scenarios: usize,
    pub pruned_duplicate_exception: usize,
    pub pruned_redundant_coverage: usize,
    pub pruned_budget_cap: usize,
    pub xdebug_rechecked_scenarios: usize,
    pub xdebug_rescued_scenarios: usize,
    pub fallback_no_coverage: bool,
}

impl MinimizeSummary {
    pub fn merge_from(&mut self, other: &Self) {
        self.total_scenarios += other.total_scenarios;
        self.kept_scenarios += other.kept_scenarios;
        self.pruned_scenarios += other.pruned_scenarios;
        self.pruned_duplicate_exception += other.pruned_duplicate_exception;
        self.pruned_redundant_coverage += other.pruned_redundant_coverage;
        self.pruned_budget_cap += other.pruned_budget_cap;
        self.xdebug_rechecked_scenarios += other.xdebug_rechecked_scenarios;
        self.xdebug_rescued_scenarios += other.xdebug_rescued_scenarios;
        self.fallback_no_coverage |= other.fallback_no_coverage;
    }
}

/// Normalizes an exception message prefix by removing numbers and quoted literals so
/// repeated hits on the same guard with varying inputs collapse cleanly when `throw_site` is missing.
fn normalize_msg_prefix(msg: &str) -> String {
    let mut out = String::new();
    let mut in_single = false;
    let mut in_double = false;
    for ch in msg.chars() {
        if ch == '\'' && !in_double {
            in_single = !in_single;
            if in_single {
                out.push_str("'_'");
            }
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            if in_double {
                out.push_str("\"_\"");
            }
            continue;
        }
        if in_single || in_double {
            continue;
        }
        if ch.is_ascii_digit() {
            if !out.ends_with('#') {
                out.push('#');
            }
        } else {
            out.push(ch);
        }
        if out.len() >= 48 {
            break;
        }
    }
    out
}

fn exception_collapse_key(expected: &Value, throw_site: Option<&str>) -> Option<String> {
    let outcome = expected.get("outcome").and_then(|v| v.as_str());
    let has_exc_type = expected.get("exception_type").and_then(|v| v.as_str());
    if outcome != Some("exception") && has_exc_type.is_none() {
        return None;
    }
    let exc_type = has_exc_type.unwrap_or("Exception");
    if let Some(site) = throw_site {
        if !site.trim().is_empty() {
            return Some(format!("{}:site:{}", exc_type, site.trim()));
        }
    }
    let msg = expected
        .get("message_contains")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    Some(format!("{}:msg:{}", exc_type, normalize_msg_prefix(msg)))
}

/// Fine-grained outcome equivalence bucket so single-line logic (`return $a > 0 ? 1 : -1;`,
/// `return $x ?? false;`) keeps distinct behavioral outcomes even when line hits overlap.
pub fn outcome_equivalence_bucket(expected: &Value, throw_site: Option<&str>) -> String {
    if let Some(exc_key) = exception_collapse_key(expected, throw_site) {
        return format!("exc:{}", exc_key);
    }

    let events_suffix = expected
        .get("expected_events")
        .and_then(|v| v.as_array())
        .map(|arr| {
            let names: Vec<&str> = arr
                .iter()
                .filter_map(|e| e.get("name").and_then(|n| n.as_str()))
                .collect();
            if names.is_empty() {
                String::new()
            } else {
                format!("|ev:{}", names.join(","))
            }
        })
        .unwrap_or_default();

    let Some(val) = expected.get("value") else {
        let ty = expected
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("opaque");
        return format!("type:{}{}", ty, events_suffix);
    };

    let val_bucket = match val {
        Value::Null => "null".to_string(),
        Value::Bool(b) => format!("bool:{}", b),
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if f == 0.0 {
                    "num:0".to_string()
                } else if f < 0.0 {
                    "num:neg".to_string()
                } else {
                    "num:pos".to_string()
                }
            } else {
                "num:other".to_string()
            }
        }
        Value::String(s) => {
            if s.is_empty() {
                "str:empty".to_string()
            } else if s.len() <= 24 {
                format!("str:lit:{}", s)
            } else {
                "str:long".to_string()
            }
        }
        Value::Array(arr) => match arr.len() {
            0 => "arr:0".to_string(),
            1 => "arr:1".to_string(),
            _ => "arr:many".to_string(),
        },
        Value::Object(obj) => {
            if let Some(ty) = obj.get("$type").and_then(|v| v.as_str()) {
                if let Some(props) = obj.get("$props").and_then(|v| v.as_object()) {
                    let keys: Vec<&str> = props.keys().map(|k| k.as_str()).take(8).collect();
                    format!("obj:{}:{}", ty, keys.join(","))
                } else {
                    format!("obj:{}", ty)
                }
            } else {
                let keys: Vec<&str> = obj.keys().map(|k| k.as_str()).take(8).collect();
                format!("map:{}", keys.join(","))
            }
        }
    };

    format!("ret:{}{}", val_bucket, events_suffix)
}

fn is_anchor_scenario(entry: &StagingEntry, target: Option<&TargetDefinition>) -> bool {
    if entry.scenario.ends_with("_boundary_nominal") {
        return true;
    }
    let Some(t) = target else {
        return false;
    };
    if let Some(sc) = t.scenarios.iter().find(|s| s.name == entry.scenario) {
        return sc.locked || sc.mode == ScenarioMode::Manual || sc.concrete_class.is_some();
    }
    false
}

fn scenario_contrast_signature(entry: &StagingEntry, target: Option<&TargetDefinition>) -> Option<String> {
    let sc = target.and_then(|t| t.scenarios.iter().find(|s| s.name == entry.scenario))?;
    let mut parts: Vec<String> = sc.tags.clone();
    for tag in [
        "mock_branch_flip",
        "mock_nullable",
        "mock_sequential",
        "guard_clause",
        "relational",
        "mcdc",
        "null_",
        "boundary",
    ] {
        if entry.scenario.contains(tag) && !parts.iter().any(|p| p == tag) {
            parts.push(tag.to_string());
        }
    }
    parts.sort();
    parts.dedup();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(","))
    }
}

fn target_has_inline_branches(
    target: Option<&TargetDefinition>,
    inline_branch_lines: Option<&HashSet<usize>>,
) -> bool {
    let Some(lines) = inline_branch_lines else {
        return false;
    };
    if lines.is_empty() {
        return false;
    }
    match target.and_then(|t| t.line_range) {
        Some([start, end]) => (start..=end).any(|ln| lines.contains(&ln)),
        None => true,
    }
}

fn parse_v8_interval_token(tok: &str) -> Option<(&str, &str, usize, usize)> {
    let mut parts = tok.split(':');
    let kind = parts.next()?;
    if kind != "hit" && kind != "skip" {
        return None;
    }
    let second = parts.next()?;
    let third = parts.next()?;
    if let Some(fourth) = parts.next() {
        if parts.next().is_some() {
            return None;
        }
        let start = third.parse::<usize>().ok()?;
        let end = fourth.parse::<usize>().ok()?;
        Some((kind, second, start, end))
    } else {
        let start = second.parse::<usize>().ok()?;
        let end = third.parse::<usize>().ok()?;
        Some((kind, "", start, end))
    }
}

/// Refines coarse V8 `"hit:<fnKey>:s:e"` interval tokens across scenarios within each function
/// using that function's observed `"hit:"` and `"skip:"` cutpoints so an executed branch splits
/// against sibling `skip:` holes without letting nested closure cutpoints leak into outer functions.
fn refine_v8_interval_branches(branch_sets: &mut [HashSet<String>]) {
    let has_hit = branch_sets
        .iter()
        .any(|s| s.iter().any(|t| t.starts_with("hit:")));
    if !has_hit {
        return;
    }

    let mut cuts_by_fn: HashMap<String, Vec<usize>> = HashMap::new();
    for bset in branch_sets.iter() {
        for tok in bset {
            if let Some((_, fn_key, start, end)) = parse_v8_interval_token(tok) {
                let entry = cuts_by_fn.entry(fn_key.to_string()).or_default();
                entry.push(start);
                entry.push(end);
            }
        }
    }
    for cuts in cuts_by_fn.values_mut() {
        cuts.sort_unstable();
        cuts.dedup();
    }

    for bset in branch_sets.iter_mut() {
        let mut refined = HashSet::with_capacity(bset.len() * 2);
        for tok in bset.iter() {
            if let Some(("hit", fn_key, start, end)) = parse_v8_interval_token(tok) {
                if start < end {
                    if let Some(cuts) = cuts_by_fn.get(fn_key) {
                        if cuts.len() >= 2 {
                            let mut idx = cuts.partition_point(|&c| c < start);
                            while idx + 1 < cuts.len() && cuts[idx + 1] <= end {
                                if fn_key.is_empty() {
                                    refined.insert(format!("hit:{}:{}", cuts[idx], cuts[idx + 1]));
                                } else {
                                    refined.insert(format!(
                                        "hit:{}:{}:{}",
                                        fn_key,
                                        cuts[idx],
                                        cuts[idx + 1]
                                    ));
                                }
                                idx += 1;
                            }
                            continue;
                        }
                    }
                }
            }
            refined.insert(tok.clone());
        }
        *bset = refined;
    }
}

#[derive(Debug, Clone)]
pub struct PendingXdebugTarget {
    pub target_id: String,
    pub kept_scenarios: Vec<String>,
    pub ambiguous_scenarios: Vec<String>,
}

/// Minimizes staged entries for a single target deterministically.
/// Returns `Some(PendingXdebugTarget)` if `cfg.php_driver == PhpCoverageDriver::Hybrid`
/// and the target has PCOV-ambiguous scenarios overlapping PHP intra-line branches.
pub fn minimize_target_entries(
    entries: &mut [StagingEntry],
    target: Option<&TargetDefinition>,
    inline_branch_lines: Option<&HashSet<usize>>,
    cfg: &MinimizeConfig,
) -> (MinimizeSummary, Option<PendingXdebugTarget>) {
    let is_untouched_status = |st: Option<&str>| matches!(st, Some("unrecordable") | Some("skip"));
    let active_indices: Vec<usize> = (0..entries.len())
        .filter(|&i| !is_untouched_status(entries[i].status.as_deref()))
        .collect();
    let mut summary = MinimizeSummary {
        total_scenarios: active_indices.len(),
        ..Default::default()
    };
    if !cfg.enabled || active_indices.is_empty() {
        for &i in &active_indices {
            entries[i].status = Some("kept".to_string());
            entries[i].prune_reason = None;
        }
        summary.kept_scenarios = active_indices.len();
        return (summary, None);
    }

    let n = entries.len();
    let mut is_anchor = vec![false; n];
    let mut exc_keys: Vec<Option<String>> = Vec::with_capacity(n);
    let mut outcomes: Vec<String> = Vec::with_capacity(n);
    let mut line_sets: Vec<HashSet<usize>> = Vec::with_capacity(n);
    let mut branch_sets: Vec<HashSet<String>> = Vec::with_capacity(n);

    let mut any_has_coverage = false;
    let mut is_pcov_driver = false;
    let mut decided = vec![false; n];

    for (i, e) in entries.iter().enumerate() {
        if is_untouched_status(e.status.as_deref()) {
            decided[i] = true;
            exc_keys.push(None);
            outcomes.push(String::new());
            line_sets.push(HashSet::new());
            branch_sets.push(HashSet::new());
            continue;
        }
        is_anchor[i] = is_anchor_scenario(e, target);
        exc_keys.push(exception_collapse_key(&e.expected, e.throw_site.as_deref()));
        outcomes.push(outcome_equivalence_bucket(&e.expected, e.throw_site.as_deref()));
        if let Some(ref cov) = e.coverage {
            if cov.driver == "pcov" {
                is_pcov_driver = true;
            }
            if !cov.lines.is_empty() || !cov.branches.is_empty() {
                any_has_coverage = true;
            }
            line_sets.push(cov.lines.iter().copied().collect());
            branch_sets.push(cov.branches.iter().cloned().collect());
        } else {
            line_sets.push(HashSet::new());
            branch_sets.push(HashSet::new());
        }
    }
    refine_v8_interval_branches(&mut branch_sets);

    let mut covered_lines: HashSet<usize> = HashSet::new();
    let mut covered_branches: HashSet<String> = HashSet::new();
    let mut seen_exc_keys: HashSet<String> = HashSet::new();
    let mut seen_outcomes: HashSet<String> = HashSet::new();
    let mut seen_mocks: HashSet<BTreeMap<String, usize>> = HashSet::new();
    let mut kept_count = 0usize;
    let mut anchor_count = 0usize;

    // 1. Anchor locked, Manual, boundary_nominal, and concrete_class scenarios first
    for i in 0..n {
        if !is_anchor[i] {
            continue;
        }
        anchor_count += 1;
        kept_count += 1;
        decided[i] = true;
        let new_l = line_sets[i].difference(&covered_lines).count();
        let new_b = branch_sets[i].difference(&covered_branches).count();
        entries[i].status = Some("kept".to_string());
        entries[i].prune_reason = None;
        entries[i].new_lines = any_has_coverage.then_some(new_l);
        entries[i].new_branches = (!branch_sets[i].is_empty()).then_some(new_b);
        covered_lines.extend(line_sets[i].iter().copied());
        covered_branches.extend(branch_sets[i].iter().cloned());
        if let Some(ref ek) = exc_keys[i] {
            seen_exc_keys.insert(ek.clone());
        }
        seen_outcomes.insert(outcomes[i].clone());
        if !entries[i].mock_trace.is_empty() {
            seen_mocks.insert(entries[i].mock_trace.clone());
        }
    }

    let mark_pruned = |entry: &mut StagingEntry, reason: &str, summary: &mut MinimizeSummary| {
        entry.status = Some("pruned".to_string());
        entry.prune_reason = Some(reason.to_string());
        entry.new_lines = Some(0);
        entry.new_branches = Some(0);
        summary.pruned_scenarios += 1;
        match reason {
            "duplicate_exception" => summary.pruned_duplicate_exception += 1,
            "budget_cap" => summary.pruned_budget_cap += 1,
            _ => summary.pruned_redundant_coverage += 1,
        }
    };

    // 2. Fallback when no coverage driver produced data for this target
    if !any_has_coverage {
        summary.fallback_no_coverage = true;
        let mut remaining_indices: Vec<usize> = Vec::new();
        for i in 0..n {
            if decided[i] {
                continue;
            }
            if let Some(ref ek) = exc_keys[i] {
                if seen_exc_keys.contains(ek) {
                    decided[i] = true;
                    mark_pruned(&mut entries[i], "duplicate_exception", &mut summary);
                    continue;
                }
                seen_exc_keys.insert(ek.clone());
            }
            remaining_indices.push(i);
        }

        if let Some(cap) = cfg.max_scenarios_per_target {
            let effective_cap = cap.max(anchor_count);
            // Prioritize distinct (outcome, mock_trace) first, then preserve order up to effective_cap
            let mut priority: Vec<usize> = Vec::new();
            let mut rest: Vec<usize> = Vec::new();
            for &i in &remaining_indices {
                let novel_out = !seen_outcomes.contains(&outcomes[i]);
                let novel_mock =
                    !entries[i].mock_trace.is_empty() && !seen_mocks.contains(&entries[i].mock_trace);
                if novel_out || novel_mock {
                    seen_outcomes.insert(outcomes[i].clone());
                    if !entries[i].mock_trace.is_empty() {
                        seen_mocks.insert(entries[i].mock_trace.clone());
                    }
                    priority.push(i);
                } else {
                    rest.push(i);
                }
            }
            for i in priority.into_iter().chain(rest.into_iter()) {
                if kept_count < effective_cap {
                    kept_count += 1;
                    entries[i].status = Some("kept".to_string());
                    entries[i].prune_reason = None;
                } else {
                    mark_pruned(&mut entries[i], "budget_cap", &mut summary);
                }
            }
        } else {
            for i in remaining_indices {
                kept_count += 1;
                entries[i].status = Some("kept".to_string());
                entries[i].prune_reason = None;
            }
        }
        summary.kept_scenarios = kept_count;
        return (summary, None);
    }

    // 3. Collapse duplicate exceptions that provide 0 new coverage against anchors
    for i in 0..n {
        if decided[i] {
            continue;
        }
        if let Some(ref ek) = exc_keys[i] {
            if seen_exc_keys.contains(ek)
                && line_sets[i].difference(&covered_lines).count() == 0
                && branch_sets[i].difference(&covered_branches).count() == 0
            {
                decided[i] = true;
                mark_pruned(&mut entries[i], "duplicate_exception", &mut summary);
            }
        }
    }

    // 4. Greedy set-cover maximizing (new_branches, new_lines, outcome_novelty, mock_novelty)
    let effective_cap = cfg.max_scenarios_per_target.map(|c| c.max(anchor_count));
    loop {
        if let Some(cap) = effective_cap {
            if kept_count >= cap {
                for i in 0..n {
                    if !decided[i] {
                        decided[i] = true;
                        mark_pruned(&mut entries[i], "budget_cap", &mut summary);
                    }
                }
                break;
            }
        }

        let mut best_idx: Option<usize> = None;
        let mut best_score = (0usize, 0usize, 0usize, 0usize);

        for i in 0..n {
            if decided[i] {
                continue;
            }
            let gain_b = branch_sets[i].difference(&covered_branches).count();
            let gain_l = line_sets[i].difference(&covered_lines).count();
            let novel_out = usize::from(!seen_outcomes.contains(&outcomes[i]));
            let novel_mock = usize::from(
                !entries[i].mock_trace.is_empty() && !seen_mocks.contains(&entries[i].mock_trace),
            );
            let score = (gain_b, gain_l, novel_out, novel_mock);
            if score > best_score {
                best_score = score;
                best_idx = Some(i);
            }
        }

        let Some(chosen) = best_idx else {
            break;
        };
        if best_score == (0, 0, 0, 0) {
            break;
        }

        decided[chosen] = true;
        kept_count += 1;
        entries[chosen].status = Some("kept".to_string());
        entries[chosen].prune_reason = None;
        entries[chosen].new_lines = Some(best_score.1);
        entries[chosen].new_branches = (!branch_sets[chosen].is_empty()).then_some(best_score.0);

        covered_lines.extend(line_sets[chosen].iter().copied());
        covered_branches.extend(branch_sets[chosen].iter().cloned());
        if let Some(ref ek) = exc_keys[chosen] {
            seen_exc_keys.insert(ek.clone());
        }
        seen_outcomes.insert(outcomes[chosen].clone());
        if !entries[chosen].mock_trace.is_empty() {
            seen_mocks.insert(entries[chosen].mock_trace.clone());
        }

        // Collapse any remaining candidates throwing the exact same exception with 0 new coverage
        for i in 0..n {
            if decided[i] {
                continue;
            }
            if let Some(ref ek) = exc_keys[i] {
                if seen_exc_keys.contains(ek)
                    && line_sets[i].difference(&covered_lines).count() == 0
                    && branch_sets[i].difference(&covered_branches).count() == 0
                {
                    decided[i] = true;
                    mark_pruned(&mut entries[i], "duplicate_exception", &mut summary);
                }
            }
        }
    }

    // 5. Handle remaining (0, 0, 0, 0) candidates
    let remaining: Vec<usize> = (0..n).filter(|&i| !decided[i]).collect();
    if !remaining.is_empty() && is_pcov_driver && target_has_inline_branches(target, inline_branch_lines) {
        if cfg.php_driver == PhpCoverageDriver::Hybrid {
            let kept_names: Vec<String> = (0..n)
                .filter(|&i| decided[i] && entries[i].status.as_deref() == Some("kept"))
                .map(|i| entries[i].scenario.clone())
                .collect();
            let ambiguous_names: Vec<String> =
                remaining.iter().map(|&i| entries[i].scenario.clone()).collect();
            let target_id = target
                .map(|t| t.id.clone())
                .unwrap_or_else(|| entries[0].target.clone());
            summary.kept_scenarios = kept_count;
            return (
                summary,
                Some(PendingXdebugTarget {
                    target_id,
                    kept_scenarios: kept_names,
                    ambiguous_scenarios: ambiguous_names,
                }),
            );
        } else if cfg.php_driver == PhpCoverageDriver::Pcov {
            let rescued = apply_tier1_inline_tiebreak(
                entries,
                &remaining,
                target,
                effective_cap,
                &mut kept_count,
                cfg.inline_branch_tiebreak_cap,
                &mut summary,
            );
            let _ = rescued;
            summary.kept_scenarios = kept_count;
            return (summary, None);
        }
    }

    for i in remaining {
        mark_pruned(&mut entries[i], "redundant_coverage", &mut summary);
    }
    summary.kept_scenarios = kept_count;
    (summary, None)
}

fn apply_tier1_inline_tiebreak(
    entries: &mut [StagingEntry],
    remaining: &[usize],
    target: Option<&TargetDefinition>,
    effective_cap: Option<usize>,
    kept_count: &mut usize,
    tiebreak_cap: usize,
    summary: &mut MinimizeSummary,
) -> usize {
    let mut kept_tiebreak = 0usize;
    let mut seen_contrast_sigs: HashSet<String> = HashSet::new();
    for &i in remaining {
        let can_keep = kept_tiebreak < tiebreak_cap
            && effective_cap.map_or(true, |cap| *kept_count < cap);
        if can_keep {
            if let Some(sig) = scenario_contrast_signature(&entries[i], target) {
                if seen_contrast_sigs.insert(sig) {
                    entries[i].status = Some("kept".to_string());
                    entries[i].prune_reason = None;
                    entries[i].new_lines = Some(0);
                    *kept_count += 1;
                    kept_tiebreak += 1;
                    continue;
                }
            }
        }
        entries[i].status = Some("pruned".to_string());
        entries[i].prune_reason = Some("redundant_coverage".to_string());
        entries[i].new_lines = Some(0);
        entries[i].new_branches = Some(0);
        summary.pruned_scenarios += 1;
        summary.pruned_redundant_coverage += 1;
    }
    kept_tiebreak
}

pub fn minimize_staging_files(
    dir: &Path,
    config: &ClinchConfig,
    staging_files: &[PathBuf],
    min_cfg: &MinimizeConfig,
) -> anyhow::Result<MinimizeSummary> {
    let mut total_summary = MinimizeSummary::default();
    if staging_files.is_empty() {
        return Ok(total_summary);
    }

    struct FileState {
        staging_path: PathBuf,
        doc: Option<ScenarioDocument>,
        entries: Vec<StagingEntry>,
        target_order: Vec<String>,
        by_target: BTreeMap<String, Vec<StagingEntry>>,
        pending_xdebug: Vec<PendingXdebugTarget>,
    }

    let mut files: Vec<FileState> = Vec::new();
    let mut xdebug_manifest: Vec<Value> = Vec::new();

    for sf in staging_files {
        let entries = match StagingManager::read_staging(sf) {
            Ok(e) => e,
            Err(_) => continue,
        };
        if entries.is_empty() {
            continue;
        }
        let main_path = main_path_for_staging(sf);
        let doc: Option<ScenarioDocument> = fs::read_to_string(&main_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());

        let inline_lines: Option<HashSet<usize>> = doc.as_ref().and_then(|d| {
            if d.source.file.to_ascii_lowercase().ends_with(".php") {
                let src_path = dir.join(&d.source.file);
                fs::read_to_string(&src_path)
                    .ok()
                    .map(|src| PhpExtractor::find_inline_branch_lines(&src))
            } else {
                None
            }
        });

        let mut target_order: Vec<String> = Vec::new();
        let mut by_target: BTreeMap<String, Vec<StagingEntry>> = BTreeMap::new();
        for e in entries {
            if !by_target.contains_key(&e.target) {
                target_order.push(e.target.clone());
            }
            by_target.entry(e.target.clone()).or_default().push(e);
        }

        let mut pending_xdebug_for_file: Vec<PendingXdebugTarget> = Vec::new();
        let mut xdebug_targets_json: serde_json::Map<String, Value> = serde_json::Map::new();

        for tid in &target_order {
            let target_def = doc
                .as_ref()
                .and_then(|d| d.targets.iter().find(|t| t.id == *tid));
            if let Some(t_entries) = by_target.get_mut(tid) {
                let (sum, pending_opt) =
                    minimize_target_entries(t_entries, target_def, inline_lines.as_ref(), min_cfg);
                total_summary.merge_from(&sum);
                if let Some(pending) = pending_opt {
                    let mut all_names: Vec<String> = pending.kept_scenarios.clone();
                    all_names.extend(pending.ambiguous_scenarios.iter().cloned());
                    xdebug_targets_json.insert(
                        pending.target_id.clone(),
                        Value::Array(all_names.into_iter().map(Value::String).collect()),
                    );
                    pending_xdebug_for_file.push(pending);
                }
            }
        }

        if !pending_xdebug_for_file.is_empty() {
            if let Some(ref d) = doc {
                let abs_sc = main_path.canonicalize().unwrap_or_else(|_| main_path.clone());
                xdebug_manifest.push(json!({
                    "scenario_file": abs_sc.to_string_lossy(),
                    "source_file": d.source.file,
                    "targets": xdebug_targets_json,
                }));
            }
        }

        files.push(FileState {
            staging_path: sf.clone(),
            doc,
            entries: Vec::new(),
            target_order,
            by_target,
            pending_xdebug: pending_xdebug_for_file,
        });
    }

    // Tier 2 Hybrid: single batched Xdebug pass over only ambiguous inline-branch PHP targets
    let xdebug_results = if !xdebug_manifest.is_empty() && min_cfg.php_driver == PhpCoverageDriver::Hybrid {
        run_targeted_xdebug_branches(dir, config, &xdebug_manifest)
    } else {
        HashMap::new()
    };

    for fs_state in &mut files {
        if !fs_state.pending_xdebug.is_empty() {
            let main_path = main_path_for_staging(&fs_state.staging_path);
            let abs_sc = main_path
                .canonicalize()
                .unwrap_or_else(|_| main_path.clone())
                .to_string_lossy()
                .to_string();

            for pending in &fs_state.pending_xdebug {
                let target_def = fs_state
                    .doc
                    .as_ref()
                    .and_then(|d| d.targets.iter().find(|t| t.id == pending.target_id));
                let Some(t_entries) = fs_state.by_target.get_mut(&pending.target_id) else {
                    continue;
                };

                let mut covered_branches: HashSet<String> = HashSet::new();
                let mut any_xdebug_data = false;
                for kname in &pending.kept_scenarios {
                    let key = format!("{}::{}::{}", abs_sc, pending.target_id, kname);
                    if let Some(cov) = xdebug_results.get(&key) {
                        if !cov.branches.is_empty() {
                            any_xdebug_data = true;
                            covered_branches.extend(cov.branches.iter().cloned());
                        }
                    }
                }

                let amb_indices: Vec<usize> = t_entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| {
                        e.status.is_none() && pending.ambiguous_scenarios.contains(&e.scenario)
                    })
                    .map(|(i, _)| i)
                    .collect();

                if !any_xdebug_data && amb_indices.iter().all(|&i| {
                    let key = format!("{}::{}::{}", abs_sc, pending.target_id, t_entries[i].scenario);
                    xdebug_results.get(&key).map_or(true, |c| c.branches.is_empty())
                }) {
                    // Graceful fallback to Tier 1 inline tie-break if Xdebug was unavailable
                    let mut kept_cnt = t_entries
                        .iter()
                        .filter(|e| e.status.as_deref() == Some("kept"))
                        .count();
                    let anchor_cnt = t_entries
                        .iter()
                        .filter(|e| is_anchor_scenario(e, target_def))
                        .count();
                    let eff_cap = min_cfg.max_scenarios_per_target.map(|c| c.max(anchor_cnt));
                    apply_tier1_inline_tiebreak(
                        t_entries,
                        &amb_indices,
                        target_def,
                        eff_cap,
                        &mut kept_cnt,
                        min_cfg.inline_branch_tiebreak_cap,
                        &mut total_summary,
                    );
                    total_summary.kept_scenarios += kept_cnt.saturating_sub(pending.kept_scenarios.len());
                    continue;
                }

                total_summary.xdebug_rechecked_scenarios += amb_indices.len();
                let mut kept_cnt = t_entries
                    .iter()
                    .filter(|e| e.status.as_deref() == Some("kept"))
                    .count();
                let anchor_cnt = t_entries
                    .iter()
                    .filter(|e| is_anchor_scenario(e, target_def))
                    .count();
                let eff_cap = min_cfg.max_scenarios_per_target.map(|c| c.max(anchor_cnt));

                let mut remaining_amb = amb_indices;
                loop {
                    if eff_cap.map_or(false, |cap| kept_cnt >= cap) {
                        for &i in &remaining_amb {
                            t_entries[i].status = Some("pruned".to_string());
                            t_entries[i].prune_reason = Some("budget_cap".to_string());
                            t_entries[i].new_lines = Some(0);
                            t_entries[i].new_branches = Some(0);
                            total_summary.pruned_scenarios += 1;
                            total_summary.pruned_budget_cap += 1;
                        }
                        break;
                    }
                    let mut best_pos: Option<usize> = None;
                    let mut best_gain = 0usize;
                    for (pos, &i) in remaining_amb.iter().enumerate() {
                        let key = format!("{}::{}::{}", abs_sc, pending.target_id, t_entries[i].scenario);
                        let gain = xdebug_results
                            .get(&key)
                            .map(|cov| {
                                cov.branches
                                    .iter()
                                    .filter(|b| !covered_branches.contains(*b))
                                    .count()
                            })
                            .unwrap_or(0);
                        if gain > best_gain {
                            best_gain = gain;
                            best_pos = Some(pos);
                        }
                    }
                    let Some(pos) = best_pos else {
                        for &i in &remaining_amb {
                            t_entries[i].status = Some("pruned".to_string());
                            t_entries[i].prune_reason = Some("redundant_coverage".to_string());
                            t_entries[i].new_lines = Some(0);
                            t_entries[i].new_branches = Some(0);
                            total_summary.pruned_scenarios += 1;
                            total_summary.pruned_redundant_coverage += 1;
                        }
                        break;
                    };
                    let idx = remaining_amb.remove(pos);
                    let key = format!("{}::{}::{}", abs_sc, pending.target_id, t_entries[idx].scenario);
                    if let Some(cov) = xdebug_results.get(&key) {
                        covered_branches.extend(cov.branches.iter().cloned());
                        t_entries[idx].coverage = Some(cov.clone());
                    }
                    t_entries[idx].status = Some("kept".to_string());
                    t_entries[idx].prune_reason = None;
                    t_entries[idx].new_branches = Some(best_gain);
                    kept_cnt += 1;
                    total_summary.kept_scenarios += 1;
                    total_summary.xdebug_rescued_scenarios += 1;
                }
            }
        }

        // Flatten back preserving target_order and write staging JSON
        for tid in &fs_state.target_order {
            if let Some(mut list) = fs_state.by_target.remove(tid) {
                fs_state.entries.append(&mut list);
            }
        }
        StagingManager::write_staging(&fs_state.staging_path, &fs_state.entries)?;
    }

    Ok(total_summary)
}

fn main_path_for_staging(staging_path: &Path) -> PathBuf {
    let parent = staging_path.parent().unwrap_or(Path::new("."));
    let fname = staging_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let main_name = if let Some(stem) = fname.strip_suffix(".staging.json") {
        format!("{}.json", stem)
    } else {
        fname.replace(".staging.json", ".json")
    };
    parent.join(main_name)
}

fn run_targeted_xdebug_branches(
    dir: &Path,
    config: &ClinchConfig,
    manifest: &[Value],
) -> HashMap<String, StagingCoverage> {
    let mut out = HashMap::new();
    let Ok(runner_path) = crate::prepare_standalone_php_runner() else {
        return out;
    };
    let pid = std::process::id();
    let manifest_path = std::env::temp_dir().join(format!("clinch-xdebug-manifest-{}.json", pid));
    let output_path = std::env::temp_dir().join(format!("clinch-xdebug-out-{}.json", pid));
    let Ok(manifest_str) = serde_json::to_string(manifest) else {
        return out;
    };
    if fs::write(&manifest_path, manifest_str).is_err() {
        return out;
    }
    let _ = fs::remove_file(&output_path);

    let sandbox_runner = clinch_sandbox::SandboxRunner::new(clinch_sandbox::SandboxConfig {
        mode: config.sandbox.mode.clone(),
        timeout_ms: config.sandbox.timeout_ms.max(180_000),
        block_network: config.sandbox.block_network,
        allow_temp_fs_only: config.sandbox.allow_temp_fs_only,
    });

    let runner_str = runner_path.to_string_lossy().to_string();
    let man_str = manifest_path.to_string_lossy().to_string();
    let out_str = output_path.to_string_lossy().to_string();
    let _ = sandbox_runner.run_command_with_env(
        "php",
        &[
            "-d",
            "pcov.enabled=0",
            &runner_str,
            "--xdebug-branches",
            &man_str,
            &out_str,
        ],
        dir,
        &[("XDEBUG_MODE", "coverage")],
    );

    if let Ok(raw) = fs::read_to_string(&output_path) {
        if let Ok(map) = serde_json::from_str::<HashMap<String, StagingCoverage>>(&raw) {
            out = map;
        }
    }
    let _ = fs::remove_file(&manifest_path);
    let _ = fs::remove_file(&output_path);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clinch_core::{
        ExpectedOutcome, OutcomeKind, ScenarioDefinition, SignatureDefinition, TargetKind,
    };

    fn make_entry(
        name: &str,
        lines: Vec<usize>,
        branches: Vec<&str>,
        expected: Value,
        throw_site: Option<&str>,
        mock_trace: BTreeMap<String, usize>,
    ) -> StagingEntry {
        let has_cov = !lines.is_empty() || !branches.is_empty();
        StagingEntry {
            target: "Svc.run".to_string(),
            scenario: name.to_string(),
            recorded_at: "2026-11-28T00:00:00Z".to_string(),
            mode: "recorded".to_string(),
            expected,
            coverage: has_cov.then(|| StagingCoverage {
                driver: if branches.is_empty() {
                    "pcov".to_string()
                } else {
                    "v8".to_string()
                },
                lines,
                branches: branches.into_iter().map(String::from).collect(),
            }),
            throw_site: throw_site.map(String::from),
            mock_trace,
            ..Default::default()
        }
    }

    fn make_target(scenarios: Vec<(&str, bool, ScenarioMode, Option<&str>, Vec<&str>)>) -> TargetDefinition {
        TargetDefinition {
            id: "Svc.run".to_string(),
            kind: TargetKind::Method,
            signature: SignatureDefinition::default(),
            detected_side_effects: vec![],
            metadata_keys: vec![],
            relational_constraints: vec![],
            sequential_mock_targets: vec![],
            has_catch_block: false,
            emitted_events: vec![],
            reads_props: vec![],
            writes_props: vec![],
            mock_call_hints: vec![],
            line_range: Some([1, 30]),
            required_env_vars: vec![],
            required_constants: vec![],
            process_isolation: false,
            scenarios: scenarios
                .into_iter()
                .map(|(name, locked, mode, concrete, tags)| ScenarioDefinition {
                    name: name.to_string(),
                    mode,
                    locked,
                    stale: false,
                    skipped: false,
                    skip_reason: None,
                    tags: tags.into_iter().map(String::from).collect(),
                    mocks: vec![],
                    setup_calls: vec![],
                    post_calls: vec![],
                    invoke_returned_args: None,
                    factory: None,
                    concrete_class: concrete.map(String::from),
                    concrete_source_file: None,
                    constructor_overrides: BTreeMap::new(),
                    metadata_seeds: vec![],
                    seams: Default::default(),
                    inputs: json!({}),
                    expected: ExpectedOutcome {
                        outcome: OutcomeKind::Return,
                        expected_type: None,
                        value: None,
                        exception_type: None,
                        message_contains: None,
                        expected_events: vec![],
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn test_greedy_set_cover_anchors_and_duplicate_exceptions() {
        let target = make_target(vec![
            ("Svc_run_boundary_nominal", false, ScenarioMode::SymbolicContract, None, vec!["happy_path"]),
            ("locked_custom", true, ScenarioMode::SymbolicContract, None, vec![]),
            ("concrete_impl", false, ScenarioMode::SymbolicContract, Some("Impl"), vec![]),
            ("dup_nominal_same_cov", false, ScenarioMode::SymbolicContract, None, vec![]),
            ("guard_neg_1", false, ScenarioMode::SymbolicContract, None, vec!["guard_clause"]),
            ("guard_neg_2_dup_site", false, ScenarioMode::SymbolicContract, None, vec!["guard_clause"]),
            ("extra_branch", false, ScenarioMode::SymbolicContract, None, vec!["branch_coverage"]),
        ]);

        let mut entries = vec![
            make_entry("Svc_run_boundary_nominal", vec![1, 2, 3], vec![], json!({"outcome": "return", "value": 1}), None, BTreeMap::new()),
            make_entry("locked_custom", vec![1, 2], vec![], json!({"outcome": "return", "value": 1}), None, BTreeMap::new()),
            make_entry("concrete_impl", vec![1, 2], vec![], json!({"outcome": "return", "value": 1}), None, BTreeMap::new()),
            make_entry("dup_nominal_same_cov", vec![1, 2, 3], vec![], json!({"outcome": "return", "value": 2}), None, BTreeMap::new()),
            make_entry("guard_neg_1", vec![1, 5], vec![], json!({"outcome": "exception", "exception_type": "InvalidArgumentException", "message_contains": "bad"}), Some("Svc.php:5"), BTreeMap::new()),
            make_entry("guard_neg_2_dup_site", vec![1, 5], vec![], json!({"outcome": "exception", "exception_type": "InvalidArgumentException", "message_contains": "bad"}), Some("Svc.php:5"), BTreeMap::new()),
            make_entry("extra_branch", vec![1, 2, 8, 9], vec![], json!({"outcome": "return", "value": 10}), None, BTreeMap::new()),
        ];

        let cfg = MinimizeConfig::default();
        let (summary, pending) = minimize_target_entries(&mut entries, Some(&target), None, &cfg);
        assert!(pending.is_none());
        assert_eq!(summary.total_scenarios, 7);
        assert_eq!(summary.kept_scenarios, 5); // 3 anchors + guard_neg_1 + extra_branch
        assert_eq!(summary.pruned_scenarios, 2);
        assert_eq!(summary.pruned_duplicate_exception, 1);
        assert_eq!(summary.pruned_redundant_coverage, 1);
        assert_eq!(entries[0].status.as_deref(), Some("kept"));
        assert_eq!(entries[1].status.as_deref(), Some("kept"));
        assert_eq!(entries[2].status.as_deref(), Some("kept"));
        assert_eq!(entries[3].status.as_deref(), Some("pruned"));
        assert_eq!(entries[4].status.as_deref(), Some("kept"));
        assert_eq!(entries[5].status.as_deref(), Some("pruned"));
        assert_eq!(entries[5].prune_reason.as_deref(), Some("duplicate_exception"));
        assert_eq!(entries[6].status.as_deref(), Some("kept"));
    }

    #[test]
    fn test_outcome_bucket_and_mock_trace_preserve_single_line_contrasts() {
        let mut trace_called = BTreeMap::new();
        trace_called.insert("dep::fallback".to_string(), 1);
        let mut entries = vec![
            make_entry("Svc_run_boundary_nominal", vec![10], vec![], json!({"outcome": "return", "value": true}), None, BTreeMap::new()),
            make_entry("contrast_false", vec![10], vec![], json!({"outcome": "return", "value": false}), None, BTreeMap::new()),
            make_entry("contrast_mock_call", vec![10], vec![], json!({"outcome": "return", "value": true}), None, trace_called),
            make_entry("true_redundant", vec![10], vec![], json!({"outcome": "return", "value": true}), None, BTreeMap::new()),
        ];

        let (summary, _) = minimize_target_entries(&mut entries, None, None, &MinimizeConfig::default());
        assert_eq!(summary.kept_scenarios, 3);
        assert_eq!(summary.pruned_scenarios, 1);
        assert_eq!(entries[1].status.as_deref(), Some("kept"));
        assert_eq!(entries[2].status.as_deref(), Some("kept"));
        assert_eq!(entries[3].status.as_deref(), Some("pruned"));
    }

    #[test]
    fn test_php_pcov_inline_branch_tier1_tiebreak() {
        let target = make_target(vec![
            ("Svc_run_boundary_nominal", false, ScenarioMode::SymbolicContract, None, vec!["happy_path"]),
            ("flip_1", false, ScenarioMode::SymbolicContract, None, vec!["mock_branch_flip"]),
            ("nullable_1", false, ScenarioMode::SymbolicContract, None, vec!["mock_nullable"]),
            ("plain_dup", false, ScenarioMode::SymbolicContract, None, vec![]),
        ]);
        let inline_lines: HashSet<usize> = [12].into_iter().collect();
        let mut entries = vec![
            make_entry("Svc_run_boundary_nominal", vec![12], vec![], json!({"outcome": "return", "value": true}), None, BTreeMap::new()),
            make_entry("flip_1", vec![12], vec![], json!({"outcome": "return", "value": true}), None, BTreeMap::new()),
            make_entry("nullable_1", vec![12], vec![], json!({"outcome": "return", "value": true}), None, BTreeMap::new()),
            make_entry("plain_dup", vec![12], vec![], json!({"outcome": "return", "value": true}), None, BTreeMap::new()),
        ];
        let cfg = MinimizeConfig {
            enabled: true,
            php_driver: PhpCoverageDriver::Pcov,
            max_scenarios_per_target: None,
            inline_branch_tiebreak_cap: 2,
        };
        let (summary, pending) = minimize_target_entries(&mut entries, Some(&target), Some(&inline_lines), &cfg);
        assert!(pending.is_none());
        assert_eq!(summary.kept_scenarios, 3);
        assert_eq!(entries[1].status.as_deref(), Some("kept"));
        assert_eq!(entries[2].status.as_deref(), Some("kept"));
        assert_eq!(entries[3].status.as_deref(), Some("pruned"));
    }

    #[test]
    fn test_graceful_no_coverage_fallback_collapses_duplicate_exceptions() {
        let mut entries = vec![
            make_entry("Svc_run_boundary_nominal", vec![], vec![], json!({"outcome": "return", "value": 1}), None, BTreeMap::new()),
            make_entry("exc1", vec![], vec![], json!({"outcome": "exception", "exception_type": "Error", "message_contains": "x=1"}), Some("a.js:10"), BTreeMap::new()),
            make_entry("exc2", vec![], vec![], json!({"outcome": "exception", "exception_type": "Error", "message_contains": "x=2"}), Some("a.js:10"), BTreeMap::new()),
            make_entry("other", vec![], vec![], json!({"outcome": "return", "value": 2}), None, BTreeMap::new()),
        ];
        let (summary, _) = minimize_target_entries(&mut entries, None, None, &MinimizeConfig::default());
        assert!(summary.fallback_no_coverage);
        assert_eq!(summary.kept_scenarios, 3);
        assert_eq!(summary.pruned_duplicate_exception, 1);
        assert_eq!(entries[2].status.as_deref(), Some("pruned"));
    }

    #[test]
    fn test_v8_interval_refinement_preserves_taken_and_skipped_if_branches() {
        let mut entries = vec![
            make_entry(
                "taken_1",
                vec![1, 2, 3],
                vec!["hit:0:100"],
                json!({"outcome": "return", "value": 1}),
                None,
                BTreeMap::new(),
            ),
            make_entry(
                "skipped_1",
                vec![1, 3],
                vec!["hit:0:20", "hit:35:100", "skip:20:35"],
                json!({"outcome": "return", "value": 1}),
                None,
                BTreeMap::new(),
            ),
            make_entry(
                "taken_dup",
                vec![1, 2, 3],
                vec!["hit:0:100"],
                json!({"outcome": "return", "value": 1}),
                None,
                BTreeMap::new(),
            ),
        ];

        let (summary, _) = minimize_target_entries(&mut entries, None, None, &MinimizeConfig::default());
        assert_eq!(summary.total_scenarios, 3);
        assert_eq!(summary.kept_scenarios, 2);
        assert_eq!(summary.pruned_scenarios, 1);
        assert_eq!(entries[0].status.as_deref(), Some("kept"));
        assert_eq!(entries[1].status.as_deref(), Some("kept"));
        assert_eq!(entries[2].status.as_deref(), Some("pruned"));
        assert_eq!(entries[2].prune_reason.as_deref(), Some("redundant_coverage"));
    }

    #[test]
    fn test_v8_nested_closure_fnkey_not_swallowed_by_outer_fn() {
        let mut entries = vec![
            make_entry(
                "Svc_run_boundary_nominal",
                vec![10, 11],
                vec!["hit:0-200:0:200"],
                json!({"outcome": "return", "value": true}),
                None,
                BTreeMap::new(),
            ),
            make_entry(
                "outer_plus_callback",
                vec![10, 11, 12],
                vec!["hit:0-200:0:200", "hit:80-120:80:120"],
                json!({"outcome": "return", "value": true}),
                None,
                BTreeMap::new(),
            ),
        ];
        // Even with identical line sets, distinct fnKey callback coverage must keep both scenarios
        entries[1].coverage.as_mut().unwrap().lines = vec![10, 11];

        let (summary, _) = minimize_target_entries(&mut entries, None, None, &MinimizeConfig::default());
        assert_eq!(summary.kept_scenarios, 2);
        assert_eq!(summary.pruned_scenarios, 0);
        assert_eq!(entries[0].status.as_deref(), Some("kept"));
        assert_eq!(entries[1].status.as_deref(), Some("kept"));
    }
}
