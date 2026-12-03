use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum StagingError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Staging verification failed: {0}")]
    VerificationFailed(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagingCoverage {
    pub driver: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StagingEntry {
    pub target: String,
    pub scenario: String,
    pub recorded_at: String,
    pub mode: String,
    pub expected: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<StagingCoverage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throw_site: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mock_trace: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_lines: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_branches: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_on_approve: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagingDocument {
    pub entries: Vec<StagingEntry>,
    pub source_file: String,
}

/// Manages .clinch.staging.json lifecycle:
/// 1. Write staged outcomes from --record runs
/// 2. Verify staged outcomes by re-running in sandbox
/// 3. Merge verified staging back into the main .clinch.json
pub struct StagingManager;

impl StagingManager {
    /// Find all .clinch.staging.json files under a directory.
    pub fn find_staging_files(dir: &Path) -> Result<Vec<PathBuf>, StagingError> {
        let mut staging_files = Vec::new();
        if !dir.exists() {
            return Ok(staging_files);
        }
        for entry in walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if path.is_file() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if name.ends_with(".clinch.staging.json") || name.ends_with(".staging.json") {
                    staging_files.push(path.to_path_buf());
                }
            }
        }
        Ok(staging_files)
    }

    /// Write staging entries to a .clinch.staging.json file.
    pub fn write_staging(
        staging_path: &Path,
        entries: &[StagingEntry],
    ) -> Result<(), StagingError> {
        let content = serde_json::to_string_pretty(entries)?;
        if let Some(parent) = staging_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(staging_path, content)?;
        Ok(())
    }

    /// Read staging entries from a .clinch.staging.json file.
    pub fn read_staging(staging_path: &Path) -> Result<Vec<StagingEntry>, StagingError> {
        let content = fs::read_to_string(staging_path)?;
        let entries: Vec<StagingEntry> = serde_json::from_str(&content)?;
        Ok(entries)
    }

    /// Merge verified staging entries back into the main .clinch.json.
    /// Returns the number of kept scenarios merged.
    pub fn merge_verified_staging(staging_path: &Path) -> Result<usize, StagingError> {
        let (merged_count, _pruned_count) = Self::merge_verified_staging_with_report(staging_path)?;
        Ok(merged_count)
    }

    /// Merge verified staging entries back into the main .clinch.json.
    /// Returns `(merged_kept_count, pruned_count)`.
    pub fn merge_verified_staging_with_report(
        staging_path: &Path,
    ) -> Result<(usize, usize), StagingError> {
        let (merged, pruned, _) =
            Self::merge_verified_staging_with_options(staging_path, false)?;
        Ok((merged, pruned))
    }

    /// Merge verified staging entries back into the main `.clinch.json`.
    /// Returns `(merged_kept_count, pruned_count, skipped_count)`.
    pub fn merge_verified_staging_with_options(
        staging_path: &Path,
        skip_unrecorded: bool,
    ) -> Result<(usize, usize, usize), StagingError> {
        let parent = staging_path.parent().unwrap_or(Path::new("."));
        let filename = staging_path.file_name().unwrap_or_default().to_string_lossy();
        let main_filename = if filename.ends_with(".staging.json") {
            format!("{}{}", &filename[..filename.len() - ".staging.json".len()], ".json")
        } else {
            filename.replace(".staging.json", ".json")
        };
        let main_path = parent.join(main_filename);

        if !main_path.exists() {
            return Err(StagingError::VerificationFailed(format!(
                "Main scenario file not found: {}",
                main_path.display()
            )));
        }

        let entries = Self::read_staging(staging_path)?;
        let content = fs::read_to_string(&main_path)?;
        let mut doc: serde_json::Value = serde_json::from_str(&content)?;

        let mut merged_count = 0usize;
        let mut pruned_count = 0usize;
        let mut skipped_count = 0usize;

        if let Some(targets) = doc.get_mut("targets").and_then(|t| t.as_array_mut()) {
            for entry in &entries {
                if let Some(target) = targets.iter_mut().find(|t| {
                    t.get("id").and_then(|id| id.as_str()) == Some(&entry.target)
                }) {
                    let scenarios = target
                        .get_mut("scenarios")
                        .and_then(|s| s.as_array_mut());

                    if let Some(scenarios) = scenarios {
                        let is_skip = entry.status.as_deref() == Some("skip");
                        let is_unrecordable = entry.status.as_deref() == Some("unrecordable");
                        if is_skip || is_unrecordable {
                            if is_skip || skip_unrecorded {
                                if let Some(existing) = scenarios.iter_mut().find(|s| {
                                    s.get("name").and_then(|n| n.as_str()) == Some(&entry.scenario)
                                }) {
                                    let is_locked = existing
                                        .get("locked")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false);
                                    let is_manual = existing
                                        .get("mode")
                                        .and_then(|v| v.as_str())
                                        == Some("manual");
                                    if !is_locked && !is_manual {
                                        if let Some(obj) = existing.as_object_mut() {
                                            obj.insert(
                                                "skipped".to_string(),
                                                serde_json::Value::Bool(true),
                                            );
                                            let reason = entry
                                                .skip_reason
                                                .clone()
                                                .unwrap_or_else(|| "unrecordable".to_string());
                                            obj.insert(
                                                "skip_reason".to_string(),
                                                serde_json::Value::String(reason),
                                            );
                                            skipped_count += 1;
                                        }
                                    }
                                }
                            }
                            continue;
                        }

                        if entry.status.as_deref() == Some("pruned") {
                            let before = scenarios.len();
                            scenarios.retain(|s| {
                                if s.get("name").and_then(|n| n.as_str()) != Some(&entry.scenario) {
                                    return true;
                                }
                                let is_locked =
                                    s.get("locked").and_then(|v| v.as_bool()).unwrap_or(false);
                                let is_manual =
                                    s.get("mode").and_then(|v| v.as_str()) == Some("manual");
                                is_locked || is_manual
                            });
                            pruned_count += before.saturating_sub(scenarios.len());
                            continue;
                        }

                        let mut expected_val = entry.expected.clone();
                        if let Some(obj) = expected_val.as_object_mut() {
                            if !obj.contains_key("outcome") {
                                if obj.contains_key("exception") || obj.contains_key("exception_type") {
                                    obj.insert("outcome".to_string(), serde_json::Value::String("exception".to_string()));
                                } else {
                                    obj.insert("outcome".to_string(), serde_json::Value::String("return".to_string()));
                                }
                            }
                        }

                        // Update existing or append new
                        if let Some(existing) = scenarios.iter_mut().find(|s| {
                            s.get("name").and_then(|n| n.as_str()) == Some(&entry.scenario)
                        }) {
                            existing["expected"] = expected_val;
                            existing["mode"] = serde_json::Value::String("recorded".to_string());
                            if let Some(obj) = existing.as_object_mut() {
                                obj.remove("stale");
                                obj.remove("skipped");
                                obj.remove("skip_reason");
                                if entry.lock_on_approve == Some(true) {
                                    obj.insert("locked".to_string(), serde_json::Value::Bool(true));
                                }
                            }
                        } else {
                            let mut new_scenario = serde_json::Map::new();
                            new_scenario.insert("name".to_string(), serde_json::Value::String(entry.scenario.clone()));
                            new_scenario.insert("mode".to_string(), serde_json::Value::String("recorded".to_string()));
                            new_scenario.insert(
                                "locked".to_string(),
                                serde_json::Value::Bool(entry.lock_on_approve == Some(true)),
                            );
                            new_scenario.insert("stale".to_string(), serde_json::Value::Bool(false));
                            new_scenario.insert("inputs".to_string(), serde_json::Value::Object(serde_json::Map::new()));
                            new_scenario.insert("expected".to_string(), expected_val);
                            scenarios.push(serde_json::Value::Object(new_scenario));
                        }
                        merged_count += 1;
                    }
                }
            }
        }

        // Garbage-collect unused fixture keys after scenario updates/pruning
        let mut used_fixture_keys: HashSet<String> = HashSet::new();
        if let Some(targets) = doc.get("targets").and_then(|t| t.as_array()) {
            for target in targets {
                if let Some(scenarios) = target.get("scenarios").and_then(|s| s.as_array()) {
                    for sc in scenarios {
                        if let Some(mocks) = sc.get("mocks").and_then(|m| m.as_array()) {
                            for m in mocks {
                                if let Some(ref_str) = m.get("$ref").and_then(|r| r.as_str()) {
                                    if let Some(key) = ref_str.strip_prefix("#/fixtures/") {
                                        used_fixture_keys.insert(key.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(fixtures) = doc.get_mut("fixtures").and_then(|f| f.as_object_mut()) {
            fixtures.retain(|k, _| used_fixture_keys.contains(k));
        }

        let output = serde_json::to_string_pretty(&doc)?;
        fs::write(&main_path, output)?;
        fs::remove_file(staging_path)?;

        Ok((merged_count, pruned_count, skipped_count))
    }

    /// Marks unlocked `symbolic_contract` scenarios that did not complete recording as `skipped: true`.
    pub fn mark_unrecorded_scenarios_skipped(
        scenario_dir: &Path,
        scoped_files: Option<&[PathBuf]>,
    ) -> Result<usize, StagingError> {
        let mut candidate_files: Vec<PathBuf> = Vec::new();
        if let Some(scoped) = scoped_files {
            for p in scoped {
                if p.is_file() {
                    candidate_files.push(p.clone());
                }
            }
        } else if scenario_dir.exists() {
            for entry in walkdir::WalkDir::new(scenario_dir)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                let p = entry.path();
                if p.is_file() {
                    let name = p.file_name().unwrap_or_default().to_string_lossy();
                    if name.ends_with(".clinch.json") && !name.contains(".staging.") {
                        candidate_files.push(p.to_path_buf());
                    }
                }
            }
        }

        let mut marked_total = 0usize;
        for file_path in candidate_files {
            let content = fs::read_to_string(&file_path)?;
            let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&content) else {
                continue;
            };
            let mut file_modified = false;
            if let Some(targets) = doc.get_mut("targets").and_then(|t| t.as_array_mut()) {
                for target in targets {
                    if let Some(scenarios) =
                        target.get_mut("scenarios").and_then(|s| s.as_array_mut())
                    {
                        for sc in scenarios {
                            let is_symbolic =
                                sc.get("mode").and_then(|v| v.as_str()) == Some("symbolic_contract");
                            let is_locked =
                                sc.get("locked").and_then(|v| v.as_bool()).unwrap_or(false);
                            let already_skipped =
                                sc.get("skipped").and_then(|v| v.as_bool()).unwrap_or(false);
                            if is_symbolic && !is_locked && !already_skipped {
                                if let Some(obj) = sc.as_object_mut() {
                                    obj.insert("skipped".to_string(), serde_json::Value::Bool(true));
                                    obj.insert(
                                        "skip_reason".to_string(),
                                        serde_json::Value::String(
                                            "unrecorded_in_sandbox".to_string(),
                                        ),
                                    );
                                    marked_total += 1;
                                    file_modified = true;
                                }
                            }
                        }
                    }
                }
            }
            if file_modified {
                fs::write(&file_path, serde_json::to_string_pretty(&doc)?)?;
            }
        }

        Ok(marked_total)
    }

    /// Merge all staging files under a directory.
    /// Returns (files_merged, scenarios_merged).
    pub fn merge_all_staging(dir: &Path) -> Result<(usize, usize), StagingError> {
        let staging_files = Self::find_staging_files(dir)?;
        let mut total_files = 0;
        let mut total_scenarios = 0;
        for sf in staging_files {
            let count = Self::merge_verified_staging(&sf)?;
            total_files += 1;
            total_scenarios += count;
        }
        Ok((total_files, total_scenarios))
    }

    /// Compute the staging path for a given .clinch.json path.
    pub fn staging_path_for(clinch_path: &Path) -> PathBuf {
        let stem = clinch_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .replace(".clinch.json", "");
        let dir = clinch_path.parent().unwrap_or(Path::new("."));
        dir.join(format!("{}.clinch.staging.json", stem))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_staging_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_path = tmp.path().join("test.clinch.staging.json");

        let entries = vec![
            StagingEntry {
                target: "Calc.add".to_string(),
                scenario: "basic_add".to_string(),
                recorded_at: "2024-01-01T00:00:00Z".to_string(),
                mode: "recorded".to_string(),
                expected: serde_json::json!({"value": 3}),
                ..Default::default()
            },
        ];

        StagingManager::write_staging(&staging_path, &entries).unwrap();
        let read_back = StagingManager::read_staging(&staging_path).unwrap();
        assert_eq!(read_back.len(), 1);
        assert_eq!(read_back[0].target, "Calc.add");
        assert_eq!(read_back[0].expected, serde_json::json!({"value": 3}));
    }

    #[test]
    fn test_merge_verified_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let main_path = tmp.path().join("calc.clinch.json");
        let staging_path = tmp.path().join("calc.clinch.staging.json");

        let main_doc = serde_json::json!({
            "schema_version": "1.0",
            "source": {"file": "calc.ts", "content_hash": "sha256:abc", "analyzer": "test", "dependencies": {}},
            "fixtures": {},
            "targets": [{
                "id": "Calc.add",
                "kind": "method",
                "signature": {"constructor_args": [], "parameters": [], "return_type": "number"},
                "detected_side_effects": [],
                "scenarios": [
                    {"name": "basic_add", "mode": "symbolic_contract", "inputs": [1, 2], "expected": {"value": 3}}
                ]
            }]
        });
        fs::write(&main_path, serde_json::to_string_pretty(&main_doc).unwrap()).unwrap();

        let entries = vec![StagingEntry {
            target: "Calc.add".to_string(),
            scenario: "recorded_sum".to_string(),
            recorded_at: "2024-01-01T00:00:00Z".to_string(),
            mode: "recorded".to_string(),
            expected: serde_json::json!({"value": 7}),
            ..Default::default()
        }];
        StagingManager::write_staging(&staging_path, &entries).unwrap();

        let merged = StagingManager::merge_verified_staging(&staging_path).unwrap();
        assert_eq!(merged, 1);
        assert!(!staging_path.exists()); // Staging file removed after merge

        let final_doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&main_path).unwrap()).unwrap();
        let scenarios = final_doc["targets"][0]["scenarios"].as_array().unwrap();
        assert_eq!(scenarios.len(), 2);
        let recorded = scenarios.iter().find(|s| s["name"] == "recorded_sum").unwrap();
        assert_eq!(recorded["mode"], "recorded");
        assert_eq!(recorded["expected"]["value"], 7);
    }

    #[test]
    fn test_find_staging_files() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a.clinch.staging.json"), "[]").unwrap();
        fs::write(tmp.path().join("b.clinch.json"), "{}").unwrap();
        fs::create_dir_all(tmp.path().join("sub")).unwrap();
        fs::write(tmp.path().join("sub").join("c.clinch.staging.json"), "[]").unwrap();

        let files = StagingManager::find_staging_files(tmp.path()).unwrap();
        assert_eq!(files.len(), 2);
    }

    #[test]
    fn test_merge_all_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let main_path = tmp.path().join("service.clinch.json");
        let staging_path = tmp.path().join("service.clinch.staging.json");

        let main_doc = serde_json::json!({
            "schema_version": "1.0",
            "source": {"file": "service.ts", "content_hash": "sha256:1", "analyzer": "test", "dependencies": {}},
            "fixtures": {},
            "targets": [{
                "id": "Service.test",
                "kind": "method",
                "signature": {"constructor_args": [], "parameters": [], "return_type": "string"},
                "detected_side_effects": [],
                "scenarios": []
            }]
        });
        fs::write(&main_path, serde_json::to_string(&main_doc).unwrap()).unwrap();

        let entries = vec![StagingEntry {
            target: "Service.test".to_string(),
            scenario: "test_run".to_string(),
            recorded_at: "2024-01-01T00:00:00Z".to_string(),
            mode: "recorded".to_string(),
            expected: serde_json::json!({"value": "ok"}),
            ..Default::default()
        }];
        StagingManager::write_staging(&staging_path, &entries).unwrap();

        let (files, scenarios) = StagingManager::merge_all_staging(tmp.path()).unwrap();
        assert_eq!(files, 1);
        assert_eq!(scenarios, 1);
        assert!(!staging_path.exists());
    }

    #[test]
    fn test_merge_prunes_unlocked_protects_locked_and_manual_and_cleans_fixtures() {
        let tmp = tempfile::tempdir().unwrap();
        let main_path = tmp.path().join("service.clinch.json");
        let staging_path = tmp.path().join("service.clinch.staging.json");

        let main_doc = serde_json::json!({
            "schema_version": "1.0",
            "source": {"file": "service.ts", "content_hash": "sha256:1", "analyzer": "test", "dependencies": {}},
            "fixtures": {
                "mock_used": {"target": "repo.get", "when_args": [], "returns": []},
                "mock_orphan": {"target": "repo.save", "when_args": [], "returns": []}
            },
            "targets": [{
                "id": "Service.run",
                "kind": "method",
                "signature": {"constructor_args": [], "parameters": [], "return_type": "string"},
                "detected_side_effects": [],
                "scenarios": [
                    {
                        "name": "keep_me",
                        "mode": "symbolic_contract",
                        "locked": false,
                        "mocks": [{"$ref": "#/fixtures/mock_used"}],
                        "inputs": {},
                        "expected": {"outcome": "return", "value": "a"}
                    },
                    {
                        "name": "prune_me",
                        "mode": "symbolic_contract",
                        "locked": false,
                        "mocks": [{"$ref": "#/fixtures/mock_orphan"}],
                        "inputs": {},
                        "expected": {"outcome": "return", "value": "b"}
                    },
                    {
                        "name": "locked_keep",
                        "mode": "symbolic_contract",
                        "locked": true,
                        "mocks": [],
                        "inputs": {},
                        "expected": {"outcome": "return", "value": "c"}
                    },
                    {
                        "name": "manual_keep",
                        "mode": "manual",
                        "locked": false,
                        "mocks": [],
                        "inputs": {},
                        "expected": {"outcome": "return", "value": "d"}
                    }
                ]
            }]
        });
        fs::write(&main_path, serde_json::to_string_pretty(&main_doc).unwrap()).unwrap();

        let entries = vec![
            StagingEntry {
                target: "Service.run".to_string(),
                scenario: "keep_me".to_string(),
                recorded_at: "2026-11-28T00:00:00Z".to_string(),
                mode: "recorded".to_string(),
                expected: serde_json::json!({"outcome": "return", "value": "A"}),
                status: Some("kept".to_string()),
                new_lines: Some(4),
                lock_on_approve: Some(true),
                ..Default::default()
            },
            StagingEntry {
                target: "Service.run".to_string(),
                scenario: "prune_me".to_string(),
                recorded_at: "2026-11-28T00:00:00Z".to_string(),
                mode: "recorded".to_string(),
                expected: serde_json::json!({"outcome": "return", "value": "b"}),
                status: Some("pruned".to_string()),
                prune_reason: Some("redundant_coverage".to_string()),
                ..Default::default()
            },
            StagingEntry {
                target: "Service.run".to_string(),
                scenario: "locked_keep".to_string(),
                recorded_at: "2026-11-28T00:00:00Z".to_string(),
                mode: "recorded".to_string(),
                expected: serde_json::json!({"outcome": "return", "value": "c"}),
                status: Some("pruned".to_string()),
                ..Default::default()
            },
            StagingEntry {
                target: "Service.run".to_string(),
                scenario: "manual_keep".to_string(),
                recorded_at: "2026-11-28T00:00:00Z".to_string(),
                mode: "recorded".to_string(),
                expected: serde_json::json!({"outcome": "return", "value": "d"}),
                status: Some("pruned".to_string()),
                ..Default::default()
            },
        ];
        StagingManager::write_staging(&staging_path, &entries).unwrap();

        let (merged, pruned) = StagingManager::merge_verified_staging_with_report(&staging_path).unwrap();
        assert_eq!(merged, 1);
        assert_eq!(pruned, 1);

        let final_doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&main_path).unwrap()).unwrap();
        let scenarios = final_doc["targets"][0]["scenarios"].as_array().unwrap();
        let names: Vec<&str> = scenarios
            .iter()
            .filter_map(|s| s["name"].as_str())
            .collect();
        assert_eq!(names, vec!["keep_me", "locked_keep", "manual_keep"]);
        assert_eq!(scenarios[0]["locked"], true);
        assert_eq!(scenarios[0]["expected"]["value"], "A");

        let fixtures = final_doc["fixtures"].as_object().unwrap();
        assert!(fixtures.contains_key("mock_used"));
        assert!(!fixtures.contains_key("mock_orphan"));
    }

    #[test]
    fn test_unrecordable_and_skip_staging_workflow() {
        let tmp = tempfile::tempdir().unwrap();
        let main_path = tmp.path().join("broken.clinch.json");
        let staging_path = tmp.path().join("broken.clinch.staging.json");

        let main_doc = serde_json::json!({
            "schema_version": "1.0",
            "source": {"file": "broken.ts", "content_hash": "sha256:1", "analyzer": "test", "dependencies": {}},
            "fixtures": {},
            "targets": [{
                "id": "Broken.run",
                "kind": "method",
                "signature": {"constructor_args": [], "parameters": [], "return_type": "string"},
                "detected_side_effects": [],
                "scenarios": [
                    {
                        "name": "s_unrecordable",
                        "mode": "symbolic_contract",
                        "locked": false,
                        "inputs": {},
                        "expected": {"outcome": "return", "value": "ok"}
                    },
                    {
                        "name": "s_never_staged",
                        "mode": "symbolic_contract",
                        "locked": false,
                        "inputs": {},
                        "expected": {"outcome": "return", "value": "ok"}
                    },
                    {
                        "name": "s_locked",
                        "mode": "symbolic_contract",
                        "locked": true,
                        "inputs": {},
                        "expected": {"outcome": "return", "value": "ok"}
                    }
                ]
            }]
        });
        fs::write(&main_path, serde_json::to_string_pretty(&main_doc).unwrap()).unwrap();

        let entries = vec![StagingEntry {
            target: "Broken.run".to_string(),
            scenario: "s_unrecordable".to_string(),
            recorded_at: "2026-12-03T00:00:00Z".to_string(),
            mode: "unrecordable".to_string(),
            expected: serde_json::json!({"outcome": "no_crash"}),
            status: Some("unrecordable".to_string()),
            skip_reason: Some("load_error: TS2307".to_string()),
            ..Default::default()
        }];
        StagingManager::write_staging(&staging_path, &entries).unwrap();

        let (merged, pruned, skipped) =
            StagingManager::merge_verified_staging_with_options(&staging_path, true).unwrap();
        assert_eq!((merged, pruned, skipped), (0, 0, 1));

        let marked = StagingManager::mark_unrecorded_scenarios_skipped(tmp.path(), None).unwrap();
        assert_eq!(marked, 1);

        let final_doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&main_path).unwrap()).unwrap();
        let scs = final_doc["targets"][0]["scenarios"].as_array().unwrap();
        assert_eq!(scs[0]["skipped"], true);
        assert_eq!(scs[0]["skip_reason"], "load_error: TS2307");
        assert_eq!(scs[0]["mode"], "symbolic_contract");
        assert_eq!(scs[1]["skipped"], true);
        assert_eq!(scs[1]["skip_reason"], "unrecorded_in_sandbox");
        assert!(scs[2].get("skipped").is_none());
    }
}
