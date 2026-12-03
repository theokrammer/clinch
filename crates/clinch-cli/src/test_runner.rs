use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use regex::Regex;

use crate::config::{ClinchConfig, LanguageConfig};
use crate::language_driver::{self, LanguageRegistry};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_temp_tag() -> String {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{}", std::process::id(), seq)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhpDriverChoice {
    Auto,
    Pcov,
    Xdebug,
}

impl PhpDriverChoice {
    pub fn from_str_checked(raw: &str) -> anyhow::Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "pcov" => Ok(Self::Pcov),
            "xdebug" => Ok(Self::Xdebug),
            other => anyhow::bail!(
                "Invalid --php-driver '{}': expected one of 'auto', 'pcov', or 'xdebug'",
                other
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TestOptions {
    pub coverage: bool,
    pub native: bool,
    pub native_dir: PathBuf,
    pub lang: Option<String>,
    pub php_driver: PhpDriverChoice,
    pub branch_coverage: bool,
    pub file: Option<String>,
    pub index: Option<usize>,
    pub project_coverage_scope: bool,
    pub process_isolation: bool,
}

impl Default for TestOptions {
    fn default() -> Self {
        Self {
            coverage: true,
            native: false,
            native_dir: PathBuf::from("tests/generated"),
            lang: None,
            php_driver: PhpDriverChoice::Auto,
            branch_coverage: false,
            file: None,
            index: None,
            project_coverage_scope: false,
            process_isolation: false,
        }
    }
}

/// Converts a simple module glob/prefix pattern (supporting `*` wildcards) into a JS regex string.
pub(crate) fn module_pattern_to_regex(pat: &str) -> String {
    let mut out = String::from("^");
    for ch in pat.trim().chars() {
        match ch {
            '*' => out.push_str(".*"),
            '.' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('$');
    out
}

/// Resolves the path to the Jest-safe CJS recursive module stub (`module-stub.cjs`).
pub(crate) fn resolve_js_module_stub_path(dir: &Path) -> anyhow::Result<PathBuf> {
    let vendored_stub = dir.join("tests/_clinch/js/module-stub.cjs");
    if vendored_stub.is_file() {
        return Ok(vendored_stub.canonicalize().unwrap_or(vendored_stub));
    }
    let hydrator = crate::prepare_embedded_js_hydrator()?;
    let stub = hydrator
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("module-stub.cjs");
    Ok(stub.canonicalize().unwrap_or(stub))
}

/// Counts `(in_process_scenarios, isolated_scenarios)` across PHP scenario documents.
pub(crate) fn php_scenarios_isolation_counts(
    dir: &Path,
    config: &ClinchConfig,
    file_filter: Option<&str>,
    scoped_files: Option<&[PathBuf]>,
) -> (usize, usize) {
    let scenario_dir = dir.join(&config.project.scenario_dir);
    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(ff) = file_filter {
        let p = Path::new(ff);
        let cands = [
            p.to_path_buf(),
            dir.join(ff.trim_start_matches('/')),
            scenario_dir.join(ff.trim_start_matches('/')),
        ];
        if let Some(found) = cands.into_iter().find(|c| c.is_file()) {
            files.push(found);
        }
    } else if let Some(scoped) = scoped_files {
        files.extend(scoped.iter().filter(|p| p.is_file()).cloned());
    } else if scenario_dir.is_dir() {
        for entry in walkdir::WalkDir::new(&scenario_dir)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let p = entry.path();
            if p.is_file() {
                let name = entry.file_name().to_string_lossy();
                if name.ends_with(".clinch.json") && !name.contains(".staging.") {
                    files.push(p.to_path_buf());
                }
            }
        }
    }

    let mut in_process = 0usize;
    let mut isolated = 0usize;
    for p in files {
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let Ok(doc) = serde_json::from_str::<clinch_core::ScenarioDocument>(&raw) else {
            continue;
        };
        let src_lower = doc.source.file.to_ascii_lowercase();
        if !src_lower.is_empty() && !src_lower.ends_with(".php") {
            continue;
        }
        for target in &doc.targets {
            let count = target.scenarios.len();
            if target.process_isolation {
                isolated += count;
            } else {
                in_process += count;
            }
        }
    }
    (in_process, isolated)
}

#[derive(Debug, Clone)]
pub(crate) enum SuiteTarget {
    Bridge(String),
    Native {
        dir_rel: String,
        files: Vec<String>,
    },
}

struct TempCleanupGuard {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
}

impl TempCleanupGuard {
    fn new() -> Self {
        Self {
            files: Vec::new(),
            dirs: Vec::new(),
        }
    }

    fn track_file(&mut self, path: PathBuf) {
        self.files.push(path);
    }

    fn track_dir(&mut self, path: PathBuf) {
        self.dirs.push(path);
    }
}

impl Drop for TempCleanupGuard {
    fn drop(&mut self) {
        for f in &self.files {
            let _ = fs::remove_file(f);
        }
        for d in &self.dirs {
            let _ = fs::remove_dir_all(d);
        }
    }
}

fn load_effective_config(dir: &Path) -> anyhow::Result<ClinchConfig> {
    if dir.join("clinch.toml").is_file() {
        return ClinchConfig::load_from_dir(dir);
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
        config.languages.retain(|k, cfg| {
            detected_names.contains(&k.as_str())
                || LanguageRegistry::driver_for(k).is_none()
                || !cfg.extensions.is_empty()
        });
    }
    Ok(config)
}

fn canonical_lang_key(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "javascript" | "js" | "ts" | "typescript" => "typescript".to_string(),
        other => other.to_string(),
    }
}

fn collect_native_test_files(
    dir: &Path,
    native_dir: &Path,
    lang_name: &str,
) -> anyhow::Result<Vec<String>> {
    let abs_native = if native_dir.is_absolute() {
        native_dir.to_path_buf()
    } else {
        dir.join(native_dir)
    };
    if !abs_native.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    let is_php = lang_name == "php";
    for entry in walkdir::WalkDir::new(&abs_native)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy();
        let matched = if is_php {
            fname.ends_with("Test.php")
        } else {
            let lower = fname.to_ascii_lowercase();
            (lower.contains(".test.") || lower.contains(".spec."))
                && [
                    ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts",
                ]
                .iter()
                .any(|ext| lower.ends_with(ext))
        };
        if matched {
            let rel = p
                .strip_prefix(dir)
                .unwrap_or(p)
                .to_string_lossy()
                .replace('\\', "/");
            files.push(rel);
        }
    }
    files.sort();
    Ok(files)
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

fn detect_php_extensions() -> (bool, bool) {
    let Ok(out) = Command::new("php").arg("-m").output() else {
        return (false, false);
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut has_pcov = false;
    let mut has_xdebug = false;
    for line in stdout.lines() {
        let trimmed = line.trim().to_ascii_lowercase();
        if trimmed == "pcov" {
            has_pcov = true;
        } else if trimmed == "xdebug" {
            has_xdebug = true;
        }
    }
    (has_pcov, has_xdebug)
}

fn normalize_abs_join(abs_dir: &Path, raw: &str) -> PathBuf {
    let cleaned = raw.trim();
    let p = Path::new(cleaned);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        abs_dir.join(p)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        abs_dir.to_path_buf()
    } else {
        out
    }
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct XmlPathEntry {
    is_file: bool,
    suffix: Option<String>,
    abs_path: String,
}

fn extract_xml_section(xml: &str, open_tag: &str, close_tag: &str) -> Option<String> {
    let re = Regex::new(&format!(r"(?s)<{}\b[^>]*>(.*?)</{}>", open_tag, close_tag)).ok()?;
    re.captures(xml).map(|c| c[1].to_string())
}

fn extract_xml_path_entries(section_xml: &str, abs_dir: &Path) -> Vec<XmlPathEntry> {
    let mut entries = Vec::new();
    let dir_re =
        Regex::new(r#"(?s)<directory\b([^>]*)>(.*?)</directory>"#).expect("valid dir regex");
    let suffix_re = Regex::new(r#"suffix\s*=\s*["']([^"']*)["']"#).expect("valid suffix regex");
    let file_re = Regex::new(r#"(?s)<file\b[^>]*>(.*?)</file>"#).expect("valid file regex");

    for cap in dir_re.captures_iter(section_xml) {
        let attrs = &cap[1];
        let raw_path = cap[2].trim();
        if raw_path.is_empty() {
            continue;
        }
        let suffix = suffix_re.captures(attrs).map(|s| s[1].to_string());
        let abs = normalize_abs_join(abs_dir, raw_path);
        entries.push(XmlPathEntry {
            is_file: false,
            suffix,
            abs_path: abs.to_string_lossy().to_string(),
        });
    }
    for cap in file_re.captures_iter(section_xml) {
        let raw_path = cap[1].trim();
        if raw_path.is_empty() {
            continue;
        }
        let abs = normalize_abs_join(abs_dir, raw_path);
        entries.push(XmlPathEntry {
            is_file: true,
            suffix: None,
            abs_path: abs.to_string_lossy().to_string(),
        });
    }
    entries
}

pub(crate) fn build_ephemeral_phpunit_xml(
    dir: &Path,
    lang_cfg: &LanguageConfig,
    phpunit_major: Option<u32>,
    target: &SuiteTarget,
) -> anyhow::Result<String> {
    let abs_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let existing_xml = ["phpunit.xml", "phpunit.xml.dist"]
        .iter()
        .map(|name| abs_dir.join(name))
        .find(|p| p.is_file())
        .and_then(|p| fs::read_to_string(p).ok());

    let mut bootstrap_attr: Option<String> = None;
    let mut php_block: Option<String> = None;
    let mut includes: Vec<XmlPathEntry> = Vec::new();
    let mut excludes: Vec<XmlPathEntry> = Vec::new();

    if let Some(ref xml) = existing_xml {
        if let Ok(re) = Regex::new(r#"(?s)<phpunit\b[^>]*\bbootstrap\s*=\s*["']([^"']+)["']"#) {
            if let Some(cap) = re.captures(xml) {
                let raw_bs = cap[1].trim();
                if !raw_bs.is_empty() {
                    let abs_bs = normalize_abs_join(&abs_dir, raw_bs);
                    bootstrap_attr = Some(abs_bs.to_string_lossy().to_string());
                }
            }
        }
        if let Ok(re) = Regex::new(r"(?s)<php\b[^>]*>.*?</php>") {
            if let Some(m) = re.find(xml) {
                php_block = Some(m.as_str().to_string());
            }
        }
        let cov_container = extract_xml_section(xml, "source", "source")
            .or_else(|| extract_xml_section(xml, "coverage", "coverage"))
            .or_else(|| {
                extract_xml_section(xml, "filter", "filter")
                    .and_then(|f| extract_xml_section(&f, "whitelist", "whitelist"))
            });
        if let Some(container) = cov_container {
            if let Some(inc) = extract_xml_section(&container, "include", "include") {
                includes = extract_xml_path_entries(&inc, &abs_dir);
            }
            if let Some(exc) = extract_xml_section(&container, "exclude", "exclude") {
                excludes = extract_xml_path_entries(&exc, &abs_dir);
            }
        }
    }

    if bootstrap_attr.is_none() {
        let vendor_autoload = abs_dir.join("vendor/autoload.php");
        if vendor_autoload.is_file() {
            bootstrap_attr = Some(vendor_autoload.to_string_lossy().to_string());
        }
    }

    if includes.is_empty() {
        for root in &lang_cfg.source_roots {
            let abs = normalize_abs_join(&abs_dir, root);
            if abs.exists() {
                includes.push(XmlPathEntry {
                    is_file: false,
                    suffix: Some(".php".to_string()),
                    abs_path: abs.to_string_lossy().to_string(),
                });
            }
        }
        for ex in &lang_cfg.exclude_paths {
            let abs = normalize_abs_join(&abs_dir, ex);
            excludes.push(XmlPathEntry {
                is_file: false,
                suffix: None,
                abs_path: abs.to_string_lossy().to_string(),
            });
        }
        for std_ex in ["vendor", "tests", "Tests", "test"] {
            let cand = abs_dir.join(std_ex);
            if cand.is_dir() {
                excludes.push(XmlPathEntry {
                    is_file: false,
                    suffix: None,
                    abs_path: cand.to_string_lossy().to_string(),
                });
            }
        }
    }

    let mut push_exclude_if_new = |is_file: bool, rel_or_abs: &str| {
        let abs = normalize_abs_join(&abs_dir, rel_or_abs);
        if !abs.exists() {
            return;
        }
        let abs_str = abs.to_string_lossy().to_string();
        if !excludes.iter().any(|e| e.abs_path == abs_str) {
            excludes.push(XmlPathEntry {
                is_file,
                suffix: None,
                abs_path: abs_str,
            });
        }
    };

    push_exclude_if_new(false, "tests/_clinch");
    push_exclude_if_new(false, "tests/scenarios");
    match target {
        SuiteTarget::Bridge(bridge_rel) => {
            push_exclude_if_new(true, bridge_rel);
        }
        SuiteTarget::Native { dir_rel, .. } => {
            push_exclude_if_new(false, dir_rel);
        }
    }

    let is_legacy = phpunit_major.map(|m| m < 10).unwrap_or(false);
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<phpunit colors=\"true\"");
    if let Some(ref bs) = bootstrap_attr {
        out.push_str(&format!(" bootstrap=\"{}\"", xml_escape(bs)));
    }
    if is_legacy {
        out.push_str(" beStrictAboutCoversAnnotation=\"false\"");
    } else {
        out.push_str(" beStrictAboutCoverageMetadata=\"false\" requireCoverageMetadata=\"false\"");
    }
    out.push_str(">\n");

    if let Some(ref php_sec) = php_block {
        out.push_str("    ");
        out.push_str(php_sec);
        out.push('\n');
    }

    out.push_str("    <testsuites>\n        <testsuite name=\"Clinch\">\n");
    match target {
        SuiteTarget::Bridge(bridge_rel) => {
            let abs_bridge = normalize_abs_join(&abs_dir, bridge_rel);
            out.push_str(&format!(
                "            <file>{}</file>\n",
                xml_escape(&abs_bridge.to_string_lossy())
            ));
        }
        SuiteTarget::Native { dir_rel, .. } => {
            let abs_native = normalize_abs_join(&abs_dir, dir_rel);
            out.push_str(&format!(
                "            <directory suffix=\"Test.php\">{}</directory>\n",
                xml_escape(&abs_native.to_string_lossy())
            ));
        }
    }
    out.push_str("        </testsuite>\n    </testsuites>\n");

    let render_entries = |buf: &mut String, list: &[XmlPathEntry]| {
        for item in list {
            if item.is_file {
                buf.push_str(&format!(
                    "                <file>{}</file>\n",
                    xml_escape(&item.abs_path)
                ));
            } else if let Some(ref suf) = item.suffix {
                buf.push_str(&format!(
                    "                <directory suffix=\"{}\">{}</directory>\n",
                    xml_escape(suf),
                    xml_escape(&item.abs_path)
                ));
            } else {
                buf.push_str(&format!(
                    "                <directory>{}</directory>\n",
                    xml_escape(&item.abs_path)
                ));
            }
        }
    };

    if is_legacy {
        out.push_str("    <coverage processUncoveredFiles=\"true\">\n");
    } else {
        out.push_str("    <source>\n");
    }
    if !includes.is_empty() {
        out.push_str("        <include>\n");
        render_entries(&mut out, &includes);
        out.push_str("        </include>\n");
    }
    if !excludes.is_empty() {
        out.push_str("        <exclude>\n");
        render_entries(&mut out, &excludes);
        out.push_str("        </exclude>\n");
    }
    if is_legacy {
        out.push_str("    </coverage>\n");
    } else {
        out.push_str("    </source>\n");
    }
    out.push_str("</phpunit>\n");
    Ok(out)
}

fn exec_phpunit_streaming(
    base_php_args: &[String],
    dir: &Path,
    cmd_envs: &[(&str, &str)],
    add_process_isolation: bool,
) -> anyhow::Result<(i32, bool)> {
    let mut args = base_php_args.to_vec();
    if add_process_isolation && !args.iter().any(|a| a == "--process-isolation") {
        args.push("--process-isolation".to_string());
    }
    let mut cmd = Command::new("php");
    cmd.args(&args)
        .current_dir(dir)
        .envs(cmd_envs.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let t_out = thread::spawn(move || -> Vec<u8> {
        let mut all = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let mut buf = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let _ = std::io::stdout().write_all(&buf[..n]);
                let _ = std::io::stdout().flush();
                all.extend_from_slice(&buf[..n]);
            }
        }
        all
    });
    let t_err = thread::spawn(move || -> Vec<u8> {
        let mut all = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let mut buf = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let _ = std::io::stderr().write_all(&buf[..n]);
                let _ = std::io::stderr().flush();
                all.extend_from_slice(&buf[..n]);
            }
        }
        all
    });

    let status = child.wait()?;
    let out_bytes = t_out.join().unwrap_or_default();
    let err_bytes = t_err.join().unwrap_or_default();
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out_bytes),
        String::from_utf8_lossy(&err_bytes)
    );
    let saw_premature = combined.contains("Premature end of PHP process");
    Ok((status.code().unwrap_or(1), saw_premature))
}

