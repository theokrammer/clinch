use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use clinch_core::ScenarioDocument;
use clinch_sandbox::{StagingEntry, StagingManager};
use serde_json::Value;

use crate::config::ClinchConfig;

fn truncate_str(s: &str, max_len: usize) -> String {
    if max_len <= 3 {
        return s.chars().take(max_len).collect();
    }
    let count = s.chars().count();
    if count <= max_len {
        s.to_string()
    } else {
        let prefix: String = s.chars().take(max_len - 3).collect();
        format!("{}...", prefix)
    }
}

pub fn summarize_json_value(v: &Value, max_len: usize) -> String {
    let raw = match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("{:?}", s),
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().take(3).map(|x| summarize_json_value(x, 16)).collect();
            let more = if arr.len() > 3 { format!(",+{}", arr.len() - 3) } else { String::new() };
            format!("[{}{}]", parts.join(","), more)
        }
        Value::Object(obj) => {
            if let Some(ty) = obj.get("$type").and_then(|x| x.as_str()) {
                let short_ty = ty.rsplit('\\').next().unwrap_or(ty);
                if let Some(props) = obj.get("$props").and_then(|x| x.as_object()) {
                    let p_str: Vec<String> = props
                        .iter()
                        .take(2)
                        .map(|(k, pv)| format!("{}={}", k, summarize_json_value(pv, 12)))
                        .collect();
                    format!("{}{{{}}}", short_ty, p_str.join(","))
                } else if let Some(val) = obj.get("value") {
                    format!("{}({})", short_ty, summarize_json_value(val, 14))
                } else {
                    short_ty.to_string()
                }
            } else {
                let kv: Vec<String> = obj
                    .iter()
                    .take(3)
                    .map(|(k, pv)| format!("{}={}", k, summarize_json_value(pv, 14)))
                    .collect();
                let more = if obj.len() > 3 { format!(",+{}", obj.len() - 3) } else { String::new() };
                format!("{}{}", kv.join(","), more)
            }
        }
    };
    truncate_str(&raw, max_len)
}

pub fn summarize_expected(expected: &Value, max_len: usize) -> String {
    let outcome = expected.get("outcome").and_then(|v| v.as_str()).unwrap_or("return");
    let raw = if outcome == "exception" || expected.get("exception_type").is_some() {
        let ety = expected
            .get("exception_type")
            .and_then(|v| v.as_str())
            .unwrap_or("Exception");
        let short_ty = ety.rsplit('\\').next().unwrap_or(ety);
        let msg = expected
            .get("message_contains")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if msg.is_empty() {
            format!("Err({})", short_ty)
        } else {
            format!("Err({}: {:?})", short_ty, truncate_str(msg, 20))
        }
    } else if let Some(val) = expected.get("value") {
        summarize_json_value(val, max_len)
    } else if let Some(ty) = expected.get("type").and_then(|v| v.as_str()) {
        format!("<{}>", ty)
    } else {
        "ok".to_string()
    };
    truncate_str(&raw, max_len)
}

fn format_cov_delta(entry: &StagingEntry) -> String {
    let l = entry
        .new_lines
        .map(|n| format!("+{}L", n))
        .unwrap_or_else(|| "-".to_string());
    let b = entry
        .new_branches
        .map(|n| format!("+{}B", n))
        .unwrap_or_else(|| "-".to_string());
    format!("{}/{}", l, b)
}

fn format_status_and_tags(
    entry: &StagingEntry,
    doc: Option<&ScenarioDocument>,
) -> String {
    let sc = doc.and_then(|d| {
        d.targets
            .iter()
            .find(|t| t.id == entry.target)
            .and_then(|t| t.scenarios.iter().find(|s| s.name == entry.scenario))
    });
    let mut parts: Vec<String> = Vec::new();
    if entry.status.as_deref() == Some("skip") {
        let reason = entry
            .skip_reason
            .as_deref()
            .unwrap_or("unrecordable");
        parts.push(format!("SKIP({})", truncate_str(reason, 28)));
    } else if entry.status.as_deref() == Some("unrecordable") {
        let reason = entry
            .skip_reason
            .as_deref()
            .unwrap_or("unrecordable");
        parts.push(format!("UNRECORDABLE({})", truncate_str(reason, 28)));
    } else if entry.status.as_deref() == Some("pruned") {
        let reason = entry
            .prune_reason
            .as_deref()
            .unwrap_or("pruned");
        parts.push(format!("PRUNED({})", reason));
    } else {
        parts.push("KEPT".to_string());
    }
    if entry.lock_on_approve == Some(true) || sc.map_or(false, |s| s.locked) {
        parts.push("locked".to_string());
    }
    if let Some(s) = sc {
        for tag in s.tags.iter().take(2) {
            if !parts.contains(tag) {
                parts.push(tag.clone());
            }
        }
    }
    parts.join(" ")
}

