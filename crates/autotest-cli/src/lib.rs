pub mod config;
pub mod coverage_feedback;
pub mod external_extractor;
pub mod language_driver;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use clap::{Parser, Subcommand};
use autotest_core::{
    FixtureDeduplicator, MergeMode, ProjectIndex, ScenarioDocument, ScenarioMerger, SolverConfig,
    SymbolicSolver, TestFramework, TestSuiteGenerator,
};
pub use config::AutotestConfig;

#[derive(Parser, Debug)]
#[command(name = "autotest", version, about = "Deterministic, language-agnostic contract testing engine")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Initialize autotest configuration and scaffold directories
    Init {
        /// Use offline vendored single-file hydrator instead of package manager
        #[arg(long)]
        vendor: bool,
    },
    /// Perform static analysis, symbolic evaluation, and merge scenarios
    Generate {
        /// Overwrite unlocked scenarios
        #[arg(long)]
        force: bool,
        /// Overwrite all scenarios including locked ones
        #[arg(long)]
        force_all: bool,
        /// Record real execution outcomes in OS sandbox
        #[arg(long)]
        record: bool,
        /// Non-interactive mode for CI/CD pipelines
        #[arg(long)]
        non_interactive: bool,
        /// Restrict generation to matching path prefixes or globs
        #[arg(long)]
        include: Vec<String>,
        /// Exclude files matching path prefixes or globs
        #[arg(long)]
        exclude: Vec<String>,
        /// Run iterative coverage-guided scenario synthesis after recording
        #[arg(long)]
        coverage_guided: bool,
        /// Maximum coverage-guided feedback iterations
        #[arg(long, default_value_t = 2)]
        max_iterations: usize,
        /// Emit standalone native test suite files directly from IR scenarios
        #[arg(long)]
        emit_tests: bool,
        /// Output directory for generated native test suites (with --emit-tests)
        #[arg(long, default_value = "tests/generated")]
        output_dir: String,
    },
    /// Shortcut to record outcomes in OS sandbox
    Record {
        #[arg(long)]
        non_interactive: bool,
        /// Run iterative coverage-guided scenario synthesis after recording
        #[arg(long)]
        coverage_guided: bool,
        /// Maximum coverage-guided feedback iterations
        #[arg(long, default_value_t = 2)]
        max_iterations: usize,
    },
    /// Generate native test runner bridge files (and optionally native test suites with --native)
    SyncTests {
        /// Also generate standalone native test suite files directly from IR scenarios
        #[arg(long)]
        native: bool,
        /// Output directory for generated native test suites (with --native)
        #[arg(long, default_value = "tests/generated")]
        output_dir: String,
    },
    /// Generate standalone native test suites (PHPUnit, Vitest, Jest, Node test) from IR scenarios
    ExportTests {
        /// Output directory for generated test suite files
        #[arg(long, default_value = "tests/generated")]
        output_dir: String,
        /// Target framework override (phpunit, phpunit-legacy, vitest, jest, jest-ts, jest-js, node)
        #[arg(long)]
        framework: Option<String>,
        /// Restrict export to matching path prefixes or globs
        #[arg(long)]
        include: Vec<String>,
    },
    /// Verify scenario suite (fails on unresolved stale scenarios or pending staging files)
    Verify,
    /// Approve and merge staged recordings (.autotest.staging.json) into primary scenarios
    Approve {
        /// Optional specific staging or scenario file to approve
        #[arg(long)]
        file: Option<String>,
    },
}

pub fn run_cli(cli: Cli) -> anyhow::Result<()> {
    let current_dir = std::env::current_dir()?;

    match cli.command {
        Commands::Init { vendor } => {
            handle_init(&current_dir, vendor)?;
        }
        Commands::Generate {
            force,
            force_all,
            record,
            non_interactive,
            include,
            exclude,
            coverage_guided,
            max_iterations,
            emit_tests,
            output_dir,
        } => {
            handle_generate_with_options(
                &current_dir,
                GenerateOptions {
                    force,
                    force_all,
                    record: record || coverage_guided,
                    non_interactive,
                    include,
                    exclude,
                    coverage_guided,
                    max_iterations,
                    emit_tests,
                    output_dir: Some(output_dir),
                },
            )?;
        }
        Commands::Record {
            non_interactive,
            coverage_guided,
            max_iterations,
        } => {
            handle_generate_with_options(
                &current_dir,
                GenerateOptions {
                    force: false,
                    force_all: false,
                    record: true,
                    non_interactive,
                    include: Vec::new(),
                    exclude: Vec::new(),
                    coverage_guided,
                    max_iterations,
                    emit_tests: false,
                    output_dir: None,
                },
            )?;
        }
        Commands::SyncTests { native, output_dir } => {
            handle_sync_tests_with_options(&current_dir, native, Some(Path::new(&output_dir)))?;
        }
        Commands::ExportTests {
            output_dir,
            framework,
            include,
        } => {
            handle_export_tests(
                &current_dir,
                Some(Path::new(&output_dir)),
                framework.as_deref(),
                &include,
            )?;
        }
        Commands::Verify => {
            handle_verify(&current_dir)?;
        }
        Commands::Approve { file } => {
            handle_approve(&current_dir, file.as_deref())?;
        }
    }

    Ok(())
}

pub(crate) fn is_config_or_build_filename(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.contains(".config.")
        || lower.starts_with("gulpfile.")
        || lower.starts_with("gruntfile.")
        || lower.starts_with("build-utils.")
        || lower.starts_with(".eslintrc.")
        || lower.starts_with(".prettierrc.")
        || (lower.starts_with("tsconfig") && lower.ends_with(".json"))
        || lower.starts_with("webpack.")
        || lower.starts_with("rollup.")
}

pub(crate) fn dir_contains_source_files_with_exts(dir: &Path, exts: &[&str]) -> bool {
    if !dir.is_dir() {
        return false;
    }
    for entry in walkdir::WalkDir::new(dir)
        .max_depth(4)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !name.starts_with('.')
                && !matches!(
                    name.as_ref(),
                    "node_modules"
                        | "vendor"
                        | "dist"
                        | "build"
                        | "coverage"
                        | "target"
                        | "tests"
                        | "test"
                        | "__tests__"
                        | "docs"
                        | "doc"
                        | "examples"
                        | "e2e"
                )
        })
        .filter_map(|e| e.ok())
    {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy();
        let lower = fname.to_ascii_lowercase();
        if is_config_or_build_filename(&lower)
            || lower.ends_with(".d.ts")
            || lower.contains(".test.")
            || lower.contains(".spec.")
            || lower.contains(".min.")
            || fname.ends_with("Test.php")
        {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if exts.contains(&ext.as_str()) {
            return true;
        }
    }
    false
}