fn run_php_tests(
    dir: &Path,
    config: &ClinchConfig,
    lang_cfg: &LanguageConfig,
    opts: &TestOptions,
    target: &SuiteTarget,
    extra_envs: &[(&str, &str)],
    guard: &mut TempCleanupGuard,
) -> anyhow::Result<i32> {
    let local_phpunit = dir.join("vendor/bin/phpunit");
    let phpunit_bin = if local_phpunit.is_file() {
        local_phpunit.to_string_lossy().to_string()
    } else if command_in_path("phpunit") {
        "phpunit".to_string()
    } else {
        anyhow::bail!(
            "PHPUnit binary not found (expected {} or `phpunit` in PATH).",
            local_phpunit.display()
        );
    };

    let (has_pcov, has_xdebug) = detect_php_extensions();
    let effective_driver = if !opts.coverage {
        None
    } else if opts.branch_coverage || opts.php_driver == PhpDriverChoice::Xdebug {
        if !has_xdebug {
            anyhow::bail!(
                "Xdebug PHP extension is required for {}, but `php -m` did not report xdebug.",
                if opts.branch_coverage {
                    "--branch-coverage"
                } else {
                    "--php-driver xdebug"
                }
            );
        }
        Some(PhpDriverChoice::Xdebug)
    } else if opts.php_driver == PhpDriverChoice::Pcov {
        if !has_pcov {
            anyhow::bail!(
                "PCOV PHP extension is required for --php-driver pcov, but `php -m` did not report pcov."
            );
        }
        Some(PhpDriverChoice::Pcov)
    } else if has_pcov {
        Some(PhpDriverChoice::Pcov)
    } else if has_xdebug {
        Some(PhpDriverChoice::Xdebug)
    } else {
        eprintln!(
            "[clinch test] Warning: neither pcov nor xdebug PHP extension is installed; running PHPUnit without coverage. Install pcov/xdebug or pass --no-coverage."
        );
        None
    };

    let phpunit_major = language_driver::detect_phpunit_major(dir);
    let xml = build_ephemeral_phpunit_xml(dir, lang_cfg, phpunit_major, target)?;
    let xml_path = std::env::temp_dir().join(format!("clinch.phpunit.{}.xml", next_temp_tag()));
    fs::write(&xml_path, xml)?;
    guard.track_file(xml_path.clone());

    let mut php_args: Vec<String> = Vec::new();
    let mut cmd_envs: Vec<(&str, &str)> = extra_envs.to_vec();
    match effective_driver {
        Some(PhpDriverChoice::Pcov) => {
            php_args.extend([
                "-d".to_string(),
                "pcov.enabled=1".to_string(),
                "-d".to_string(),
                "xdebug.mode=off".to_string(),
            ]);
        }
        Some(PhpDriverChoice::Xdebug) => {
            php_args.extend(["-d".to_string(), "pcov.enabled=0".to_string()]);
            cmd_envs.push(("XDEBUG_MODE", "coverage"));
        }
        _ => {}
    }
    php_args.push(phpunit_bin);
    php_args.push("-c".to_string());
    php_args.push(xml_path.to_string_lossy().to_string());
    php_args.push("--do-not-cache-result".to_string());
    if let Some(drv) = effective_driver {
        php_args.push("--coverage-text".to_string());
        if opts.branch_coverage && drv == PhpDriverChoice::Xdebug {
            php_args.push("--path-coverage".to_string());
        }
    }

    let (_in_proc, isolated_count) =
        php_scenarios_isolation_counts(dir, config, opts.file.as_deref(), None);
    let use_process_isolation =
        opts.process_isolation || lang_cfg.process_isolation || isolated_count > 0;
    let (code, saw_premature) =
        exec_phpunit_streaming(&php_args, dir, &cmd_envs, use_process_isolation)?;
    if !use_process_isolation && code != 0 && saw_premature {
        eprintln!(
            "[clinch test] Detected PHP exit()/die() terminating PHPUnit in-process; retrying with --process-isolation..."
        );
        let (retry_code, _) = exec_phpunit_streaming(&php_args, dir, &cmd_envs, true)?;
        return Ok(retry_code);
    }
    Ok(code)
}