/// Renders a compact per-target review table for staged entries paired with their primary ScenarioDocument.
/// Returns `(formatted_table, entry_index_order)` where index order matches the numbered `#` rows (1-based).
pub fn format_review_table_with_order(
    doc: Option<&ScenarioDocument>,
    entries: &[StagingEntry],
) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut order = Vec::with_capacity(entries.len());

    let mut target_order: Vec<String> = Vec::new();
    let mut by_target: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, e) in entries.iter().enumerate() {
        if !by_target.contains_key(&e.target) {
            target_order.push(e.target.clone());
        }
        by_target.entry(e.target.clone()).or_default().push(idx);
    }

    let mut row_num = 1usize;
    let mut kept_total = 0usize;
    let mut pruned_total = 0usize;
    let mut unrecordable_total = 0usize;
    let mut locked_total = 0usize;

    for tid in target_order {
        out.push_str(&format!("\nTarget: {}\n", tid));
        out.push_str(&format!(
            "  {:<3} | {:<28} | {:<38} | {:<9} | {}\n",
            "#", "Scenario", "Inputs -> Expected", "+L/+B", "Status / Tags"
        ));
        out.push_str(&format!("  {}\n", "-".repeat(106)));

        let indices = by_target.remove(&tid).unwrap_or_default();

        for i in indices {
            let e = &entries[i];
            order.push(i);
            let sc_def = doc.and_then(|d| {
                d.targets
                    .iter()
                    .find(|t| t.id == e.target)
                    .and_then(|t| t.scenarios.iter().find(|s| s.name == e.scenario))
            });
            let inputs_str = sc_def
                .map(|s| summarize_json_value(&s.inputs, 18))
                .unwrap_or_else(|| "-".to_string());
            let exp_str = summarize_expected(&e.expected, 18);
            let io_col = truncate_str(&format!("{} -> {}", inputs_str, exp_str), 38);
            let cov_col = format_cov_delta(e);
            let status_col = format_status_and_tags(e, doc);

            if matches!(e.status.as_deref(), Some("unrecordable") | Some("skip")) {
                unrecordable_total += 1;
            } else if e.status.as_deref() == Some("pruned") {
                pruned_total += 1;
            } else {
                kept_total += 1;
            }
            if e.lock_on_approve == Some(true) || sc_def.map_or(false, |s| s.locked) {
                locked_total += 1;
            }

            out.push_str(&format!(
                "  {:<3} | {:<28} | {:<38} | {:<9} | {}\n",
                row_num,
                truncate_str(&e.scenario, 28),
                io_col,
                cov_col,
                status_col
            ));
            row_num += 1;
        }
    }

    if unrecordable_total > 0 {
        out.push_str(&format!(
            "\nSummary: Kept: {} | Pruned: {} | Unrecordable: {} | Locked: {}\n",
            kept_total, pruned_total, unrecordable_total, locked_total
        ));
    } else {
        out.push_str(&format!(
            "\nSummary: Kept: {} | Pruned: {} | Locked: {}\n",
            kept_total, pruned_total, locked_total
        ));
    }
    (out, order)
}

fn sort_entries_kept_first(entries: &mut Vec<StagingEntry>) {
    let mut target_order: Vec<String> = Vec::new();
    let mut by_target: BTreeMap<String, Vec<StagingEntry>> = BTreeMap::new();
    for e in entries.drain(..) {
        if !by_target.contains_key(&e.target) {
            target_order.push(e.target.clone());
        }
        by_target.entry(e.target.clone()).or_default().push(e);
    }
    for tid in target_order {
        if let Some(mut list) = by_target.remove(&tid) {
            list.sort_by_key(|e| usize::from(e.status.as_deref() == Some("pruned")));
            entries.extend(list);
        }
    }
}