pub fn detect_source_roots(dir: &Path) -> Vec<String> {
    let mut roots = Vec::new();
    let known_source_exts = [
        "php", "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "py", "go", "rs", "rb",
        "java", "kt", "cs",
    ];

    // 1. Monorepo patterns: packages/* or pkgs/* (sorted deterministically)
    for container in ["packages", "pkgs"] {
        let container_dir = dir.join(container);
        if !container_dir.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&container_dir) {
            let mut subdirs: Vec<String> = entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            subdirs.sort();
            for pkg_name in subdirs {
                let low = pkg_name.to_ascii_lowercase();
                if pkg_name.starts_with('.')
                    || matches!(
                        low.as_str(),
                        "docs"
                            | "doc"
                            | "dev"
                            | "benchmarks"
                            | "benchmark"
                            | "examples"
                            | "example"
                            | "e2e"
                            | "scripts"
                            | "tmp"
                            | "coverage"
                            | "dist"
                            | "build"
                    )
                {
                    continue;
                }
                let p = container_dir.join(&pkg_name);
                if p.join("src").is_dir() {
                    roots.push(format!("{}/{}/src", container, pkg_name));
                } else if p.join("lib").is_dir() {
                    roots.push(format!("{}/{}/lib", container, pkg_name));
                } else if dir_contains_source_files_with_exts(&p, &known_source_exts) {
                    roots.push(format!("{}/{}", container, pkg_name));
                }
            }
        }
    }

    // 2. Standard "src" directory
    if dir.join("src").is_dir() {
        roots.push("src".to_string());
    }

    // 3. Standard "lib" directory
    if dir.join("lib").is_dir() && !roots.iter().any(|r| r == "src") {
        roots.push("lib".to_string());
    }

    // 3b. Common framework source roots (lambdas, renderer + companion dirs, app)
    if roots.is_empty() {
        for candidate in ["lambdas", "renderer", "app"] {
            if dir.join(candidate).is_dir() {
                roots.push(candidate.to_string());
            }
        }
        if roots.iter().any(|r| r == "renderer") {
            let js_exts = ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];
            for companion in ["components", "assets/js"] {
                if dir_contains_source_files_with_exts(&dir.join(companion), &js_exts) {
                    roots.push(companion.to_string());
                }
            }
        }
    }

    // 4. Fallback to root "." if actual non-config source files exist at root
    if roots.is_empty() {
        let mut known_exts: HashSet<String> = ["py", "go", "rs", "rb", "java", "kt", "cs"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for driver in language_driver::LanguageRegistry::all() {
            for ext in driver.extensions() {
                known_exts.insert(ext.to_ascii_lowercase());
            }
        }
        if dir.join("autotest.toml").is_file() {
            if let Ok(cfg) = AutotestConfig::load_from_dir(dir) {
                for lang_cfg in cfg.languages.values() {
                    for ext in &lang_cfg.extensions {
                        known_exts.insert(ext.trim_start_matches('.').to_ascii_lowercase());
                    }
                }
            }
        }
        if let Ok(entries) = fs::read_dir(dir) {
            let has_root_sources = entries.filter_map(|e| e.ok()).any(|e| {
                let p = e.path();
                if p.is_file() {
                    let fname = e.file_name().to_string_lossy().to_string();
                    let lower = fname.to_ascii_lowercase();
                    if fname.starts_with('.')
                        || is_config_or_build_filename(&lower)
                        || lower.ends_with(".d.ts")
                        || lower.contains(".test.")
                        || lower.contains(".spec.")
                        || lower.contains(".min.")
                        || fname.ends_with("Test.php")
                    {
                        return false;
                    }
                    let ext = p
                        .extension()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    known_exts.contains(&ext)
                } else {
                    false
                }
            });
            if has_root_sources {
                roots.push(".".to_string());
            }
        }
    }

    if roots.is_empty() {
        roots.push("src".to_string());
    }

    roots
}

pub fn handle_init(dir: &Path, vendor: bool) -> anyhow::Result<()> {
    let mut config = if dir.join("autotest.toml").exists() {
        AutotestConfig::load_from_dir(dir)?
    } else {
        AutotestConfig::default()
    };
    if vendor {
        config.project.hydrator_install = "vendor".to_string();
    }

    // Detect project ecosystems via LanguageRegistry drivers
    let mut detected_names: Vec<&'static str> = Vec::new();
    for driver in language_driver::LanguageRegistry::all() {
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
                || language_driver::LanguageRegistry::driver_for(k).is_none()
                || !cfg.extensions.is_empty()
        });
    }

    config.save_to_dir(dir)?;
    fs::create_dir_all(dir.join(&config.project.scenario_dir))?;

    if config.project.hydrator_install == "vendor" {
        scaffold_vendored_hydrators(dir, &config)?;
    }

    println!("Initialized autotest in {}", dir.display());
    if !detected_names.is_empty() {
        println!("Detected project ecosystems: {}", detected_names.join(", "));
    }
    println!("Configuration written to autotest.toml");
    Ok(())
}

pub(crate) fn should_run_language_cfg(
    dir: &Path,
    lang_name: &str,
    lang_cfg: &config::LanguageConfig,
) -> bool {
    if !lang_cfg.extensions.is_empty() || lang_cfg.record_command.is_some() {
        return true;
    }
    should_run_language(dir, lang_name)
}

fn should_run_language(dir: &Path, lang_name: &str) -> bool {
    let Some(driver) = language_driver::LanguageRegistry::driver_for(lang_name) else {
        return true;
    };
    if driver.detect_project(dir) {
        return true;
    }
    !language_driver::LanguageRegistry::all()
        .into_iter()
        .any(|other| other.name() != driver.name() && other.detect_project(dir))
}

pub fn handle_sync_tests(dir: &Path) -> anyhow::Result<()> {
    handle_sync_tests_with_options(dir, false, None)
}

pub fn handle_sync_tests_with_options(
    dir: &Path,
    native: bool,
    output_dir: Option<&Path>,
) -> anyhow::Result<()> {
    let config = AutotestConfig::load_from_dir(dir)?;
    let tests_dir = dir.join("tests");
    fs::create_dir_all(&tests_dir)?;

    if config.project.hydrator_install == "vendor" {
        scaffold_vendored_hydrators(dir, &config)?;
    }

    for (lang_name, lang_cfg) in &config.languages {
        if !should_run_language_cfg(dir, lang_name, lang_cfg) {
            continue;
        }
        let Some(driver) = language_driver::LanguageRegistry::driver_for(lang_name) else {
            continue;
        };
        let bridge_code = driver.bridge_code(
            dir,
            lang_cfg,
            &config.project.scenario_dir,
            &config.project.hydrator_install,
        );
        let bridge_path = dir.join(&lang_cfg.bridge_file);
        if let Some(parent) = bridge_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&bridge_path, bridge_code)?;
        println!("Generated {} bridge: {}", driver.name(), bridge_path.display());
    }

    if native {
        handle_export_tests(dir, output_dir, None, &[])?;
    }

    Ok(())
}

pub(crate) fn compute_relative_posix_path(from_dir: &Path, to_file: &Path) -> String {
    let from_comps: Vec<std::path::Component> = from_dir
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
    let to_comps: Vec<std::path::Component> = to_file
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();

    let mut common = 0usize;
    while common < from_comps.len() && common < to_comps.len() && from_comps[common] == to_comps[common] {
        common += 1;
    }

    let mut parts: Vec<String> = Vec::new();
    for _ in common..from_comps.len() {
        parts.push("..".to_string());
    }
    for comp in &to_comps[common..] {
        parts.push(comp.as_os_str().to_string_lossy().to_string());
    }
    parts.join("/")
}

/// Writes offline self-contained hydrator runtime files into `tests/_autotest/`.
pub fn scaffold_vendored_hydrators(dir: &Path, config: &AutotestConfig) -> anyhow::Result<()> {
    let mut scaffolded: HashSet<&'static str> = HashSet::new();
    for (lang_name, lang_cfg) in &config.languages {
        if !should_run_language_cfg(dir, lang_name, lang_cfg) {
            continue;
        }
        if let Some(driver) = language_driver::LanguageRegistry::driver_for(lang_name) {
            if scaffolded.insert(driver.name()) {
                driver.scaffold_vendored_hydrator(dir)?;
            }
        }
    }

    Ok(())
}

/// Picks the right bridge template for the language / runner / installed runner version.
fn bridge_code_for(
    dir: &Path,
    lang_name: &str,
    lang_cfg: &config::LanguageConfig,
    scenario_dir: &str,
    hydrator_install: &str,
) -> Option<String> {
    language_driver::LanguageRegistry::driver_for(lang_name)
        .map(|d| d.bridge_code(dir, lang_cfg, scenario_dir, hydrator_install))
}

fn classify_empty_source(content: &str, lang_name: &str) -> &'static str {
    language_driver::LanguageRegistry::driver_for(lang_name)
        .map(|d| d.classify_empty_source(content))
        .unwrap_or("no extractable public classes or functions")
}

#[derive(Debug, Clone, Default)]
pub struct GenerateOptions {
    pub force: bool,
    pub force_all: bool,
    pub record: bool,
    pub non_interactive: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub coverage_guided: bool,
    pub max_iterations: usize,
    pub emit_tests: bool,
    pub output_dir: Option<String>,
}

pub fn matches_scope_pattern(rel_path: &str, pattern: &str) -> bool {
    let norm_path = rel_path.replace('\\', "/");
    let norm_pat = pattern.trim().trim_start_matches("./").trim_end_matches('/');
    if norm_pat.is_empty() {
        return false;
    }
    if !norm_pat.contains('*') && !norm_pat.contains('?') {
        if !norm_pat.contains('/') {
            // bare name: matches any path segment (dir or file name), e.g. "test.ts" or "Tests"
            return norm_path.split('/').any(|seg| seg == norm_pat);
        }
        return norm_path == norm_pat || norm_path.starts_with(&format!("{}/", norm_pat));
    }
    let mut rx = String::from("^");
    let chars: Vec<char> = norm_pat.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    rx.push_str(".*");
                    i += 2;
                    if i < chars.len() && chars[i] == '/' {
                        i += 1;
                    }
                } else {
                    rx.push_str("[^/]*");
                    i += 1;
                }
            }
            '?' => {
                rx.push_str("[^/]");
                i += 1;
            }
            c => {
                rx.push_str(&regex::escape(&c.to_string()));
                i += 1;
            }
        }
    }
    rx.push('$');
    regex::Regex::new(&rx).map(|r| r.is_match(&norm_path)).unwrap_or(false)
}