fn source_root_globs(source_roots: &[String]) -> Vec<String> {
    let mut globs = Vec::new();
    let roots: Vec<&str> = if source_roots.is_empty() {
        vec!["src"]
    } else {
        source_roots.iter().map(|s| s.as_str()).collect()
    };
    for r in roots {
        let trimmed = r.trim().trim_start_matches("./").trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "." {
            globs.push("**/*.{ts,tsx,js,jsx,mjs,cjs}".to_string());
        } else {
            globs.push(format!("{}/**/*.{{ts,tsx,js,jsx,mjs,cjs}}", trimmed));
        }
    }
    globs
}

fn jest_collect_coverage_from_globs(source_roots: &[String]) -> Vec<String> {
    let mut globs = Vec::new();
    let roots: Vec<&str> = if source_roots.is_empty() {
        vec!["src"]
    } else {
        source_roots.iter().map(|s| s.as_str()).collect()
    };
    for r in roots {
        let trimmed = r.trim().trim_start_matches("./").trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "." {
            globs.push("**/*.{ts,tsx,js,jsx,mjs,cjs}".to_string());
        } else {
            globs.push(format!("{}/**/*.{{ts,tsx,js,jsx,mjs,cjs}}", trimmed));
        }
    }
    globs.push("!**/tests/**".to_string());
    globs.push("!**/test/**".to_string());
    globs.push("!**/__tests__/**".to_string());
    globs.push("!**/*.test.*".to_string());
    globs.push("!**/*.spec.*".to_string());
    globs.push("!**/*.d.ts".to_string());
    globs
}