pub fn format_review_table(doc: Option<&ScenarioDocument>, entries: &[StagingEntry]) -> String {
    let mut sorted = entries.to_vec();
    sort_entries_kept_first(&mut sorted);
    format_review_table_with_order(doc, &sorted).0
}

fn resolve_staging_files(dir: &Path, file_filter: Option<&str>) -> anyhow::Result<Vec<PathBuf>> {
    let config = ClinchConfig::load_from_dir(dir)?;
    let scenario_dir = dir.join(&config.project.scenario_dir);
    if let Some(target_file) = file_filter {
        let p = PathBuf::from(target_file);
        let path = if p.is_absolute() { p } else { dir.join(p) };
        if !path.exists() {
            anyhow::bail!("Specified file does not exist: {}", path.display());
        }
        let staging_path = if path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .contains(".staging.")
        {
            path
        } else {
            StagingManager::staging_path_for(&path)
        };
        if !staging_path.exists() {
            anyhow::bail!("No staging file found for {}", staging_path.display());
        }
        Ok(vec![staging_path])
    } else {
        let mut files = StagingManager::find_staging_files(&scenario_dir)?;
        files.sort();
        Ok(files)
    }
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

fn write_stdout_or_stop_on_pipe(out: &mut impl Write, text: &str) -> anyhow::Result<bool> {
    match out.write_all(text.as_bytes()).and_then(|_| out.flush()) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub fn handle_review(dir: &Path, file_filter: Option<&str>) -> anyhow::Result<()> {
    let staging_files = resolve_staging_files(dir, file_filter)?;
    let mut stdout = io::stdout().lock();
    if staging_files.is_empty() {
        let _ = write_stdout_or_stop_on_pipe(&mut stdout, "No pending staging files found.\n")?;
        return Ok(());
    }

    let mut grand_kept = 0usize;
    let mut grand_pruned = 0usize;
    let mut grand_unrecordable = 0usize;
    for sf in &staging_files {
        let mut entries = StagingManager::read_staging(sf)?;
        sort_entries_kept_first(&mut entries);
        let main_path = main_path_for_staging(sf);
        let doc: Option<ScenarioDocument> = fs::read_to_string(&main_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        let chunk = format!("=== {} ===\n{}", sf.display(), format_review_table(doc.as_ref(), &entries));
        if !write_stdout_or_stop_on_pipe(&mut stdout, &chunk)? {
            return Ok(());
        }
        for e in &entries {
            if matches!(e.status.as_deref(), Some("unrecordable") | Some("skip")) {
                grand_unrecordable += 1;
            } else if e.status.as_deref() == Some("pruned") {
                grand_pruned += 1;
            } else {
                grand_kept += 1;
            }
        }
    }
    let summary_line = if grand_unrecordable > 0 {
        format!(
            "\nTotal across {} staging file(s): {} kept, {} pruned, {} unrecordable.\n",
            staging_files.len(),
            grand_kept,
            grand_pruned,
            grand_unrecordable
        )
    } else {
        format!(
            "\nTotal across {} staging file(s): {} kept, {} pruned.\n",
            staging_files.len(),
            grand_kept,
            grand_pruned
        )
    };
    let _ = write_stdout_or_stop_on_pipe(&mut stdout, &summary_line)?;
    Ok(())
}

fn parse_id_spec(spec: &str, max_id: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for part in spec.split([',', ' ']) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-') {
            if let (Ok(start), Ok(end)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                for id in start..=end {
                    if id >= 1 && id <= max_id && !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
        } else if let Ok(id) = p.parse::<usize>() {
            if id >= 1 && id <= max_id && !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

pub fn handle_approve_interactive(dir: &Path, file_filter: Option<&str>) -> anyhow::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    handle_approve_interactive_with_io(dir, file_filter, &mut reader, &mut writer)
}

pub fn handle_approve_interactive_with_io<R: BufRead, W: Write>(
    dir: &Path,
    file_filter: Option<&str>,
    reader: &mut R,
    writer: &mut W,
) -> anyhow::Result<()> {
    let staging_files = resolve_staging_files(dir, file_filter)?;
    if staging_files.is_empty() {
        writeln!(writer, "No pending staging files found to approve.")?;
        return Ok(());
    }

    let mut total_kept = 0usize;
    let mut total_pruned = 0usize;
    let mut total_files = 0usize;

    for sf in staging_files {
        let mut entries = StagingManager::read_staging(&sf)?;
        sort_entries_kept_first(&mut entries);
        let main_path = main_path_for_staging(&sf);
        let doc: Option<ScenarioDocument> = fs::read_to_string(&main_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());

        loop {
            let (table, order) = format_review_table_with_order(doc.as_ref(), &entries);
            writeln!(writer, "\n=== {} ===", sf.display())?;
            write!(writer, "{}", table)?;
            write!(
                writer,
                "[a]pprove  [d <ids>]rop  [r <ids>]estore  [l <ids>]ock  [i <id>]nspect  [s]kip  [q]uit > "
            )?;
            writer.flush()?;

            let mut line = String::new();
            let read_n = reader.read_line(&mut line)?;
            if read_n == 0 {
                return Ok(());
            }
            let cmd = line.trim();
            if cmd.is_empty() || cmd == "a" || cmd == "approve" {
                StagingManager::write_staging(&sf, &entries)?;
                let (merged, pruned) = StagingManager::merge_verified_staging_with_report(&sf)?;
                writeln!(
                    writer,
                    "  Approved {} kept, {} pruned from {}",
                    merged,
                    pruned,
                    sf.display()
                )?;
                total_kept += merged;
                total_pruned += pruned;
                total_files += 1;
                break;
            } else if cmd == "s" || cmd == "skip" {
                writeln!(writer, "  Skipped {}", sf.display())?;
                break;
            } else if cmd == "q" || cmd == "quit" {
                writeln!(
                    writer,
                    "Stopped interactive review ({} kept, {} pruned across {} file(s)).",
                    total_kept, total_pruned, total_files
                )?;
                return Ok(());
            } else if let Some(rest) = cmd.strip_prefix("d ").or_else(|| cmd.strip_prefix("drop ")) {
                for row_id in parse_id_spec(rest, order.len()) {
                    let e_idx = order[row_id - 1];
                    let entry = &mut entries[e_idx];
                    let is_protected = doc.as_ref().map_or(false, |d| {
                        d.targets
                            .iter()
                            .find(|t| t.id == entry.target)
                            .and_then(|t| t.scenarios.iter().find(|s| s.name == entry.scenario))
                            .map_or(false, |s| {
                                s.locked || s.mode == clinch_core::ScenarioMode::Manual
                            })
                    });
                    if is_protected {
                        writeln!(
                            writer,
                            "  #{} ({}) is locked/manual and cannot be dropped.",
                            row_id, entry.scenario
                        )?;
                    } else {
                        entry.status = Some("pruned".to_string());
                        entry.prune_reason = Some("manual_drop".to_string());
                    }
                }
            } else if let Some(rest) = cmd.strip_prefix("r ").or_else(|| cmd.strip_prefix("restore ")) {
                for row_id in parse_id_spec(rest, order.len()) {
                    let e_idx = order[row_id - 1];
                    entries[e_idx].status = Some("kept".to_string());
                    entries[e_idx].prune_reason = None;
                }
            } else if let Some(rest) = cmd.strip_prefix("l ").or_else(|| cmd.strip_prefix("lock ")) {
                for row_id in parse_id_spec(rest, order.len()) {
                    let e_idx = order[row_id - 1];
                    entries[e_idx].status = Some("kept".to_string());
                    entries[e_idx].prune_reason = None;
                    entries[e_idx].lock_on_approve = Some(true);
                }
            } else if let Some(rest) = cmd.strip_prefix("i ").or_else(|| cmd.strip_prefix("inspect ")) {
                for row_id in parse_id_spec(rest, order.len()) {
                    let e_idx = order[row_id - 1];
                    let entry = &entries[e_idx];
                    let sc_def = doc.as_ref().and_then(|d| {
                        d.targets
                            .iter()
                            .find(|t| t.id == entry.target)
                            .and_then(|t| t.scenarios.iter().find(|s| s.name == entry.scenario))
                    });
                    writeln!(writer, "--- #{} {} :: {} ---", row_id, entry.target, entry.scenario)?;
                    if let Some(s) = sc_def {
                        writeln!(writer, "Inputs: {}", serde_json::to_string_pretty(&s.inputs)?)?;
                    }
                    writeln!(
                        writer,
                        "Expected: {}",
                        serde_json::to_string_pretty(&entry.expected)?
                    )?;
                    if !entry.mock_trace.is_empty() {
                        writeln!(writer, "Mock trace: {:?}", entry.mock_trace)?;
                    }
                }
            } else {
                writeln!(writer, "Unknown command '{}'. Use a, d <ids>, r <ids>, l <ids>, i <id>, s, or q.", cmd)?;
            }
        }
    }

    writeln!(
        writer,
        "\nSuccessfully approved: {} kept, {} pruned across {} file(s).",
        total_kept, total_pruned, total_files
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::tempdir;

    #[test]
    fn test_review_table_and_interactive_approve_commands() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let sc_dir = dir.join("tests/scenarios");
        fs::create_dir_all(&sc_dir).unwrap();

        let main_path = sc_dir.join("Calc.clinch.json");
        let staging_path = StagingManager::staging_path_for(&main_path);

        let main_doc = serde_json::json!({
            "schema_version": "1.0",
            "source": {"file": "src/Calc.ts", "content_hash": "sha256:1", "analyzer": "test", "dependencies": {}},
            "fixtures": {},
            "targets": [{
                "id": "Calc.div",
                "kind": "method",
                "signature": {"constructor_args": [], "parameters": [], "return_type": "number"},
                "detected_side_effects": [],
                "scenarios": [
                    {"name": "nominal", "mode": "symbolic_contract", "tags": ["happy_path"], "inputs": {"a": 10, "b": 2}, "expected": {"outcome": "return", "value": 5}},
                    {"name": "zero_div", "mode": "symbolic_contract", "tags": ["guard_clause"], "inputs": {"a": 10, "b": 0}, "expected": {"outcome": "exception", "exception_type": "Error"}},
                    {"name": "extra_dup", "mode": "symbolic_contract", "tags": [], "inputs": {"a": 20, "b": 4}, "expected": {"outcome": "return", "value": 5}}
                ]
            }]
        });
        fs::write(&main_path, serde_json::to_string_pretty(&main_doc).unwrap()).unwrap();

        let entries = vec![
            StagingEntry {
                target: "Calc.div".to_string(),
                scenario: "nominal".to_string(),
                recorded_at: "2026-11-28T00:00:00Z".to_string(),
                mode: "recorded".to_string(),
                expected: serde_json::json!({"outcome": "return", "value": 5}),
                status: Some("kept".to_string()),
                new_lines: Some(3),
                ..Default::default()
            },
            StagingEntry {
                target: "Calc.div".to_string(),
                scenario: "zero_div".to_string(),
                recorded_at: "2026-11-28T00:00:00Z".to_string(),
                mode: "recorded".to_string(),
                expected: serde_json::json!({"outcome": "exception", "exception_type": "Error", "message_contains": "div by zero"}),
                status: Some("pruned".to_string()),
                prune_reason: Some("redundant_coverage".to_string()),
                new_lines: Some(0),
                ..Default::default()
            },
            StagingEntry {
                target: "Calc.div".to_string(),
                scenario: "extra_dup".to_string(),
                recorded_at: "2026-11-28T00:00:00Z".to_string(),
                mode: "recorded".to_string(),
                expected: serde_json::json!({"outcome": "return", "value": 5}),
                status: Some("kept".to_string()),
                new_lines: Some(0),
                ..Default::default()
            },
        ];
        StagingManager::write_staging(&staging_path, &entries).unwrap();

        // Scripted commands: inspect row 1, drop row 2 (extra_dup), restore row 3 (zero_div), lock row 1, approve
        let script = "i 1\nd 2\nr 3\nl 1\na\n";
        let mut reader = Cursor::new(script.as_bytes());
        let mut out = Vec::new();
        handle_approve_interactive_with_io(dir, None, &mut reader, &mut out).unwrap();

        let output_str = String::from_utf8(out).unwrap();
        assert!(output_str.contains("Target: Calc.div"));
        assert!(output_str.contains("Approved 2 kept, 1 pruned"));

        let final_doc: ScenarioDocument =
            serde_json::from_str(&fs::read_to_string(&main_path).unwrap()).unwrap();
        let names: Vec<&str> = final_doc.targets[0]
            .scenarios
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(names, vec!["nominal", "zero_div"]);
        assert!(final_doc.targets[0].scenarios[0].locked);
    }
}
