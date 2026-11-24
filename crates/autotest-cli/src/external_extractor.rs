use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use autotest_core::{ScenarioDocument, SourceMetadata, TargetDefinition};
use autotest_proto::{
    ExtractorRequestParams, ExtractorResponsePayload, JsonRpcRequest, JsonRpcResponse, RequestId,
};
use serde_json::{Map, Value};

pub struct ExternalExtractorClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    analyzer_label: String,
}

impl Drop for ExternalExtractorClient {
    fn drop(&mut self) {
        // Closing child stdin signals EOF cleanly to stdio JSON-RPC workers
        let _ = self.stdin.flush();
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl ExternalExtractorClient {
    pub fn resolve_worker_command(spec: &str, project_dir: &Path) -> Option<(String, Vec<String>)> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(cmd_rest) = trimmed.strip_prefix("external:") {
            let parts: Vec<String> = cmd_rest.split_whitespace().map(|s| s.to_string()).collect();
            if parts.is_empty() {
                return None;
            }
            return Some((parts[0].clone(), parts[1..].to_vec()));
        }

        let (runtime, worker_rel, bin_name) = match trimmed {
            "rpc:ts-extractor" | "node:ts-compiler-api" | "ts-extractor" => (
                "node",
                "ts-extractor/bin/ts-extractor",
                "ts-extractor",
            ),
            "rpc:phpstan-extractor" | "php:phpstan" | "phpstan-extractor" => (
                "php",
                "phpstan-extractor/bin/phpstan-extractor",
                "phpstan-extractor",
            ),
            _ => return None,
        };

        if let Some(script_path) = find_extractor_script(worker_rel, project_dir) {
            return Some((
                runtime.to_string(),
                vec![script_path.to_string_lossy().to_string()],
            ));
        }

        // Fall back to direct PATH executable if available
        Some((bin_name.to_string(), Vec::new()))
    }

    pub fn spawn(spec: &str, project_dir: &Path) -> anyhow::Result<Self> {
        let (prog, args) = Self::resolve_worker_command(spec, project_dir)
            .ok_or_else(|| anyhow::anyhow!("Unrecognized external extractor spec: {}", spec))?;

        if !args.is_empty() && !Path::new(&args[0]).exists() {
            anyhow::bail!("External extractor script not found: {}", args[0]);
        }

        let mut child = Command::new(&prog)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| anyhow::anyhow!("Failed to spawn extractor '{}': {}", spec, e))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("Failed to open stdin for extractor {}", spec))?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| anyhow::anyhow!("Failed to open stdout for extractor {}", spec))?,
        );

        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
            analyzer_label: spec.to_string(),
        };
        client.ping()?;
        Ok(client)
    }

    pub fn ping(&mut self) -> anyhow::Result<()> {
        let id = self.next_id;
        self.next_id += 1;
        let req = JsonRpcRequest::new(RequestId::Number(id), "ping", serde_json::json!({}));
        let line = serde_json::to_string(&req)?;
        writeln!(self.stdin, "{}", line)?;
        self.stdin.flush()?;

        let mut resp_line = String::new();
        self.stdout.read_line(&mut resp_line)?;
        if resp_line.trim().is_empty() {
            anyhow::bail!("Extractor worker '{}' closed stdout on ping", self.analyzer_label);
        }
        let resp: JsonRpcResponse<Value> = serde_json::from_str(&resp_line)?;
        if let Some(err) = resp.error {
            anyhow::bail!("Extractor ping error {}: {}", err.code, err.message);
        }
        let status = resp
            .result
            .as_ref()
            .and_then(|v| v.get("status"))
            .and_then(|s| s.as_str())
            .unwrap_or("");
        if status != "pong" {
            anyhow::bail!("Unexpected ping status from '{}': {}", self.analyzer_label, status);
        }
        Ok(())
    }

    pub fn extract_file(&mut self, file_path: &str, source_content: &str) -> anyhow::Result<ScenarioDocument> {
        let id = self.next_id;
        self.next_id += 1;
        let req = JsonRpcRequest::new(
            RequestId::Number(id),
            "extract_file",
            ExtractorRequestParams {
                file_path: file_path.to_string(),
                source_content: source_content.to_string(),
                options: serde_json::json!({}),
            },
        );
        let line = serde_json::to_string(&req)?;
        writeln!(self.stdin, "{}", line)?;
        self.stdin.flush()?;

        let mut resp_line = String::new();
        self.stdout.read_line(&mut resp_line)?;
        if resp_line.trim().is_empty() {
            anyhow::bail!("Extractor worker '{}' returned empty response", self.analyzer_label);
        }
        let resp: JsonRpcResponse<ExtractorResponsePayload> = serde_json::from_str(&resp_line)?;
        if let Some(err) = resp.error {
            anyhow::bail!("Extractor RPC error {}: {}", err.code, err.message);
        }
        let payload = resp
            .result
            .ok_or_else(|| anyhow::anyhow!("Missing result in extract_file response"))?;

        let mut targets = Vec::with_capacity(payload.targets.len());
        for raw_t in payload.targets {
            let normalized = normalize_target_json(raw_t);
            let td: TargetDefinition = serde_json::from_value(normalized)?;
            targets.push(td);
        }

        Ok(ScenarioDocument {
            schema: Some("https://autotest.dev/schema/scenario.v1.schema.json".to_string()),
            schema_version: "1.0".to_string(),
            source: SourceMetadata {
                file: if payload.file.is_empty() {
                    file_path.to_string()
                } else {
                    payload.file
                },
                content_hash: payload.impl_hash,
                analyzer: format!("rpc:{}", self.analyzer_label),
                dependencies: payload.dependencies,
            },
            fixtures: Default::default(),
            targets,
        })
    }
}