pub(crate) fn build_vitest_stub_alias_items(
    dir: &Path,
    stub_modules: &[String],
) -> anyhow::Result<Vec<String>> {
    if stub_modules.is_empty() {
        return Ok(Vec::new());
    }
    let stub_path = resolve_js_module_stub_path(dir)?;
    let escaped_stub = serde_json::to_string(&stub_path.to_string_lossy().to_string())?;
    let mut items = Vec::with_capacity(stub_modules.len());
    for pat in stub_modules {
        let re_str = module_pattern_to_regex(pat);
        let escaped_re = serde_json::to_string(&re_str)?;
        items.push(format!(
            "{{ find: new RegExp({}), replacement: {} }}",
            escaped_re, escaped_stub
        ));
    }
    Ok(items)
}

pub(crate) fn build_ephemeral_vitest_config(
    dir: &Path,
    lang_cfg: &LanguageConfig,
    target: &SuiteTarget,
    coverage: bool,
    project_coverage_scope: bool,
    cov_dir: &Path,
) -> anyhow::Result<String> {
    let abs_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let escaped_root = serde_json::to_string(&abs_dir.to_string_lossy().to_string())?;
    let escaped_cov_dir = serde_json::to_string(&cov_dir.to_string_lossy().to_string())?;

    let include_pattern = match target {
        SuiteTarget::Bridge(bridge_rel) => bridge_rel.trim_start_matches("./").to_string(),
        SuiteTarget::Native { dir_rel, .. } => format!(
            "{}/**/*.{{test,spec}}.{{ts,tsx,js,jsx,mjs,cjs,mts,cts}}",
            dir_rel.trim_start_matches("./").trim_end_matches('/')
        ),
    };
    let escaped_include = serde_json::to_string(&include_pattern)?;

    let target_cov_excl = match target {
        SuiteTarget::Bridge(bridge_rel) => bridge_rel.trim_start_matches("./").to_string(),
        SuiteTarget::Native { dir_rel, .. } => {
            format!("{}/**", dir_rel.trim_start_matches("./").trim_end_matches('/'))
        }
    };
    let cov_excludes = vec![
        "tests/_clinch/**".to_string(),
        "tests/scenarios/**".to_string(),
        "**/*.test.*".to_string(),
        "**/*.spec.*".to_string(),
        "**/__tests__/**".to_string(),
        "**/*.d.ts".to_string(),
        target_cov_excl,
    ];
    let escaped_cov_excludes = serde_json::to_string(&cov_excludes)?;
    let default_cov_include = serde_json::to_string(&source_root_globs(&lang_cfg.source_roots))?;
    let (alias_entry, mut array_alias) = crate::build_vitest_alias_entries(dir)?;
    let stub_alias_items = build_vitest_stub_alias_items(dir, &lang_cfg.stub_modules)?;
    for item in &stub_alias_items {
        array_alias.push_str(", ");
        array_alias.push_str(item);
    }

    let existing_candidates = [
        "vitest.config.ts",
        "vitest.config.mts",
        "vitest.config.js",
        "vitest.config.mjs",
        "vite.config.ts",
        "vite.config.mts",
        "vite.config.js",
        "vite.config.mjs",
    ];
    let existing_cfg = existing_candidates
        .iter()
        .map(|name| abs_dir.join(name))
        .find(|p| p.is_file());

    let cov_include_expr = if project_coverage_scope {
        format!(
            "(Array.isArray(baseCov.include) && baseCov.include.length > 0) ? baseCov.include : {default_cov_include}"
        )
    } else {
        default_cov_include.clone()
    };

    let cov_block = if coverage {
        format!(
            r#"{{
        ...(baseCov),
        enabled: true,
        reportOnFailure: true,
        provider: baseCov.provider || "v8",
        reporter: ["text"],
        reportsDirectory: {escaped_cov_dir},
        include: {cov_include_expr},
        exclude: Array.from(new Set([...(Array.isArray(baseCov.exclude) ? baseCov.exclude : []), ...{escaped_cov_excludes}])),
      }}"#
        )
    } else {
        "{ ...baseCov, enabled: false }".to_string()
    };

    let alias_merge_js = if stub_alias_items.is_empty() {
        format!(
            r#"  const mergedAlias = Array.isArray(baseAlias)
    ? [...baseAlias{array_alias}]
    : {{ ...baseAlias, {alias_entry} }};"#
        )
    } else {
        format!(
            r#"  const baseAliasArr = Array.isArray(baseAlias)
    ? baseAlias
    : Object.entries(baseAlias).map(([find, replacement]) => ({{ find, replacement }}));
  const mergedAlias = [...baseAliasArr{array_alias}];"#
        )
    };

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
  const baseCov = baseTest.coverage || {{}};
  const baseResolve = base.resolve || {{}};
  const baseAlias = baseResolve.alias || {{}};
{alias_merge_js}
  const {{ projects: _projects, workspace: _workspace, ...restTest }} = baseTest;
  return {{
    ...base,
    root: {escaped_root},
    resolve: {{ ...baseResolve, alias: mergedAlias }},
    test: {{
      ...restTest,
      typecheck: {{ ...(baseTest.typecheck || {{}}), enabled: false }},
      include: [{escaped_include}],
      coverage: {cov_block},
    }},
  }};
}};
"#
        )
    } else {
        let no_cfg_cov = if coverage {
            format!(
                r#"{{
      enabled: true,
      reportOnFailure: true,
      provider: "v8",
      reporter: ["text"],
      reportsDirectory: {escaped_cov_dir},
      include: {default_cov_include},
      exclude: {escaped_cov_excludes},
    }}"#
            )
        } else {
            "{ enabled: false }".to_string()
        };
        let no_cfg_alias = if stub_alias_items.is_empty() {
            format!("{{ {alias_entry} }}")
        } else {
            format!("[ {} ]", array_alias.trim_start_matches(", "))
        };
        format!(
            r#"export default {{
  root: {escaped_root},
  resolve: {{ alias: {no_cfg_alias} }},
  test: {{
    include: [{escaped_include}],
    coverage: {no_cfg_cov},
  }},
}};
"#
        )
    };
    Ok(content)
}