pub fn handle_generate(
    dir: &Path,
    force: bool,
    force_all: bool,
    record: bool,
    non_interactive: bool,
) -> anyhow::Result<()> {
    handle_generate_with_options(
        dir,
        GenerateOptions {
            force,
            force_all,
            record,
            non_interactive,
            ..Default::default()
        },
    )
}

pub fn handle_generate_with_options(dir: &Path, opts: GenerateOptions) -> anyhow::Result<()> {
    let config = AutotestConfig::load_from_dir(dir)?;
    let scenario_dir = dir.join(&config.project.scenario_dir);
    fs::create_dir_all(&scenario_dir)?;

    let mode = if opts.force_all {
        MergeMode::ForceAll
    } else if opts.force {
        MergeMode::Force
    } else {
        MergeMode::NonDestructive
    };

    println!("Running autotest generate (mode: {:?})...", mode);

    let mut total_added = 0;
    let mut total_locked = 0;
    let mut all_stale = Vec::new();
    let mut processed_scenario_files: HashSet<PathBuf> = HashSet::new();
    let mut total_source_files = 0;
    let mut total_scanned_files = 0;
    let mut skipped_by_reason: std::collections::BTreeMap<&'static str, Vec<String>> =
        std::collections::BTreeMap::new();

    let solver = SymbolicSolver::new(SolverConfig {
        max_depth: config.solver.max_depth,
        max_loop_unroll: config.solver.max_loop_unroll,
    });

    let mut project_index = ProjectIndex::new();
    project_index.index_bootstrap_files(dir);
    let mut pending_docs: Vec<(PathBuf, ScenarioDocument)> = Vec::new();

    // Pass 1: Scan configured source roots, index metadata/interfaces/classes, and extract targets
    for (lang_name, lang_cfg) in &config.languages {
        if !should_run_language_cfg(dir, lang_name, lang_cfg) {
            continue;
        }
        let driver_opt = language_driver::LanguageRegistry::driver_for(lang_name);
        let profile = driver_opt
            .map(|d| d.profile())
            .unwrap_or_else(|| language_driver::LanguageRegistry::profile_for(lang_name));
        let mut roots_to_scan = lang_cfg.source_roots.clone();
        let any_exists = roots_to_scan.iter().any(|r| dir.join(r).exists());
        if !any_exists {
            let discovered = detect_source_roots(dir);
            if !discovered.is_empty() && discovered.iter().any(|r| dir.join(r).exists()) {
                println!(
                    "Notice: Configured source_roots {:?} not found for {}. Auto-detected source roots: {:?}",
                    roots_to_scan, lang_name, discovered
                );
                roots_to_scan = discovered;
            } else {
                println!(
                    "Warning: Configured source_roots {:?} for {} do not exist in {}",
                    roots_to_scan, lang_name, dir.display()
                );
            }
        }

        let effective_includes: Vec<String> = if !opts.include.is_empty() {
            opts.include.clone()
        } else {
            lang_cfg.include_paths.clone()
        };
        let mut effective_excludes = lang_cfg.exclude_paths.clone();
        effective_excludes.extend(opts.exclude.iter().cloned());

        let use_primary_rpc = lang_cfg.extractor.starts_with("rpc:")
            || lang_cfg.extractor.starts_with("external:");
        let mut primary_rpc_client: Option<external_extractor::ExternalExtractorClient> = if use_primary_rpc {
            match external_extractor::ExternalExtractorClient::spawn(&lang_cfg.extractor, dir) {
                Ok(client) => Some(client),
                Err(e) => {
                    if driver_opt.is_none() {
                        anyhow::bail!(
                            "External extractor '{}' for language '{}' failed to start: {}",
                            lang_cfg.extractor,
                            lang_name,
                            e
                        );
                    }
                    tracing::warn!("External primary extractor '{}' unavailable ({}); falling back to built-in.", lang_cfg.extractor, e);
                    None
                }
            }
        } else {
            None
        };
        let mut fallback_rpc_client: Option<Option<external_extractor::ExternalExtractorClient>> = None;

        for root in &roots_to_scan {
            let root_path = dir.join(root);
            if !root_path.exists() {
                continue;
            }

            for entry in walkdir::WalkDir::new(&root_path)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }

                let rel_path = path.strip_prefix(dir).unwrap_or(path);
                let rel_path_str = rel_path.to_string_lossy();

                // Skip non-source, test files, and common dependency/build dirs
                let path_str = path.to_string_lossy();
                if path_str.contains("/node_modules/")
                    || path_str.contains("/vendor/")
                    || path_str.contains("/target/")
                    || path_str.contains("/dist/")
                    || path_str.contains("/build/")
                    || path_str.contains("/coverage/")
                    || path_str.contains("/.git/")
                    || path_str.contains("/test/")
                    || path_str.contains("/tests/")
                    || path_str.contains("/__tests__/")
                {
                    continue;
                }

                // Skip test & scenario directories when scanning project root "."
                if root == "."
                    && (rel_path_str.starts_with("tests/")
                        || rel_path_str.starts_with("test/")
                        || rel_path_str.starts_with("__tests__/")
                        || rel_path_str.starts_with(&config.project.scenario_dir))
                {
                    continue;
                }

                // Skip hidden files or hidden subdirectories inside root
                if let Ok(rel_inside_root) = path.strip_prefix(&root_path) {
                    if rel_inside_root.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
                        continue;
                    }
                }

                let file_matches = if !lang_cfg.extensions.is_empty() {
                    language_driver::source_file_matches_extensions(&rel_path_str, &lang_cfg.extensions)
                } else if let Some(driver) = driver_opt {
                    driver.matches_source_file(&rel_path_str)
                } else {
                    false
                };

                if !file_matches {
                    continue;
                }

                let content = match fs::read_to_string(path) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!("Failed to read {}: {}", path.display(), e);
                        skipped_by_reason
                            .entry("unreadable file")
                            .or_default()
                            .push(rel_path_str.to_string());
                        continue;
                    }
                };

                // Always index interfaces/constants/lookup-tables even if excluded from target generation
                if matches!(
                    profile.id,
                    autotest_core::LangId::TypeScript | autotest_core::LangId::JavaScript
                ) {
                    autotest_ts_precheck::TsPrecheckExtractor::index_project_metadata(
                        &mut project_index,
                        &rel_path_str,
                        &content,
                    );
                } else if profile.id == autotest_core::LangId::Php {
                    autotest_php_extractor::PhpExtractor::index_project_metadata(
                        &mut project_index,
                        Some(dir),
                        &rel_path_str,
                        &content,
                    );
                } else {
                    project_index.index_source_metadata_for_profile(
                        Some(dir),
                        &rel_path_str,
                        &content,
                        &profile,
                    );
                }

                // Scope filtering
                let out_of_scope = (!effective_includes.is_empty()
                    && !effective_includes.iter().any(|pat| matches_scope_pattern(&rel_path_str, pat)))
                    || effective_excludes.iter().any(|pat| matches_scope_pattern(&rel_path_str, pat));
                if out_of_scope {
                    // For external extractors (custom languages), still harvest indexed_metadata & contracts before skipping
                    if !content.starts_with("#!") {
                        if let Some(ref mut client) = primary_rpc_client {
                            if let Ok((ext_doc, maybe_meta)) = client.extract_file_with_metadata(&rel_path_str, &content) {
                                if let Some(ref ext_meta) = maybe_meta {
                                    project_index.ingest_external_metadata(&rel_path_str, &profile, ext_meta);
                                }
                                project_index.index_document(&ext_doc);
                            }
                        }
                    }
                    skipped_by_reason
                        .entry("excluded by scope filter")
                        .or_default()
                        .push(rel_path_str.to_string());
                    continue;
                }

                total_scanned_files += 1;

                // Skip executable CLI scripts (shebang)
                if content.starts_with("#!") {
                    skipped_by_reason
                        .entry("executable CLI script (shebang)")
                        .or_default()
                        .push(rel_path_str.to_string());
                    continue;
                }

                let is_php = profile.is_php();
                let is_ts = matches!(
                    profile.id,
                    autotest_core::LangId::TypeScript | autotest_core::LangId::JavaScript
                );

                let mut extraction_result = if let Some(ref mut client) = primary_rpc_client {
                    match client.extract_file_with_metadata(&rel_path_str, &content) {
                        Ok((doc, maybe_meta)) => {
                            if let Some(ref ext_meta) = maybe_meta {
                                project_index.ingest_external_metadata(&rel_path_str, &profile, ext_meta);
                            }
                            Ok(doc)
                        }
                        Err(e) => Err(e),
                    }
                } else if is_ts {
                    autotest_ts_precheck::TsPrecheckExtractor::extract_source(&rel_path_str, &content)
                        .map_err(|e| anyhow::anyhow!("{}", e))
                } else if is_php {
                    autotest_php_extractor::PhpExtractor::extract_source(&rel_path_str, &content)
                        .map_err(|e| anyhow::anyhow!("{}", e))
                } else {
                    Err(anyhow::anyhow!(
                        "No built-in extractor for language '{}'; configure an external rpc:/external: extractor",
                        lang_name
                    ))
                };

                let needs_fallback = if is_php && (content.contains("@template") || content.contains("@psalm-") || content.contains("array{")) {
                    true
                } else {
                    match &extraction_result {
                        Err(_) => true,
                        Ok(doc) => {
                            (doc.targets.is_empty() && (content.contains("class ") || content.contains("function ")))
                                || doc.source.analyzer.contains("+fallback")
                        }
                    }
                };
                if primary_rpc_client.is_none() && needs_fallback {
                    if let Some(ref fb_spec) = lang_cfg.fallback_extractor {
                        let client_slot = fallback_rpc_client.get_or_insert_with(|| {
                            external_extractor::ExternalExtractorClient::spawn(fb_spec, dir).ok()
                        });
                        if let Some(ref mut fb_client) = client_slot {
                            if let Ok((fb_doc, maybe_meta)) = fb_client.extract_file_with_metadata(&rel_path_str, &content) {
                                if let Some(ref ext_meta) = maybe_meta {
                                    project_index.ingest_external_metadata(&rel_path_str, &profile, ext_meta);
                                }
                                match &mut extraction_result {
                                    Err(_) => extraction_result = Ok(fb_doc),
                                    Ok(builtin_doc) => {
                                        for fb_target in fb_doc.targets {
                                            if !builtin_doc.targets.iter().any(|t| t.id == fb_target.id) {
                                                builtin_doc.targets.push(fb_target);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                let extracted_doc = match extraction_result {
                    Ok(doc) => doc,
                    Err(e) => {
                        tracing::warn!("Extraction error for {}: {}", rel_path_str, e);
                        skipped_by_reason
                            .entry("parse/extraction error")
                            .or_default()
                            .push(rel_path_str.to_string());
                        continue;
                    }
                };

                if extracted_doc.targets.is_empty() {
                    let reason = classify_empty_source(&content, lang_name);
                    skipped_by_reason
                        .entry(reason)
                        .or_default()
                        .push(rel_path_str.to_string());
                    continue;
                }

                total_source_files += 1;
                project_index.index_document(&extracted_doc);

                let scenario_filename = if root == "."
                    || root.starts_with("packages/")
                    || root.starts_with("pkgs/")
                    || roots_to_scan.len() > 1
                {
                    format!("{}.autotest.json", rel_path.with_extension("").display())
                } else {
                    let rel_from_root = path.strip_prefix(&root_path).unwrap_or(rel_path);
                    let rel_without_ext = rel_from_root.with_extension("");
                    format!("{}.autotest.json", rel_without_ext.display())
                };
                let target_scenario_path = scenario_dir.join(scenario_filename);
                pending_docs.push((target_scenario_path, extracted_doc));
            }
        }
    }

    // Pass 2: Solve all buffered documents with cross-file ProjectIndex
    for (target_scenario_path, mut extracted_doc) in pending_docs {
        if let Some(parent) = target_scenario_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let existing_doc = if target_scenario_path.exists() {
            let existing_content = fs::read_to_string(&target_scenario_path)?;
            serde_json::from_str::<ScenarioDocument>(&existing_content).ok()
        } else {
            None
        };

        solver.solve_document_with_index(&mut extracted_doc, &project_index);

        if config.project.deduplicate_fixtures {
            FixtureDeduplicator::deduplicate(&mut extracted_doc);
        }

        let (merged, report) = ScenarioMerger::merge(existing_doc.as_ref(), &extracted_doc, mode);
        total_added += report.added_scenarios;
        total_locked += report.retained_locked;
        all_stale.extend(report.stale_assertions);

        let output = if config.project.canonical_sort {
            serde_json::to_string_pretty(&merged)?
        } else {
            serde_json::to_string(&merged)?
        };

        fs::write(&target_scenario_path, output)?;
        if let Ok(canonical) = target_scenario_path.canonicalize() {
            processed_scenario_files.insert(canonical);
        } else {
            processed_scenario_files.insert(target_scenario_path.clone());
        }
    }

    // 2. Also re-evaluate any pre-existing scenarios in scenario_dir not processed from sources
    if scenario_dir.exists() {
        for entry in walkdir::WalkDir::new(&scenario_dir)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("json") {
                let filename = path.file_name().unwrap().to_string_lossy();
                if filename.ends_with(".autotest.json") && !filename.contains(".staging.") {
                    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
                    if processed_scenario_files.contains(&canonical) {
                        continue;
                    }

                    let content = fs::read_to_string(path)?;
                    if let Ok(existing_doc) = serde_json::from_str::<ScenarioDocument>(&content) {
                        let mut generated_doc = existing_doc.clone();

                        for target in &mut generated_doc.targets {
                            let new_scenarios = solver.solve_target(target);
                            if !new_scenarios.is_empty() {
                                target.scenarios = new_scenarios;
                            }
                        }

                        if config.project.deduplicate_fixtures {
                            FixtureDeduplicator::deduplicate(&mut generated_doc);
                        }

                        let (merged, report) = ScenarioMerger::merge(Some(&existing_doc), &generated_doc, mode);
                        total_added += report.added_scenarios;
                        total_locked += report.retained_locked;
                        all_stale.extend(report.stale_assertions);

                        let output = if config.project.canonical_sort {
                            serde_json::to_string_pretty(&merged)?
                        } else {
                            serde_json::to_string(&merged)?
                        };

                        fs::write(path, output)?;
                    }
                }
            }
        }
    }

    println!(
        "Generated: {} scenarios added across {} source files (out of {} scanned), {} locked scenarios preserved",
        total_added, total_source_files, total_scanned_files, total_locked
    );

    if !skipped_by_reason.is_empty() {
        let total_skipped: usize = skipped_by_reason.values().map(|v| v.len()).sum();
        println!("Skipped {} source files with no testable targets:", total_skipped);
        for (reason, files) in &skipped_by_reason {
            let preview: Vec<&str> = files.iter().take(3).map(|s| s.as_str()).collect();
            let suffix = if files.len() > 3 {
                format!(", ... (+{} more)", files.len() - 3)
            } else {
                String::new()
            };
            println!(
                "  - {}: {} ({}{})",
                reason,
                files.len(),
                preview.join(", "),
                suffix
            );
        }
    }

    if !all_stale.is_empty() {
        println!("\n⚠ Veraltete kuratierte Assertions (locked: true):");
        for stale in all_stale {
            println!("  - {} :: \"{}\" ({})", stale.file, stale.scenario_name, stale.reason);
        }
    }

    // 3. If record requested, run the test runners in isolated OS sandbox to record outcomes
    if opts.record || opts.coverage_guided {
        handle_record_execution(dir, &config)?;
    }

    // 4. Optional coverage-guided feedback loop
    if opts.coverage_guided {
        coverage_feedback::run_coverage_guided_loop(dir, &config, &project_index, opts.max_iterations)?;
    }

    // 5. Optionally export native test-framework files from generated/recorded IR
    if opts.emit_tests {
        handle_export_tests(
            dir,
            opts.output_dir.as_deref().map(Path::new),
            None,
            &opts.include,
        )?;
    }

    Ok(())
}

pub(crate) const EMBEDDED_PHP_HYDRATOR_FILES: &[(&str, &str)] = &[
    ("Loader.php", include_str!("../../../adapters/hydrators/phpunit-autotest/src/Loader.php")),
    ("DtoHydrator.php", include_str!("../../../adapters/hydrators/phpunit-autotest/src/DtoHydrator.php")),
    ("MockBinder.php", include_str!("../../../adapters/hydrators/phpunit-autotest/src/MockBinder.php")),
    ("TargetInvoker.php", include_str!("../../../adapters/hydrators/phpunit-autotest/src/TargetInvoker.php")),
    ("OutcomeAsserter.php", include_str!("../../../adapters/hydrators/phpunit-autotest/src/OutcomeAsserter.php")),
    ("RecorderHook.php", include_str!("../../../adapters/hydrators/phpunit-autotest/src/RecorderHook.php")),
    ("SeamController.php", include_str!("../../../adapters/hydrators/phpunit-autotest/src/SeamController.php")),
    ("AutotestHydrator.php", include_str!("../../../adapters/hydrators/phpunit-autotest/src/AutotestHydrator.php")),
];

pub(crate) const EMBEDDED_JS_HYDRATOR_FILES: &[(&str, &str)] = &[
    ("Loader.js", include_str!("../../../adapters/hydrators/jest-autotest/src/Loader.js")),
    ("DtoHydrator.js", include_str!("../../../adapters/hydrators/jest-autotest/src/DtoHydrator.js")),
    ("MockBinder.js", include_str!("../../../adapters/hydrators/jest-autotest/src/MockBinder.js")),
    ("TargetInvoker.js", include_str!("../../../adapters/hydrators/jest-autotest/src/TargetInvoker.js")),
    ("OutcomeAsserter.js", include_str!("../../../adapters/hydrators/jest-autotest/src/OutcomeAsserter.js")),
    ("RecorderHook.js", include_str!("../../../adapters/hydrators/jest-autotest/src/RecorderHook.js")),
    ("SeamController.js", include_str!("../../../adapters/hydrators/jest-autotest/src/SeamController.js")),
    ("ModuleStubber.js", include_str!("../../../adapters/hydrators/jest-autotest/src/ModuleStubber.js")),
    ("index.js", include_str!("../../../adapters/hydrators/jest-autotest/src/index.js")),
];

fn prepare_standalone_php_runner() -> anyhow::Result<PathBuf> {
    let runner_dir = std::env::temp_dir().join(format!("autotest-php-runner-{}", std::process::id()));
    fs::create_dir_all(&runner_dir)?;

    for (name, content) in EMBEDDED_PHP_HYDRATOR_FILES {
        fs::write(runner_dir.join(name), content)?;
    }

    let runner_script = r#"<?php
declare(strict_types=1);

$projectDir = getcwd();

if (file_exists($projectDir . '/vendor/autoload.php')) {
    require_once $projectDir . '/vendor/autoload.php';
} elseif (is_dir($projectDir . '/src')) {
    spl_autoload_register(static function (string $class) use ($projectDir): void {
        $parts = explode('\\', ltrim($class, '\\'));
        $short = end($parts);
        $iter = new \RecursiveIteratorIterator(
            new \RecursiveDirectoryIterator($projectDir . '/src', \FilesystemIterator::SKIP_DOTS)
        );
        foreach ($iter as $item) {
            if ($item->isFile() && $item->getFilename() === $short . '.php') {
                require_once $item->getPathname();
                return;
            }
        }
    });
}

require_once __DIR__ . '/Loader.php';
require_once __DIR__ . '/DtoHydrator.php';
require_once __DIR__ . '/MockBinder.php';
require_once __DIR__ . '/TargetInvoker.php';
require_once __DIR__ . '/OutcomeAsserter.php';
require_once __DIR__ . '/RecorderHook.php';
require_once __DIR__ . '/SeamController.php';
require_once __DIR__ . '/AutotestHydrator.php';

$hydrator = new \Autotest\Hydrator\AutotestHydrator();
$dummyTestCase = new class {
    public function assertEquals($expected, $actual): void {}
};

$recordFile = static function (string $path, \Autotest\Hydrator\AutotestHydrator $hydrator, object $dummyTestCase, string $projectDir, int &$recordedCount, int &$errorCount): void {
    $data = json_decode((string)file_get_contents($path), true);
    if (!is_array($data)) return;

    $sourceFile = $data['source']['file'] ?? null;
    if ($sourceFile) {
        $fullSource = $projectDir . '/' . ltrim($sourceFile, '/');
        if (file_exists($fullSource)) {
            require_once $fullSource;
        }
    }

    foreach ($data['targets'] ?? [] as $target) {
        foreach ($target['scenarios'] ?? [] as $scenario) {
            try {
                $hydrator->executeScenario($path, $scenario, $dummyTestCase, [
                    'record' => true,
                    'target_id' => $target['id'] ?? null,
                ]);
                $recordedCount++;
            } catch (\Throwable $e) {
                $errorCount++;
                fwrite(STDERR, "[autotest] {$target['id']} :: {$scenario['name']}: {$e->getMessage()}\n");
            }
        }
    }
};

$recordedCount = 0;
$errorCount = 0;

if (($argv[1] ?? '') === '--single' && isset($argv[2])) {
    $singlePath = $argv[2];
    if (is_file($singlePath)) {
        $recordFile($singlePath, $hydrator, $dummyTestCase, $projectDir, $recordedCount, $errorCount);
    }
    echo "Recorded {$recordedCount} scenarios ({$errorCount} errors)\n";
    exit(0);
}

$scenarioDir = $argv[1] ?? ($projectDir . '/tests/scenarios');
if (!is_dir($scenarioDir)) {
    fwrite(STDERR, "Scenario directory not found: {$scenarioDir}\n");
    exit(1);
}

$iterator = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($scenarioDir));
$scenarioFiles = [];
foreach ($iterator as $file) {
    if (!$file->isFile()) continue;
    $path = $file->getPathname();
    if (!str_ends_with($path, '.autotest.json') || str_ends_with($path, '.staging.json')) {
        continue;
    }
    $scenarioFiles[] = $path;
}
sort($scenarioFiles);

$canProcOpen = function_exists('proc_open');
foreach ($scenarioFiles as $path) {
    if ($canProcOpen) {
        $desc = [0 => ['pipe', 'r'], 1 => ['pipe', 'w'], 2 => ['pipe', 'w']];
        $proc = @proc_open([PHP_BINARY, __FILE__, '--single', $path], $desc, $pipes, $projectDir);
        if (is_resource($proc)) {
            fclose($pipes[0]);
            stream_set_blocking($pipes[1], false);
            stream_set_blocking($pipes[2], false);
            $deadline = microtime(true) + 15.0;
            $childOut = '';
            while (microtime(true) < $deadline) {
                $st = proc_get_status($proc);
                $childOut .= (string)stream_get_contents($pipes[1]);
                if (!$st['running']) {
                    break;
                }
                usleep(10000);
            }
            $st = proc_get_status($proc);
            if ($st['running']) {
                proc_terminate($proc, 9);
            }
            $childOut .= (string)stream_get_contents($pipes[1]);
            fclose($pipes[1]);
            fclose($pipes[2]);
            proc_close($proc);
            if (preg_match('/Recorded (\d+) scenarios \((\d+) errors\)/', $childOut, $m)) {
                $recordedCount += (int)$m[1];
                $errorCount += (int)$m[2];
            }
            continue;
        }
    }
    $recordFile($path, $hydrator, $dummyTestCase, $projectDir, $recordedCount, $errorCount);
}

echo "Recorded {$recordedCount} scenarios ({$errorCount} errors)\n";
"#;

    let run_path = runner_dir.join("run.php");
    fs::write(&run_path, runner_script)?;
    Ok(run_path)
}

fn has_scenarios_for_language(
    scenario_dir: &Path,
    lang_name: &str,
    lang_cfg: &config::LanguageConfig,
) -> bool {
    if !scenario_dir.exists() {
        return false;
    }
    let driver_opt = language_driver::LanguageRegistry::driver_for(lang_name);
    for entry in walkdir::WalkDir::new(scenario_dir)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if path.is_file() && path.to_string_lossy().ends_with(".autotest.json") {
            if let Ok(content) = fs::read_to_string(path) {
                if let Ok(doc) = serde_json::from_str::<ScenarioDocument>(&content) {
                    let src = &doc.source.file;
                    if !lang_cfg.extensions.is_empty() {
                        if language_driver::source_file_matches_extensions(src, &lang_cfg.extensions) {
                            return true;
                        }
                    } else if let Some(driver) = driver_opt {
                        if driver.matches_source_file(src) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn prepare_embedded_js_hydrator() -> anyhow::Result<PathBuf> {
    let hydrator_dir = std::env::temp_dir().join(format!("autotest-js-hydrator-{}", std::process::id()));
    fs::create_dir_all(&hydrator_dir)?;

    for (name, content) in EMBEDDED_JS_HYDRATOR_FILES {
        fs::write(hydrator_dir.join(name), content)?;
    }

    Ok(hydrator_dir.join("index.js"))
}

fn prepare_standalone_ts_runner(dir: &Path) -> anyhow::Result<PathBuf> {
    let vendored_js = dir.join("tests/_autotest/js/index.js");
    let js_hydrator = if vendored_js.is_file() {
        vendored_js
    } else {
        prepare_embedded_js_hydrator()?
    };
    let runner_dir = std::env::temp_dir().join(format!("autotest-ts-runner-{}", std::process::id()));
    fs::create_dir_all(&runner_dir)?;
    fs::write(
        runner_dir.join("package.json"),
        "{\"name\":\"autotest-ts-runner\",\"private\":true,\"type\":\"commonjs\"}\n",
    )?;
    let hydrator_str = serde_json::to_string(&js_hydrator.to_string_lossy().to_string())?;
    let runner_script = format!(
        r#"const fs = require('node:fs');
const path = require('node:path');
const {{ executeAutotestScenario, ModuleStubber }} = require({hydrator_str});

const projectDir = process.cwd();
ModuleStubber.install({{ projectRoot: projectDir, registerTs: true }});

function collectFiles(dir) {{
  const out = [];
  if (!fs.existsSync(dir)) return out;
  const walk = (d) => {{
    for (const ent of fs.readdirSync(d, {{ withFileTypes: true }})) {{
      const p = path.join(d, ent.name);
      if (ent.isDirectory()) walk(p);
      else if (ent.isFile() && ent.name.endsWith('.autotest.json') && !ent.name.endsWith('.staging.json')) out.push(p);
    }}
  }};
  walk(dir);
  out.sort();
  return out;
}}

(async () => {{
  const scenarioDir = process.argv[2] || path.join(projectDir, 'tests/scenarios');
  const verifyMode = process.argv.includes('--verify');
  const record = !verifyMode && Boolean(process.env.AUTOTEST_RECORD || true);
  let passed = 0, failed = 0, total = 0;
  for (const file of collectFiles(scenarioDir)) {{
    const doc = JSON.parse(fs.readFileSync(file, 'utf8'));
    const srcFile = ((doc.source && doc.source.file) || '').toLowerCase();
    if (srcFile && !/\.(?:[mc]?[jt]sx?)$/.test(srcFile)) continue;
    for (const target of doc.targets || []) {{
      for (const sc of target.scenarios || []) {{
        total++;
        try {{
          await executeAutotestScenario(file, {{ ...sc, $target_id: target.id }}, {{ record }});
          passed++;
        }} catch (err) {{
          failed++;
          console.error(`FAIL [${{target.id}} :: ${{sc.name}}]: ${{err && err.message ? err.message : err}}`);
        }}
      }}
    }}
  }}
  const stubbed = ModuleStubber.getStubbedModules();
  console.log(`Autotest TS runner: ${{passed}}/${{total}} passed, ${{failed}} failed (stubbed modules: ${{stubbed.length}})`);
  if (stubbed.length > 0) {{
    console.log(`Stubbed modules: ${{stubbed.join(', ')}}`);
  }}
  if (verifyMode && failed > 0) process.exitCode = 1;
}})().catch((e) => {{
  console.error(e);
  process.exit(1);
}});
"#,
        hydrator_str = hydrator_str
    );
    let run_path = runner_dir.join("run.js");
    fs::write(&run_path, runner_script)?;
    Ok(run_path)
}

pub(crate) fn resolve_js_hydrator_alias_path(dir: &Path) -> anyhow::Result<Option<PathBuf>> {
    if dir.join("node_modules/@autotest/jest/package.json").is_file() {
        return Ok(None);
    }
    let vendored_js = dir.join("tests/_autotest/js/index.js");
    if vendored_js.is_file() {
        return Ok(Some(vendored_js.canonicalize().unwrap_or(vendored_js)));
    }
    Ok(Some(prepare_embedded_js_hydrator()?))
}

pub(crate) fn build_vitest_alias_entries(dir: &Path) -> anyhow::Result<(String, String)> {
    if let Some(hydrator_path) = resolve_js_hydrator_alias_path(dir)? {
        let escaped = serde_json::to_string(&hydrator_path.to_string_lossy().to_string())?;
        Ok((
            format!(r#""@autotest/jest": {}"#, escaped),
            format!(r#", {{ find: "@autotest/jest", replacement: {} }}"#, escaped),
        ))
    } else {
        Ok((String::new(), String::new()))
    }
}

fn prepare_vitest_bridge_config(dir: &Path, bridge_file: &str) -> anyhow::Result<PathBuf> {
    let config_path = std::env::temp_dir().join(format!("autotest.vitest.{}.config.mjs", std::process::id()));
    let escaped_bridge = serde_json::to_string(bridge_file)?;

    // Ensure @autotest/jest resolves even if not installed (prefer vendored copy if present)
    let (alias_entry, array_alias) = build_vitest_alias_entries(dir)?;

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
  // Vitest ignores root-level `include` when `projects`/`workspace` is set: drop them so the bridge is discovered.
  const {{ projects: _projects, workspace: _workspace, ...restTest }} = baseTest;
  return {{
    ...base,
    resolve: {{
      ...baseResolve,
      alias: mergedAlias,
    }},
    test: {{
      ...restTest,
      include: Array.from(new Set([...existingInclude, {escaped_bridge}])),
      typecheck: {{ ...(baseTest.typecheck || {{}}), enabled: false }},
    }},
  }};
}};
"#,
            escaped_import = escaped_import,
            escaped_bridge = escaped_bridge,
            alias_entry = alias_entry,
            array_alias = array_alias
        )
    } else {
        format!(
            "export default {{\n  resolve: {{\n    alias: {{ {alias_entry} }},\n  }},\n  test: {{\n    include: [{escaped_bridge}],\n  }},\n}};\n",
            alias_entry = alias_entry,
            escaped_bridge = escaped_bridge
        )
    };

    fs::write(&config_path, content)?;
    Ok(config_path)
}

pub fn handle_record_execution(dir: &Path, config: &AutotestConfig) -> anyhow::Result<()> {
    println!("\nRecording execution outcomes in OS sandbox...");
    let sandbox_runner = autotest_sandbox::SandboxRunner::new(autotest_sandbox::SandboxConfig {
        mode: config.sandbox.mode.clone(),
        timeout_ms: config.sandbox.timeout_ms.max(180_000),
        block_network: config.sandbox.block_network,
        allow_temp_fs_only: config.sandbox.allow_temp_fs_only,
    });

    if config.project.hydrator_install == "vendor" {
        scaffold_vendored_hydrators(dir, config)?;
    }

    let scenario_dir = dir.join(&config.project.scenario_dir);
    let mut total_staged_entries = 0;

    for (lang_name, lang_cfg) in &config.languages {
        if !should_run_language_cfg(dir, lang_name, lang_cfg) {
            continue;
        }
        if !has_scenarios_for_language(&scenario_dir, lang_name, lang_cfg) {
            continue;
        }

        let bridge_path = dir.join(&lang_cfg.bridge_file);

        // Ensure bridge file exists when a registered language driver provides one
        if !lang_cfg.bridge_file.is_empty() && !bridge_path.exists() {
            if let Some(bridge_code) = bridge_code_for(
                dir,
                lang_name,
                lang_cfg,
                &config.project.scenario_dir,
                &config.project.hydrator_install,
            ) {
                println!("Generating missing test bridge for {}: {}", lang_name, lang_cfg.bridge_file);
                if let Some(parent) = bridge_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&bridge_path, bridge_code)?;
            }
        }

        println!("Running {} test runner in sandbox (record mode)...", lang_name);

        let local_vitest = dir.join("node_modules/.bin/vitest");
        let local_jest = dir.join("node_modules/.bin/jest");
        let local_phpunit = dir.join("vendor/bin/phpunit");
        let mut extra_env_owned: Vec<(String, String)> = vec![("AUTOTEST_RECORD".to_string(), "1".to_string())];

        let (program, args): (String, Vec<String>) = if let Some(ref rec_cmd) = lang_cfg.record_command {
            let mut words = external_extractor::split_shell_words(rec_cmd);
            if words.is_empty() {
                continue;
            }
            for w in &mut words {
                *w = w
                    .replace("{bridge}", &lang_cfg.bridge_file)
                    .replace("{scenarios}", &config.project.scenario_dir);
            }
            let prog = words.remove(0);
            (prog, words)
        } else {
            match lang_name.as_str() {
                "typescript" | "javascript" => {
                let fw = lang_cfg.test_framework.to_lowercase();
                if fw == "node" {
                    let vendored_js = dir.join("tests/_autotest/js/index.js");
                    let js_hydrator = if config.project.hydrator_install == "vendor" && vendored_js.is_file() {
                        vendored_js
                    } else {
                        prepare_embedded_js_hydrator()?
                    };
                    extra_env_owned.push((
                        "AUTOTEST_JS_HYDRATOR".to_string(),
                        js_hydrator.to_string_lossy().to_string(),
                    ));
                    (
                        "node".to_string(),
                        vec!["--test".to_string(), lang_cfg.bridge_file.clone()],
                    )
                } else if fw == "vitest" {
                    let vitest_cfg = prepare_vitest_bridge_config(dir, &lang_cfg.bridge_file)?;
                    let vitest_cfg_str = vitest_cfg.to_string_lossy().to_string();
                    if local_vitest.exists() {
                        (
                            local_vitest.to_string_lossy().to_string(),
                            vec![
                                "run".to_string(),
                                "--config".to_string(),
                                vitest_cfg_str,
                                lang_cfg.bridge_file.clone(),
                            ],
                        )
                    } else {
                        let runner_path = prepare_standalone_ts_runner(dir)?;
                        (
                            "node".to_string(),
                            vec![
                                runner_path.to_string_lossy().to_string(),
                                scenario_dir.to_string_lossy().to_string(),
                            ],
                        )
                    }
                } else {
                    let jest_match = format!("<rootDir>/{}", lang_cfg.bridge_file.trim_start_matches('/'));
                    if local_jest.exists() {
                        (
                            local_jest.to_string_lossy().to_string(),
                            vec![
                                "--testMatch".to_string(),
                                jest_match,
                                lang_cfg.bridge_file.clone(),
                            ],
                        )
                    } else {
                        let runner_path = prepare_standalone_ts_runner(dir)?;
                        (
                            "node".to_string(),
                            vec![
                                runner_path.to_string_lossy().to_string(),
                                scenario_dir.to_string_lossy().to_string(),
                            ],
                        )
                    }
                }
            }
            "php" => {
                let has_hydrator_pkg = dir.join("vendor/autotest/phpunit-autotest").exists()
                    || (config.project.hydrator_install == "vendor"
                        && dir.join("tests/_autotest/php/autoload.php").is_file());
                if local_phpunit.exists() && has_hydrator_pkg {
                    (
                        local_phpunit.to_string_lossy().to_string(),
                        vec![lang_cfg.bridge_file.clone()],
                    )
                } else {
                    let runner_path = prepare_standalone_php_runner()?;
                    (
                        "php".to_string(),
                        vec![
                            runner_path.to_string_lossy().to_string(),
                            scenario_dir.to_string_lossy().to_string(),
                        ],
                    )
                }
            }
            _ => continue,
        }
        };

        let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let env_refs: Vec<(&str, &str)> = extra_env_owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        match sandbox_runner.run_command_with_env(&program, &arg_refs, dir, &env_refs) {
            Ok(result) => {
                println!(
                    "  Execution completed in {:?} (exit code: {:?})",
                    result.duration,
                    result.exit_code
                );
                if result.exit_code != Some(0) {
                    let err_output = if !result.stderr.trim().is_empty() {
                        result.stderr.trim()
                    } else {
                        result.stdout.trim()
                    };
                    if !err_output.is_empty() {
                        let preview: String = err_output.lines().take(10).collect::<Vec<_>>().join("\n  ");
                        println!("  Runner output:\n  {}", preview);
                    }
                }
            }
            Err(e) => {
                println!("  Sandbox execution note for {}: {}", lang_name, e);
                if config.sandbox.timeout_ms < 5_000 && e.to_string().contains("timed out") {
                    println!(
                        "  Hint: sandbox.timeout_ms in autotest.toml is {} ms. Increase it (e.g. timeout_ms = 10000).",
                        config.sandbox.timeout_ms
                    );
                }
            }
        }
    }

    // Inspect staged files
    if let Ok(staged_files) = autotest_sandbox::StagingManager::find_staging_files(&scenario_dir) {
        for sf in &staged_files {
            if let Ok(entries) = autotest_sandbox::StagingManager::read_staging(sf) {
                total_staged_entries += entries.len();
                println!("  Staged {} recorded scenarios in {}", entries.len(), sf.display());
            }
        }
    }

    if total_staged_entries > 0 {
        println!(
            "Recorded {} outcomes staged for review. Verify with `autotest verify`.",
            total_staged_entries
        );
    } else {
        println!("No new outcomes were staged.");
    }

    Ok(())
}

pub fn handle_verify(dir: &Path) -> anyhow::Result<()> {
    let config = AutotestConfig::load_from_dir(dir)?;
    let scenario_dir = dir.join(&config.project.scenario_dir);
    let conformance_dir = dir.join("conformance");

    let mut staging_files = Vec::new();
    let mut stale_scenarios = Vec::new();
    let mut total_scenarios = 0u64;
    let mut total_targets = 0u64;

    // Scan both scenario_dir and conformance directories
    let scan_dirs: Vec<std::path::PathBuf> = vec![scenario_dir, conformance_dir]
        .into_iter()
        .filter(|d| d.exists())
        .collect();

    for scan_dir in &scan_dirs {
        // Use StagingManager to find staging files
        let found_staging = autotest_sandbox::StagingManager::find_staging_files(scan_dir)
            .unwrap_or_default();
        staging_files.extend(found_staging);

        for entry in walkdir::WalkDir::new(scan_dir)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if path.is_file() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if name.ends_with(".autotest.json") && !name.contains(".staging.") {
                    let content = fs::read_to_string(path)?;
                    if let Ok(doc) = serde_json::from_str::<ScenarioDocument>(&content) {
                        for target in &doc.targets {
                            total_targets += 1;
                            for scenario in &target.scenarios {
                                total_scenarios += 1;
                                if scenario.stale {
                                    stale_scenarios.push((
                                        path.to_path_buf(),
                                        target.id.clone(),
                                        scenario.name.clone(),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut has_errors = false;
    if !staging_files.is_empty() {
        has_errors = true;
        eprintln!("Verification failed: Unverified staging files found:");
        for sf in &staging_files {
            eprintln!("  - {}", sf.display());
        }
        eprintln!("Hint: Run `autotest approve` to review and merge staged outcomes into primary scenarios.");
    }

    if !stale_scenarios.is_empty() {
        has_errors = true;
        eprintln!("Verification failed: Unresolved stale scenarios found:");
        for (file, target, sc_name) in &stale_scenarios {
            eprintln!("  - {} :: {} ({})", file.display(), target, sc_name);
        }
        eprintln!("Hint: Run `autotest generate --force` or `--force-all` to re-synchronize stale assertions.");
    }

    if has_errors {
        anyhow::bail!("autotest verify failed: please resolve stale assertions or commit verified staging files.");
    }

    println!(
        "autotest verify: All scenarios and staging checks passed cleanly.\n  {} targets, {} scenarios across {} directories",
        total_targets,
        total_scenarios,
        scan_dirs.len()
    );
    Ok(())
}

pub fn handle_approve(dir: &Path, file_filter: Option<&str>) -> anyhow::Result<()> {
    let config = AutotestConfig::load_from_dir(dir)?;
    let scenario_dir = dir.join(&config.project.scenario_dir);

    let staging_files = if let Some(target_file) = file_filter {
        let p = PathBuf::from(target_file);
        let path = if p.is_absolute() { p } else { dir.join(p) };
        if !path.exists() {
            anyhow::bail!("Specified file does not exist: {}", path.display());
        }
        let staging_path = if path.file_name().unwrap_or_default().to_string_lossy().contains(".staging.") {
            path.clone()
        } else {
            autotest_sandbox::StagingManager::staging_path_for(&path)
        };
        if !staging_path.exists() {
            anyhow::bail!("No staging file found for {}", path.display());
        }
        vec![staging_path]
    } else {
        autotest_sandbox::StagingManager::find_staging_files(&scenario_dir)?
    };

    if staging_files.is_empty() {
        println!("No pending staging files found to approve in {}", scenario_dir.display());
        return Ok(());
    }

    let mut total_scenarios = 0;
    let mut total_files = 0;

    for sf in staging_files {
        let count = autotest_sandbox::StagingManager::merge_verified_staging(&sf)?;
        println!("  Approved and merged {} scenario(s) from {}", count, sf.display());
        total_files += 1;
        total_scenarios += count;
    }

    println!(
        "\nSuccessfully approved: {} scenarios merged across {} file(s).",
        total_scenarios, total_files
    );
    Ok(())
}

fn parse_framework_override(raw: &str, src_lower: &str) -> anyhow::Result<TestFramework> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "phpunit" => Ok(TestFramework::PhpUnit),
        "phpunit-legacy" | "phpunit9" => Ok(TestFramework::PhpUnitLegacy),
        "vitest" => Ok(TestFramework::Vitest),
        "jest-ts" => Ok(TestFramework::JestTs),
        "jest-js" => Ok(TestFramework::JestJs),
        "jest" => {
            if src_lower.ends_with(".ts")
                || src_lower.ends_with(".tsx")
                || src_lower.ends_with(".mts")
                || src_lower.ends_with(".cts")
            {
                Ok(TestFramework::JestTs)
            } else {
                Ok(TestFramework::JestJs)
            }
        }
        "node" | "node-test" | "node:test" => Ok(TestFramework::NodeTest),
        other => anyhow::bail!(
            "Unsupported test framework '{}' (expected phpunit, phpunit-legacy, vitest, jest, jest-ts, jest-js, node)",
            other
        ),
    }
}

fn resolve_framework_for_doc(
    config: &AutotestConfig,
    src_file: &str,
    framework_override: Option<&str>,
) -> anyhow::Result<Option<TestFramework>> {
    let lower = src_file.to_ascii_lowercase();
    if let Some(ov) = framework_override {
        return Ok(Some(parse_framework_override(ov, &lower)?));
    }
    if lower.ends_with(".php") {
        let fw = config
            .languages
            .get("php")
            .map(|c| c.test_framework.to_ascii_lowercase())
            .unwrap_or_else(|| "phpunit".to_string());
        return Ok(Some(if fw.contains("legacy") {
            TestFramework::PhpUnitLegacy
        } else {
            TestFramework::PhpUnit
        }));
    }
    if lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".mts")
        || lower.ends_with(".cts")
        || lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".mjs")
        || lower.ends_with(".cjs")
    {
        let fw = config
            .languages
            .get("typescript")
            .or_else(|| config.languages.get("javascript"))
            .map(|c| c.test_framework.to_ascii_lowercase())
            .unwrap_or_else(|| "vitest".to_string());
        if fw == "vitest" {
            return Ok(Some(TestFramework::Vitest));
        }
        if fw == "node" {
            return Ok(Some(TestFramework::NodeTest));
        }
        if lower.ends_with(".ts")
            || lower.ends_with(".tsx")
            || lower.ends_with(".mts")
            || lower.ends_with(".cts")
        {
            return Ok(Some(TestFramework::JestTs));
        }
        return Ok(Some(TestFramework::JestJs));
    }
    Ok(None)
}

pub fn handle_export_tests(
    dir: &Path,
    output_dir: Option<&Path>,
    framework_override: Option<&str>,
    include: &[String],
) -> anyhow::Result<Vec<PathBuf>> {
    let config = AutotestConfig::load_from_dir(dir)?;
    let scenario_dir = dir.join(&config.project.scenario_dir);
    if !scenario_dir.exists() {
        anyhow::bail!("Scenario directory not found: {}", scenario_dir.display());
    }

    let (out_rel_dir, abs_out_override): (String, Option<PathBuf>) = match output_dir {
        Some(p) if p.is_absolute() => {
            if let Ok(stripped) = p.strip_prefix(dir) {
                (stripped.to_string_lossy().replace('\\', "/"), None)
            } else {
                ("tests/generated".to_string(), Some(p.to_path_buf()))
            }
        }
        Some(p) => (p.to_string_lossy().replace('\\', "/"), None),
        None => ("tests/generated".to_string(), None),
    };

    let mut scenario_files = Vec::new();
    for entry in walkdir::WalkDir::new(&scenario_dir)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy();
        if fname.ends_with(".autotest.json") && !fname.ends_with(".autotest.staging.json") {
            scenario_files.push(p.to_path_buf());
        }
    }
    scenario_files.sort();

    let mut written_files = Vec::new();
    let mut total_scenarios = 0usize;

    for sf in scenario_files {
        let content = fs::read_to_string(&sf)?;
        let doc: ScenarioDocument = serde_json::from_str(&content)?;
        if !include.is_empty() {
            let rel_sc = sf
                .strip_prefix(&scenario_dir)
                .unwrap_or(&sf)
                .to_string_lossy()
                .to_string();
            let matched = include.iter().any(|pat| {
                matches_scope_pattern(&doc.source.file, pat) || matches_scope_pattern(&rel_sc, pat)
            });
            if !matched {
                continue;
            }
        }

        let Some(fw) = resolve_framework_for_doc(&config, &doc.source.file, framework_override)? else {
            continue;
        };

        let Some(generated) = TestSuiteGenerator::generate_for_document(&doc, fw, &out_rel_dir) else {
            continue;
        };

        let target_path = if let Some(ref abs_base) = abs_out_override {
            let inner_rel = Path::new(&generated.relative_path)
                .strip_prefix(&out_rel_dir)
                .unwrap_or_else(|_| Path::new(&generated.relative_path));
            abs_base.join(inner_rel)
        } else {
            dir.join(&generated.relative_path)
        };

        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target_path, &generated.content)?;
        total_scenarios += doc.targets.iter().map(|t| t.scenarios.len()).sum::<usize>();
        written_files.push(target_path);
    }

    println!(
        "Exported {} native test file(s) covering {} scenario(s).",
        written_files.len(),
        total_scenarios
    );
    Ok(written_files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_source_roots_handles_pkgs_companions_and_ignores_root_configs() {
        // 1. pkgs/ monorepo (like date-fns) skips docs/dev and sorts deterministically
        let tmp_pkgs = tempfile::tempdir().unwrap();
        let d1 = tmp_pkgs.path();
        fs::create_dir_all(d1.join("pkgs/utc/src")).unwrap();
        fs::create_dir_all(d1.join("pkgs/core/src")).unwrap();
        fs::create_dir_all(d1.join("pkgs/docs")).unwrap();
        fs::create_dir_all(d1.join("pkgs/dev")).unwrap();
        fs::write(d1.join("pkgs/docs/readme.md"), "docs").unwrap();
        let roots_pkgs = detect_source_roots(d1);
        assert_eq!(roots_pkgs, vec!["pkgs/core/src", "pkgs/utc/src"]);

        // 2. renderer + components + assets/js (like bnn-de-templates)
        let tmp_ren = tempfile::tempdir().unwrap();
        let d2 = tmp_ren.path();
        fs::create_dir_all(d2.join("renderer")).unwrap();
        fs::create_dir_all(d2.join("components")).unwrap();
        fs::create_dir_all(d2.join("assets/js")).unwrap();
        fs::write(d2.join("components/Button.ts"), "export const x = 1;").unwrap();
        fs::write(d2.join("assets/js/main.js"), "export function init() {}").unwrap();
        let roots_ren = detect_source_roots(d2);
        assert_eq!(roots_ren, vec!["renderer", "components", "assets/js"]);

        // 3. Config-only root files do not trigger "." fallback
        let tmp_cfg = tempfile::tempdir().unwrap();
        let d3 = tmp_cfg.path();
        fs::write(d3.join("jest.config.js"), "module.exports = {};").unwrap();
        fs::write(d3.join("gulpfile.mjs"), "export default {};").unwrap();
        let roots_cfg = detect_source_roots(d3);
        assert_eq!(roots_cfg, vec!["src"]);
    }
}