fn find_extractor_script(worker_rel: &str, project_dir: &Path) -> Option<PathBuf> {
    if let Ok(env_dir) = std::env::var("AUTOTEST_EXTRACTORS_DIR") {
        let p = Path::new(&env_dir).join(worker_rel);
        if p.is_file() {
            return Some(p);
        }
    }

    let direct = project_dir.join("adapters/extractors").join(worker_rel);
    if direct.is_file() {
        return Some(direct);
    }

    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent().map(|p| p.to_path_buf());
        for _ in 0..6 {
            let Some(dir) = cur else { break };
            let cand = dir.join("adapters/extractors").join(worker_rel);
            if cand.is_file() {
                return Some(cand);
            }
            cur = dir.parent().map(|p| p.to_path_buf());
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        let mut cur = Some(cwd);
        for _ in 0..6 {
            let Some(dir) = cur else { break };
            let cand = dir.join("adapters/extractors").join(worker_rel);
            if cand.is_file() {
                return Some(cand);
            }
            cur = dir.parent().map(|p| p.to_path_buf());
        }
    }

    let manifest_cand = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../adapters/extractors")
        .join(worker_rel);
    if manifest_cand.is_file() {
        return Some(manifest_cand);
    }

    None
}

fn normalize_param_list(arr: &mut [Value]) {
    for item in arr.iter_mut() {
        if let Value::Object(map) = item {
            if !map.contains_key("type") {
                if let Some(pt) = map.remove("param_type") {
                    map.insert("type".to_string(), pt);
                } else {
                    map.insert("type".to_string(), Value::String("any".to_string()));
                }
            }
        }
    }
}

fn normalize_target_json(mut val: Value) -> Value {
    if let Value::Object(ref mut map) = val {
        if let Some(Value::Object(sig)) = map.get_mut("signature") {
            if let Some(Value::Array(arr)) = sig.get_mut("constructor_args") {
                normalize_param_list(arr);
            }
            if let Some(Value::Array(arr)) = sig.get_mut("parameters") {
                normalize_param_list(arr);
            }
            if let Some(Value::Array(factories)) = sig.get_mut("static_factories") {
                for f in factories.iter_mut() {
                    if let Value::Object(fmap) = f {
                        if let Some(Value::Array(arr)) = fmap.get_mut("parameters") {
                            normalize_param_list(arr);
                        }
                    }
                }
            }
        }
        if let Some(Value::Array(effs)) = map.get_mut("detected_side_effects") {
            for eff in effs.iter_mut() {
                if let Value::Object(emap) = eff {
                    if !emap.contains_key("type") {
                        if let Some(et) = emap.remove("effect_type") {
                            emap.insert("type".to_string(), et);
                        } else {
                            emap.insert("type".to_string(), Value::String("service_call".to_string()));
                        }
                    }
                }
            }
        }
        if !map.contains_key("scenarios") {
            map.insert("scenarios".to_string(), Value::Array(Vec::new()));
        }
        if !map.contains_key("signature") {
            map.insert("signature".to_string(), Value::Object(Map::new()));
        }
    }
    val
}