fn run_vitest_tests(
    dir: &Path,
    lang_cfg: &LanguageConfig,
    opts: &TestOptions,
    target: &SuiteTarget,
    extra_envs: &[(&str, &str)],
    guard: &mut TempCleanupGuard,
) -> anyhow::Result<i32> {
    let local_vitest = dir.join("node_modules/.bin/vitest");
    let vitest_bin = if local_vitest.is_file() {
        local_vitest.to_string_lossy().to_string()
    } else if command_in_path("vitest") {
        "vitest".to_string()
    } else {
        anyhow::bail!(
            "Vitest binary not found (expected {} or `vitest` in PATH).",
            local_vitest.display()
        );
    };

    let tag = next_temp_tag();
    let cov_dir = std::env::temp_dir().join(format!("clinch-vitest-test-cov-{}", tag));
    if opts.coverage {
        fs::create_dir_all(&cov_dir)?;
        guard.track_dir(cov_dir.clone());
    }

    let cfg_content = build_ephemeral_vitest_config(
        dir,
        lang_cfg,
        target,
        opts.coverage,
        opts.project_coverage_scope,
        &cov_dir,
    )?;
    let cfg_path = std::env::temp_dir().join(format!("clinch.vitest.test.{}.config.mjs", tag));
    fs::write(&cfg_path, cfg_content)?;
    guard.track_file(cfg_path.clone());

    let abs_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let abs_dir_str = abs_dir.to_string_lossy().to_string();
    let cfg_str = cfg_path.to_string_lossy().to_string();

    let status = Command::new(&vitest_bin)
        .args(["run", "--root", &abs_dir_str, "--config", &cfg_str])
        .current_dir(dir)
        .envs(extra_envs.iter().copied())
        .status()?;
    Ok(status.code().unwrap_or(1))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JestUserConfig {
    CommonJs(PathBuf),
    Esm(PathBuf),
    PackageJson(PathBuf),
    TypeScript(PathBuf),
    None,
}

pub(crate) fn detect_jest_user_config(abs_dir: &Path) -> JestUserConfig {
    for name in ["jest.config.js", "jest.config.cjs"] {
        let p = abs_dir.join(name);
        if p.is_file() {
            return JestUserConfig::CommonJs(p);
        }
    }
    let mjs = abs_dir.join("jest.config.mjs");
    if mjs.is_file() {
        return JestUserConfig::Esm(mjs);
    }
    let ts = abs_dir.join("jest.config.ts");
    if ts.is_file() {
        return JestUserConfig::TypeScript(ts);
    }
    let pkg = abs_dir.join("package.json");
    if pkg.is_file() {
        if let Ok(raw) = fs::read_to_string(&pkg) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                if v.get("jest").is_some() {
                    return JestUserConfig::PackageJson(pkg);
                }
            }
        }
    }
    JestUserConfig::None
}

fn jest_target_match_glob(target: &SuiteTarget) -> String {
    match target {
        SuiteTarget::Bridge(bridge_rel) => {
            format!("<rootDir>/{}", bridge_rel.trim_start_matches("./").trim_start_matches('/'))
        }
        SuiteTarget::Native { dir_rel, .. } => format!(
            "<rootDir>/{}/**/*.(test|spec).(ts|tsx|js|jsx|mjs|cjs)",
            dir_rel.trim_start_matches("./").trim_matches('/')
        ),
    }
}

pub(crate) fn build_ephemeral_jest_config(
    dir: &Path,
    lang_cfg: &LanguageConfig,
    target: &SuiteTarget,
    coverage: bool,
    project_coverage_scope: bool,
    cov_dir: &Path,
    user_cfg: &JestUserConfig,
) -> anyhow::Result<String> {
    let abs_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let escaped_root = serde_json::to_string(&abs_dir.to_string_lossy().to_string())?;
    let escaped_cov_dir = serde_json::to_string(&cov_dir.to_string_lossy().to_string())?;
    let escaped_match = serde_json::to_string(&jest_target_match_glob(target))?;
    let escaped_cov_from =
        serde_json::to_string(&jest_collect_coverage_from_globs(&lang_cfg.source_roots))?;

    let target_ignore_pat = match target {
        SuiteTarget::Bridge(bridge_rel) => {
            format!("<rootDir>/{}", bridge_rel.trim_start_matches("./").trim_start_matches('/'))
        }
        SuiteTarget::Native { dir_rel, .. } => {
            format!("<rootDir>/{}/", dir_rel.trim_start_matches("./").trim_matches('/'))
        }
    };
    let escaped_cov_ignores = serde_json::to_string(&vec![
        "/node_modules/".to_string(),
        "<rootDir>/tests/_clinch/".to_string(),
        "<rootDir>/tests/scenarios/".to_string(),
        target_ignore_pat,
    ])?;

    let alias_line = if let Some(hydrator_path) = crate::resolve_js_hydrator_alias_path(dir)? {
        let escaped_hyd = serde_json::to_string(&hydrator_path.to_string_lossy().to_string())?;
        format!(r#"    "^@clinch/jest$": {escaped_hyd},"#)
    } else {
        String::new()
    };

    let mut stub_mapper_map = serde_json::Map::new();
    if !lang_cfg.stub_modules.is_empty() {
        let stub_path = resolve_js_module_stub_path(dir)?;
        let stub_str = stub_path.to_string_lossy().to_string();
        for pat in &lang_cfg.stub_modules {
            stub_mapper_map.insert(
                module_pattern_to_regex(pat),
                serde_json::Value::String(stub_str.clone()),
            );
        }
    }
    let escaped_stub_mapper = serde_json::to_string(&serde_json::Value::Object(stub_mapper_map))?;

    let load_user_cfg_js = match user_cfg {
        JestUserConfig::CommonJs(p) => {
            let escaped = serde_json::to_string(&p.to_string_lossy().to_string())?;
            format!(
                r#"  let raw = require({escaped});
  let base = typeof raw === "function" ? await raw() : (raw || {{}});"#
            )
        }
        JestUserConfig::Esm(p) => {
            let escaped = serde_json::to_string(&p.to_string_lossy().to_string())?;
            format!(
                r#"  const {{ pathToFileURL }} = require("url");
  const mod = await import(pathToFileURL({escaped}).href);
  const raw = mod && mod.default ? mod.default : mod;
  let base = typeof raw === "function" ? await raw() : (raw || {{}});"#
            )
        }
        JestUserConfig::PackageJson(p) => {
            let escaped = serde_json::to_string(&p.to_string_lossy().to_string())?;
            format!(
                r#"  const pkg = require({escaped});
  let base = (pkg && pkg.jest) ? pkg.jest : {{}};"#
            )
        }
        JestUserConfig::TypeScript(_) | JestUserConfig::None => "  let base = {};".to_string(),
    };

    let cov_from_assign = if project_coverage_scope {
        format!(
            r#"  if (!Array.isArray(merged.collectCoverageFrom) || merged.collectCoverageFrom.length === 0) {{
    merged.collectCoverageFrom = {escaped_cov_from};
  }}"#
        )
    } else {
        format!("  merged.collectCoverageFrom = {escaped_cov_from};")
    };

    let coverage_block = if coverage {
        format!(
            r#"  merged.collectCoverage = true;
  merged.coverageReporters = ["text"];
  merged.coverageDirectory = {escaped_cov_dir};
{cov_from_assign}
  const existingCovIgnore = Array.isArray(merged.coveragePathIgnorePatterns) ? merged.coveragePathIgnorePatterns : [];
  merged.coveragePathIgnorePatterns = Array.from(new Set([...existingCovIgnore, ...{escaped_cov_ignores}]));"#
        )
    } else {
        "  merged.collectCoverage = false;".to_string()
    };

    let ts_jest_diag_block = if lang_cfg.jest_diagnostics != Some(true) {
        r#"  if (merged.transform && typeof merged.transform === "object") {
    const updatedTransform = {};
    for (const [pat, entry] of Object.entries(merged.transform)) {
      if (typeof entry === "string" && entry.includes("ts-jest")) {
        updatedTransform[pat] = [entry, { diagnostics: false }];
      } else if (Array.isArray(entry) && typeof entry[0] === "string" && entry[0].includes("ts-jest")) {
        const opts = (entry[1] && typeof entry[1] === "object") ? { ...entry[1] } : {};
        opts.diagnostics = false;
        updatedTransform[pat] = [entry[0], opts];
      } else {
        updatedTransform[pat] = entry;
      }
    }
    merged.transform = updatedTransform;
  }"#
    } else {
        ""
    };

    Ok(format!(
        r#"module.exports = async () => {{
{load_user_cfg_js}
  let merged = {{ ...base }};
  if (Array.isArray(base.projects) && base.projects.length > 0) {{
    const objProjects = base.projects.filter((p) => p && typeof p === "object");
    if (objProjects.length > 0) {{
      const chosen = objProjects.find((p) =>
        p.testEnvironment === "node" ||
        String(p.displayName || "").toLowerCase().includes("node")
      ) || objProjects[0];
      merged = {{ ...base, ...chosen }};
    }}
    delete merged.projects;
  }}
  merged.rootDir = {escaped_root};
  merged.roots = [{escaped_root}];
  merged.testMatch = [{escaped_match}];
  delete merged.testRegex;
  merged.testPathIgnorePatterns = ["/node_modules/"];
  merged.moduleNameMapper = {{
    ...{escaped_stub_mapper},
    ...(merged.moduleNameMapper || {{}}),
{alias_line}
  }};
{ts_jest_diag_block}
{coverage_block}
  return merged;
}};
"#
    ))
}

fn run_jest_tests(
    dir: &Path,
    lang_cfg: &LanguageConfig,
    opts: &TestOptions,
    target: &SuiteTarget,
    extra_envs: &[(&str, &str)],
    guard: &mut TempCleanupGuard,
) -> anyhow::Result<i32> {
    let local_jest = dir.join("node_modules/.bin/jest");
    let jest_bin = if local_jest.is_file() {
        local_jest.to_string_lossy().to_string()
    } else if command_in_path("jest") {
        "jest".to_string()
    } else {
        anyhow::bail!(
            "Jest binary not found (expected {} or `jest` in PATH).",
            local_jest.display()
        );
    };

    let abs_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let user_cfg = detect_jest_user_config(&abs_dir);
    let tag = next_temp_tag();
    let cov_dir = std::env::temp_dir().join(format!("clinch-jest-test-cov-{}", tag));
    if opts.coverage {
        fs::create_dir_all(&cov_dir)?;
        guard.track_dir(cov_dir.clone());
    }

    if let JestUserConfig::TypeScript(ref ts_cfg_path) = user_cfg {
        let mut args = vec![
            "--config".to_string(),
            ts_cfg_path.to_string_lossy().to_string(),
            "--testMatch".to_string(),
            jest_target_match_glob(target),
        ];
        if opts.coverage {
            args.push("--coverage".to_string());
            args.push("--coverageReporters=text".to_string());
            args.push(format!("--coverageDirectory={}", cov_dir.display()));
            if !opts.project_coverage_scope {
                for g in jest_collect_coverage_from_globs(&lang_cfg.source_roots) {
                    args.push(format!("--collectCoverageFrom={}", g));
                }
            }
        } else {
            args.push("--coverage=false".to_string());
        }
        args.push("--runTestsByPath".to_string());
        match target {
            SuiteTarget::Bridge(bridge_rel) => args.push(bridge_rel.clone()),
            SuiteTarget::Native { files, .. } => args.extend(files.iter().cloned()),
        }
        let status = Command::new(&jest_bin)
            .args(&args)
            .current_dir(dir)
            .envs(extra_envs.iter().copied())
            .status()?;
        return Ok(status.code().unwrap_or(1));
    }

    let cfg_content = build_ephemeral_jest_config(
        dir,
        lang_cfg,
        target,
        opts.coverage,
        opts.project_coverage_scope,
        &cov_dir,
        &user_cfg,
    )?;
    let cfg_path = std::env::temp_dir().join(format!("clinch.jest.test.{}.config.cjs", tag));
    fs::write(&cfg_path, cfg_content)?;
    guard.track_file(cfg_path.clone());

    let cfg_str = cfg_path.to_string_lossy().to_string();
    let status = Command::new(&jest_bin)
        .args(["--config", &cfg_str])
        .current_dir(dir)
        .envs(extra_envs.iter().copied())
        .status()?;
    Ok(status.code().unwrap_or(1))
}

pub(crate) fn build_node_test_args(
    target: &SuiteTarget,
    coverage: bool,
) -> Vec<String> {
    let mut args = vec!["--test".to_string()];
    if coverage {
        args.push("--experimental-test-coverage".to_string());
        args.push("--test-coverage-exclude=tests/**".to_string());
        args.push("--test-coverage-exclude=test/**".to_string());
        args.push("--test-coverage-exclude=node_modules/**".to_string());
        args.push("--test-coverage-exclude=**/tests/_clinch/**".to_string());
        args.push("--test-coverage-exclude=**/adapters/**".to_string());
        match target {
            SuiteTarget::Bridge(bridge_rel) => {
                args.push(format!(
                    "--test-coverage-exclude={}",
                    bridge_rel.trim_start_matches("./")
                ));
            }
            SuiteTarget::Native { dir_rel, .. } => {
                args.push(format!(
                    "--test-coverage-exclude={}/**",
                    dir_rel.trim_start_matches("./").trim_end_matches('/')
                ));
            }
        }
    }
    match target {
        SuiteTarget::Bridge(bridge_rel) => args.push(bridge_rel.clone()),
        SuiteTarget::Native { files, .. } => args.extend(files.iter().cloned()),
    }
    args
}

fn run_node_tests(
    dir: &Path,
    config: &ClinchConfig,
    opts: &TestOptions,
    target: &SuiteTarget,
    extra_envs: &[(&str, &str)],
) -> anyhow::Result<i32> {
    let vendored_js = dir.join("tests/_clinch/js/index.js");
    let js_hydrator = if config.project.hydrator_install == "vendor" && vendored_js.is_file() {
        vendored_js
    } else {
        crate::prepare_embedded_js_hydrator()?
    };
    let hydrator_str = js_hydrator.to_string_lossy().to_string();

    let args = build_node_test_args(target, opts.coverage);
    let mut cmd_envs: Vec<(&str, &str)> = extra_envs.to_vec();
    cmd_envs.push(("CLINCH_JS_HYDRATOR", &hydrator_str));

    let status = Command::new("node")
        .args(&args)
        .current_dir(dir)
        .envs(cmd_envs)
        .status()?;
    Ok(status.code().unwrap_or(1))
}

pub fn handle_test(dir: &Path, opts: &TestOptions) -> anyhow::Result<()> {
    let config = load_effective_config(dir)?;
    let mut guard = TempCleanupGuard::new();

    if opts.native && (opts.file.is_some() || opts.index.is_some()) {
        eprintln!(
            "[clinch test] Note: --file and --index filter bridge scenarios and are ignored in --native mode."
        );
    }

    if !opts.native && config.project.hydrator_install == "vendor" {
        crate::scaffold_vendored_hydrators(dir, &config)?;
    }

    let lang_filter = opts.lang.as_deref().map(canonical_lang_key);
    let mut ran_languages: Vec<(String, i32)> = Vec::new();
    let mut matched_lang = false;

    for (lang_name, lang_cfg) in &config.languages {
        let canon = canonical_lang_key(lang_name);
        if let Some(ref wanted) = lang_filter {
            if &canon != wanted {
                continue;
            }
        }
        if !crate::should_run_language_cfg(dir, lang_name, lang_cfg) {
            continue;
        }
        matched_lang = true;

        let target = if opts.native {
            let files = collect_native_test_files(dir, &opts.native_dir, &canon)?;
            if files.is_empty() {
                anyhow::bail!(
                    "No exported native test files found in {} for {}. Run `clinch export-tests` or `clinch sync-tests --native` first.",
                    opts.native_dir.display(),
                    lang_name
                );
            }
            SuiteTarget::Native {
                dir_rel: opts.native_dir.to_string_lossy().replace('\\', "/"),
                files,
            }
        } else {
            if lang_cfg.bridge_file.is_empty() {
                anyhow::bail!(
                    "Language '{}' has no bridge_file configured in clinch.toml.",
                    lang_name
                );
            }
            let bridge_path = dir.join(&lang_cfg.bridge_file);
            if !bridge_path.exists() {
                if let Some(bridge_code) = crate::bridge_code_for(
                    dir,
                    lang_name,
                    lang_cfg,
                    &config.project.scenario_dir,
                    &config.project.hydrator_install,
                ) {
                    println!(
                        "Generating missing test bridge for {}: {}",
                        lang_name, lang_cfg.bridge_file
                    );
                    if let Some(parent) = bridge_path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&bridge_path, bridge_code)?;
                } else {
                    anyhow::bail!(
                        "Bridge file {} not found for language '{}'.",
                        bridge_path.display(),
                        lang_name
                    );
                }
            }
            SuiteTarget::Bridge(lang_cfg.bridge_file.clone())
        };

        let mut env_owned: Vec<(String, String)> = Vec::new();
        if !opts.native {
            if let Some(ref f) = opts.file {
                env_owned.push(("CLINCH_FILE".to_string(), f.clone()));
            }
            if let Some(idx) = opts.index {
                env_owned.push(("CLINCH_INDEX".to_string(), idx.to_string()));
            }
        }
        let env_refs: Vec<(&str, &str)> = env_owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        crate::doctor::preflight_check_for_lang(dir, &canon, lang_cfg, opts.coverage, true)?;
        let code = match canon.as_str() {
            "php" => run_php_tests(dir, &config, lang_cfg, opts, &target, &env_refs, &mut guard)?,
            "typescript" => {
                let fw = lang_cfg.test_framework.to_ascii_lowercase();
                if fw == "vitest" {
                    run_vitest_tests(dir, lang_cfg, opts, &target, &env_refs, &mut guard)?
                } else if fw == "jest" {
                    run_jest_tests(dir, lang_cfg, opts, &target, &env_refs, &mut guard)?
                } else {
                    run_node_tests(dir, &config, opts, &target, &env_refs)?
                }
            }
            other => {
                eprintln!(
                    "[clinch test] Skipping unsupported language '{}' (no built-in test runner).",
                    other
                );
                continue;
            }
        };
        ran_languages.push((lang_name.clone(), code));
    }

    if let Some(ref wanted) = lang_filter {
        if !matched_lang {
            anyhow::bail!("No active configured language matched --lang '{}'.", wanted);
        }
    }
    if ran_languages.is_empty() {
        anyhow::bail!("No runnable Clinch test suites detected in {}.", dir.display());
    }

    let failed: Vec<&str> = ran_languages
        .iter()
        .filter(|(_, c)| *c != 0)
        .map(|(l, _)| l.as_str())
        .collect();
    if !failed.is_empty() {
        anyhow::bail!("clinch test failed for: {}", failed.join(", "));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use crate::{Cli, Commands};

    #[test]
    fn phpunit_xml_handles_v10_v9_missing_and_native_with_absolutized_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        fs::create_dir_all(d.join("src")).unwrap();
        fs::create_dir_all(d.join("vendor")).unwrap();
        fs::create_dir_all(d.join("tests/_clinch")).unwrap();
        fs::create_dir_all(d.join("tests/scenarios")).unwrap();
        fs::create_dir_all(d.join("tests/generated")).unwrap();
        fs::write(d.join("vendor/autoload.php"), "<?php\n").unwrap();
        fs::write(d.join("tests/ClinchBridgeTest.php"), "<?php\n").unwrap();
        fs::write(
            d.join("phpunit.xml.dist"),
            r#"<?xml version="1.0"?>
<phpunit bootstrap="vendor/autoload.php" requireCoverageMetadata="true" beStrictAboutCoverageMetadata="true">
  <php><ini name="error_reporting" value="-1"/></php>
  <groups><exclude><group>slow</group></exclude></groups>
  <source>
    <include><directory suffix=".php">./src</directory></include>
    <exclude><directory>./vendor</directory></exclude>
  </source>
</phpunit>"#,
        )
        .unwrap();

        let mut cfg = LanguageConfig::default();
        cfg.bridge_file = "tests/ClinchBridgeTest.php".to_string();
        cfg.source_roots = vec!["src".to_string()];

        let abs_d = d.canonicalize().unwrap();
        let xml_v10 = build_ephemeral_phpunit_xml(
            d,
            &cfg,
            Some(10),
            &SuiteTarget::Bridge("tests/ClinchBridgeTest.php".to_string()),
        )
        .unwrap();
        assert!(xml_v10.contains("requireCoverageMetadata=\"false\""));
        assert!(xml_v10.contains("beStrictAboutCoverageMetadata=\"false\""));
        assert!(xml_v10.contains("<php><ini name=\"error_reporting\" value=\"-1\"/></php>"));
        assert!(!xml_v10.contains("<group>slow</group>"));
        assert!(xml_v10.contains(&format!(
            "bootstrap=\"{}/vendor/autoload.php\"",
            abs_d.display()
        )));
        assert!(xml_v10.contains(&format!(
            "<file>{}/tests/ClinchBridgeTest.php</file>",
            abs_d.display()
        )));
        assert!(xml_v10.contains(&format!(
            "<directory suffix=\".php\">{}/src</directory>",
            abs_d.display()
        )));
        assert!(xml_v10.contains(&format!(
            "<directory>{}/tests/_clinch</directory>",
            abs_d.display()
        )));

        // PHPUnit 9 uses <coverage> + beStrictAboutCoversAnnotation
        let xml_v9 = build_ephemeral_phpunit_xml(
            d,
            &cfg,
            Some(9),
            &SuiteTarget::Native {
                dir_rel: "tests/generated".to_string(),
                files: vec!["tests/generated/FooTest.php".to_string()],
            },
        )
        .unwrap();
        assert!(xml_v9.contains("beStrictAboutCoversAnnotation=\"false\""));
        assert!(xml_v9.contains("<coverage processUncoveredFiles=\"true\">"));
        assert!(xml_v9.contains(&format!(
            "<directory suffix=\"Test.php\">{}/tests/generated</directory>",
            abs_d.display()
        )));

        // Missing phpunit.xml falls back to source_roots
        fs::remove_file(d.join("phpunit.xml.dist")).unwrap();
        let xml_fallback = build_ephemeral_phpunit_xml(
            d,
            &cfg,
            None,
            &SuiteTarget::Bridge("tests/ClinchBridgeTest.php".to_string()),
        )
        .unwrap();
        assert!(xml_fallback.contains(&format!(
            "<directory suffix=\".php\">{}/src</directory>",
            abs_d.display()
        )));
    }

    #[test]
    fn vitest_config_strips_projects_disables_typecheck_and_toggles_coverage() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        fs::write(
            d.join("vitest.config.ts"),
            "export default { test: { projects: ['pkgs/*'], typecheck: { enabled: true }, coverage: { enabled: true } } };",
        )
        .unwrap();
        let mut cfg = LanguageConfig::default();
        cfg.source_roots = vec!["src".to_string()];
        let cov_dir = d.join("tmp-cov");
        let abs_d = d.canonicalize().unwrap();

        let bridge_on = build_ephemeral_vitest_config(
            d,
            &cfg,
            &SuiteTarget::Bridge("tests/clinch.bridge.test.ts".to_string()),
            true,
            false,
            &cov_dir,
        )
        .unwrap();
        assert!(bridge_on.contains(&format!(
            "root: {}",
            serde_json::to_string(&abs_d.to_string_lossy().to_string()).unwrap()
        )));
        assert!(bridge_on.contains("projects: _projects, workspace: _workspace"));
        assert!(bridge_on.contains("enabled: false")); // typecheck disabled
        assert!(bridge_on.contains(r#"include: ["tests/clinch.bridge.test.ts"]"#));
        assert!(bridge_on.contains(r#"reporter: ["text"]"#));
        assert!(bridge_on.contains("src/**/*.{ts,tsx,js,jsx,mjs,cjs}"));
        assert!(bridge_on.contains("**/*.test.*"));

        let native_off = build_ephemeral_vitest_config(
            d,
            &cfg,
            &SuiteTarget::Native {
                dir_rel: "tests/generated".to_string(),
                files: vec![],
            },
            false,
            false,
            &cov_dir,
        )
        .unwrap();
        assert!(native_off.contains("tests/generated/**/*.{test,spec}."));
        assert!(native_off.contains("{ ...baseCov, enabled: false }"));

        // stub_modules wiring
        cfg.stub_modules = vec!["inaf:*".to_string(), "@unitb-inaf/*".to_string()];
        let with_stubs = build_ephemeral_vitest_config(
            d,
            &cfg,
            &SuiteTarget::Bridge("tests/clinch.bridge.test.ts".to_string()),
            false,
            false,
            &cov_dir,
        )
        .unwrap();
        assert!(with_stubs.contains("baseAliasArr"));
        assert!(with_stubs.contains("^inaf:.*$"));
        assert!(with_stubs.contains("^@unitb-inaf/.*$"));
    }

    #[test]
    fn jest_config_wraps_cjs_esm_package_json_unwraps_projects_and_drops_test_regex() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let cjs_path = d.join("jest.config.js");
        fs::write(&cjs_path, "module.exports = { projects: [{ testEnvironment: 'node' }], collectCoverageFrom: ['only-one.ts'] };").unwrap();

        let mut cfg = LanguageConfig::default();
        cfg.source_roots = vec!["src".to_string()];
        cfg.stub_modules = vec!["inaf:*".to_string()];
        let cov_dir = d.join("cov");

        let rendered = build_ephemeral_jest_config(
            d,
            &cfg,
            &SuiteTarget::Bridge("tests/clinch.bridge.test.ts".to_string()),
            true,
            false,
            &cov_dir,
            &JestUserConfig::CommonJs(cjs_path.clone()),
        )
        .unwrap();
        assert!(rendered.contains("delete merged.projects;"));
        assert!(rendered.contains("delete merged.testRegex;"));
        assert!(rendered.contains(r#"merged.testMatch = ["<rootDir>/tests/clinch.bridge.test.ts"];"#));
        assert!(rendered.contains(r#"merged.coverageReporters = ["text"];"#));
        assert!(rendered.contains("merged.collectCoverage = true;"));
        assert!(rendered.contains("opts.diagnostics = false;"));
        assert!(rendered.contains("^inaf:.*$"));
        assert!(!rendered.contains("if (!Array.isArray(merged.collectCoverageFrom)"));

        let deferred = build_ephemeral_jest_config(
            d,
            &cfg,
            &SuiteTarget::Bridge("tests/clinch.bridge.test.ts".to_string()),
            true,
            true,
            &cov_dir,
            &JestUserConfig::CommonJs(cjs_path),
        )
        .unwrap();
        assert!(deferred.contains("if (!Array.isArray(merged.collectCoverageFrom)"));

        let pkg_path = d.join("package.json");
        let off = build_ephemeral_jest_config(
            d,
            &cfg,
            &SuiteTarget::Native {
                dir_rel: "tests/generated".to_string(),
                files: vec!["tests/generated/foo.test.ts".to_string()],
            },
            false,
            false,
            &cov_dir,
            &JestUserConfig::PackageJson(pkg_path),
        )
        .unwrap();
        assert!(off.contains("pkg.jest"));
        assert!(off.contains("merged.collectCoverage = false;"));
        assert!(off.contains("<rootDir>/tests/generated/**/*.(test|spec)."));
    }

    #[test]
    fn node_args_and_cli_parsing_behave_as_expected() {
        let args_cov = build_node_test_args(
            &SuiteTarget::Bridge("tests/clinch.bridge.test.mjs".to_string()),
            true,
        );
        assert_eq!(args_cov[0], "--test");
        assert!(args_cov.contains(&"--experimental-test-coverage".to_string()));
        assert!(args_cov.contains(&"--test-coverage-exclude=tests/clinch.bridge.test.mjs".to_string()));
        assert_eq!(args_cov.last().unwrap(), "tests/clinch.bridge.test.mjs");

        let args_nocov = build_node_test_args(
            &SuiteTarget::Native {
                dir_rel: "tests/generated".to_string(),
                files: vec!["tests/generated/a.test.mjs".to_string()],
            },
            false,
        );
        assert_eq!(args_nocov, vec!["--test", "tests/generated/a.test.mjs"]);

        let cli_default = Cli::try_parse_from(["clinch", "test"]).unwrap();
        match cli_default.command {
            Commands::Test {
                no_coverage,
                native,
                native_dir,
                php_driver,
                branch_coverage,
                project_coverage_scope,
                process_isolation,
                ..
            } => {
                assert!(!no_coverage);
                assert!(!native);
                assert_eq!(native_dir, "tests/generated");
                assert_eq!(php_driver, "auto");
                assert!(!branch_coverage);
                assert!(!project_coverage_scope);
                assert!(!process_isolation);
            }
            _ => panic!("expected Commands::Test"),
        }

        let cli_custom = Cli::try_parse_from([
            "clinch",
            "test",
            "--no-coverage",
            "--native",
            "--native-dir",
            "out/tests",
            "--lang",
            "php",
            "--php-driver",
            "xdebug",
            "--branch-coverage",
            "--project-coverage-scope",
            "--process-isolation",
            "--file",
            "tests/scenarios/A.clinch.json",
            "--index",
            "2",
        ])
        .unwrap();
        match cli_custom.command {
            Commands::Test {
                no_coverage,
                native,
                native_dir,
                lang,
                php_driver,
                branch_coverage,
                file,
                index,
                project_coverage_scope,
                process_isolation,
            } => {
                assert!(no_coverage);
                assert!(native);
                assert_eq!(native_dir, "out/tests");
                assert_eq!(lang.as_deref(), Some("php"));
                assert_eq!(php_driver, "xdebug");
                assert!(branch_coverage);
                assert!(project_coverage_scope);
                assert!(process_isolation);
                assert_eq!(file.as_deref(), Some("tests/scenarios/A.clinch.json"));
                assert_eq!(index, Some(2));
            }
            _ => panic!("expected Commands::Test"),
        }
    }
}
