pub mod config;
pub mod coverage_feedback;
pub mod doctor;
pub mod external_extractor;
pub mod language_driver;
pub mod minimizer;
pub mod review;
pub mod test_runner;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use clap::{Parser, Subcommand};
use clinch_core::{
    DependencyGraph, FixtureDeduplicator, MergeMode, ProjectIndex, ScenarioDocument, ScenarioMerger,
    SolverConfig, SolverProfile, SymbolicSolver, TestFramework, TestSuiteGenerator,
};
pub use config::{ClinchConfig, BudgetProfile, EffectiveScope};
pub use test_runner::{handle_test, PhpDriverChoice, TestOptions};

#[derive(Parser, Debug)]
#[command(name = "clinch", version, about = "Deterministic, language-agnostic contract testing engine")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Initialize clinch configuration and scaffold directories
    Init {
        /// Use offline vendored single-file hydrator (default)
        #[arg(long, conflicts_with = "package_manager")]
        vendor: bool,
        /// Use external package-manager hydrators (@clinch/jest / clinch/phpunit) instead of vendoring
        #[arg(long)]
        package_manager: bool,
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
        /// Disable post-record greedy coverage minimization
        #[arg(long)]
        no_minimize: bool,
        /// Use hybrid PCOV + targeted Xdebug branch check for PHP minimization
        #[arg(long)]
        branch_exact: bool,
        /// Restrict generation/recording to files changed since <git-ref> (plus uncommitted edits)
        #[arg(long)]
        changed_since: Option<String>,
        /// Also regenerate transitive dependents of --changed-since files
        #[arg(long)]
        with_dependents: bool,
        /// Force --process-isolation for PHPUnit recording
        #[arg(long)]
        process_isolation: bool,
        /// Mark unlocked un-recordable scenarios as skipped in staging/approval
        #[arg(long)]
        skip_unrecorded: bool,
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
        /// Disable post-record greedy coverage minimization
        #[arg(long)]
        no_minimize: bool,
        /// Use hybrid PCOV + targeted Xdebug branch check for PHP minimization
        #[arg(long)]
        branch_exact: bool,
        /// Force --process-isolation for PHPUnit recording
        #[arg(long)]
        process_isolation: bool,
        /// Mark unlocked un-recordable scenarios as skipped in staging/approval
        #[arg(long)]
        skip_unrecorded: bool,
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
    /// Review pending staged outcomes (.clinch.staging.json) in a compact table
    Review {
        /// Optional specific staging or scenario file to review
        #[arg(long)]
        file: Option<String>,
    },
    /// Approve and merge staged recordings (.clinch.staging.json) into primary scenarios
    Approve {
        /// Optional specific staging or scenario file to approve
        #[arg(long)]
        file: Option<String>,
        /// Interactively review, drop, restore, or lock scenarios before approving
        #[arg(long, short = 'i')]
        interactive: bool,
        /// Mark unrecordable or unrecorded symbolic scenarios as skipped
        #[arg(long)]
        skip_unrecorded: bool,
    },
    /// Run only the Clinch-generated test suite with terminal coverage output
    Test {
        /// Disable code coverage collection
        #[arg(long)]
        no_coverage: bool,
        /// Run exported standalone native test suites instead of the bridge test
        #[arg(long)]
        native: bool,
        /// Directory containing exported native test suites (with --native)
        #[arg(long, default_value = "tests/generated")]
        native_dir: String,
        /// Restrict execution to a specific language (e.g. php, typescript)
        #[arg(long)]
        lang: Option<String>,
        /// PHP coverage driver: auto (pcov then xdebug), pcov, or xdebug
        #[arg(long, default_value = "auto")]
        php_driver: String,
        /// Enable PHP branch/path coverage (uses Xdebug --path-coverage)
        #[arg(long)]
        branch_coverage: bool,
        /// Defer JS/TS coverage include globs to the project's own runner config instead of clinch.toml source_roots
        #[arg(long)]
        project_coverage_scope: bool,
        /// Force PHPUnit --process-isolation
        #[arg(long)]
        process_isolation: bool,
        /// Run only scenarios from a specific scenario file (sets CLINCH_FILE)
        #[arg(long)]
        file: Option<String>,
        /// Run only a specific scenario index within --file (sets CLINCH_INDEX)
        #[arg(long)]
        index: Option<usize>,
    },
    /// Check local toolchain, coverage plugins, hydrators, and project readiness
    Doctor {
        /// Output machine-readable JSON report
        #[arg(long)]
        json: bool,
    },
}

pub fn run_cli(cli: Cli) -> anyhow::Result<()> {
    let current_dir = std::env::current_dir()?;

    match cli.command {
        Commands::Init {
            vendor,
            package_manager,
        } => {
            handle_init_with_options(&current_dir, vendor, package_manager)?;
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
            no_minimize,
            branch_exact,
            changed_since,
            with_dependents,
            process_isolation,
            skip_unrecorded,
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
                    no_minimize,
                    branch_exact,
                    changed_since,
                    with_dependents,
                    process_isolation,
                    skip_unrecorded,
                },
            )?;
        }
        Commands::Record {
            non_interactive,
            coverage_guided,
            max_iterations,
            no_minimize,
            branch_exact,
            process_isolation,
            skip_unrecorded,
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
                    no_minimize,
                    branch_exact,
                    changed_since: None,
                    with_dependents: false,
                    process_isolation,
                    skip_unrecorded,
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
        Commands::Review { file } => {
            review::handle_review(&current_dir, file.as_deref())?;
        }
        Commands::Approve {
            file,
            interactive,
            skip_unrecorded,
        } => {
            if interactive {
                review::handle_approve_interactive(&current_dir, file.as_deref())?;
            } else {
                handle_approve_with_options(&current_dir, file.as_deref(), skip_unrecorded)?;
            }
        }
        Commands::Test {
            no_coverage,
            native,
            native_dir,
            lang,
            php_driver,
            branch_coverage,
            project_coverage_scope,
            process_isolation,
            file,
            index,
        } => {
            let parsed_driver = PhpDriverChoice::from_str_checked(&php_driver)?;
            let opts = TestOptions {
                coverage: !no_coverage,
                native,
                native_dir: PathBuf::from(native_dir),
                lang,
                php_driver: parsed_driver,
                branch_coverage,
                file,
                index,
                project_coverage_scope,
                process_isolation,
            };
            test_runner::handle_test(&current_dir, &opts)?;
        }
        Commands::Doctor { json } => {
            doctor::handle_doctor(&current_dir, json)?;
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
        if dir.join("clinch.toml").is_file() {
            if let Ok(cfg) = ClinchConfig::load_from_dir(dir) {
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
    handle_init_with_options(dir, vendor, false)
}

pub fn handle_init_with_options(
    dir: &Path,
    vendor: bool,
    package_manager: bool,
) -> anyhow::Result<()> {
    let mut config = if dir.join("clinch.toml").exists() {
        ClinchConfig::load_from_dir(dir)?
    } else {
        ClinchConfig::default()
    };
    if package_manager && !vendor {
        config.project.hydrator_install = "package_manager".to_string();
    } else if vendor {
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

    println!("Initialized clinch in {}", dir.display());
    if !detected_names.is_empty() {
        println!("Detected project ecosystems: {}", detected_names.join(", "));
    }
    println!("Configuration written to clinch.toml");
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
    let config = ClinchConfig::load_from_dir(dir)?;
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

/// Writes offline self-contained hydrator runtime files into `tests/_clinch/`.
pub fn scaffold_vendored_hydrators(dir: &Path, config: &ClinchConfig) -> anyhow::Result<()> {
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
pub(crate) fn bridge_code_for(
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
    pub no_minimize: bool,
    pub branch_exact: bool,
    pub changed_since: Option<String>,
    pub with_dependents: bool,
    pub process_isolation: bool,
    pub skip_unrecorded: bool,
}

pub fn resolve_changed_files(dir: &Path, git_ref: &str) -> anyhow::Result<HashSet<String>> {
    use std::process::Command;

    let inside = Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(dir)
        .output();
    match inside {
        Ok(o) if o.status.success() => {}
        Ok(o) => anyhow::bail!(
            "--changed-since requires a git repository ({})",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => anyhow::bail!("Failed to execute git for --changed-since: {}", e),
    }

    let prefix_out = Command::new("git")
        .args(["rev-parse", "--show-prefix"])
        .current_dir(dir)
        .output()?;
    let prefix = String::from_utf8_lossy(&prefix_out.stdout)
        .trim()
        .replace('\\', "/");

    let normalize_git_path = |raw: &str| -> Option<String> {
        let norm = raw.trim().trim_matches('"').replace('\\', "/");
        if norm.is_empty() {
            return None;
        }
        if prefix.is_empty() {
            Some(norm.trim_start_matches("./").to_string())
        } else {
            norm.strip_prefix(&prefix).map(|s| s.to_string())
        }
    };

    let mut changed = HashSet::new();
    let diff_spec = format!("{}...HEAD", git_ref);
    let diff_out = Command::new("git")
        .args(["diff", "--name-only", "--diff-filter=ACMRT", &diff_spec])
        .current_dir(dir)
        .output()?;
    if !diff_out.status.success() {
        let stderr = String::from_utf8_lossy(&diff_out.stderr);
        anyhow::bail!(
            "git diff {} failed (check that ref '{}' exists): {}",
            diff_spec,
            git_ref,
            stderr.trim()
        );
    }
    for line in String::from_utf8_lossy(&diff_out.stdout).lines() {
        if let Some(rel) = normalize_git_path(line) {
            changed.insert(rel);
        }
    }

    let status_out = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(dir)
        .output()?;
    if status_out.status.success() {
        for raw_line in String::from_utf8_lossy(&status_out.stdout).lines() {
            if raw_line.len() < 4 {
                continue;
            }
            let xy = &raw_line[..2];
            if xy.contains('D') {
                continue;
            }
            let path_part = raw_line[3..].trim();
            let actual_path = if let Some((_old, new_p)) = path_part.split_once(" -> ") {
                new_p
            } else {
                path_part
            };
            if let Some(rel) = normalize_git_path(actual_path) {
                changed.insert(rel);
            }
        }
    }

    Ok(changed)
}

fn expand_changed_with_dependents(
    all_docs: &[(PathBuf, ScenarioDocument, EffectiveScope, String)],
    changed: &mut HashSet<String>,
) {
    let mut graph = DependencyGraph::new();
    let mut file_to_keys: HashMap<String, Vec<String>> = HashMap::new();

    for (_sc_path, doc, _scope, rel) in all_docs {
        let mut keys = vec![rel.clone()];
        let mut deps = doc.source.dependencies.clone();
        for target in &doc.targets {
            let cls_part = target
                .id
                .split("::")
                .next()
                .and_then(|s| s.split('.').next())
                .unwrap_or("");
            if !cls_part.is_empty() {
                keys.push(cls_part.to_string());
                if let Some(short) = cls_part.rsplit('\\').next() {
                    if short != cls_part {
                        keys.push(short.to_string());
                    }
                }
            }
            for p in target
                .signature
                .constructor_args
                .iter()
                .chain(target.signature.parameters.iter())
            {
                let ty = p.param_type.trim().trim_start_matches('?');
                if !ty.is_empty() && !matches!(ty.to_ascii_lowercase().as_str(), "string" | "int" | "float" | "bool" | "array" | "object" | "mixed" | "number" | "boolean" | "any" | "unknown" | "void") {
                    deps.entry(ty.to_string()).or_insert_with(|| "ref".to_string());
                    if let Some(short) = ty.rsplit('\\').next() {
                        deps.entry(short.to_string()).or_insert_with(|| "ref".to_string());
                    }
                }
            }
            for imp in &target.signature.implements {
                deps.entry(imp.clone()).or_insert_with(|| "ref".to_string());
                if let Some(short) = imp.rsplit('\\').next() {
                    deps.entry(short.to_string()).or_insert_with(|| "ref".to_string());
                }
            }
        }
        file_to_keys.insert(rel.clone(), keys);
        graph.record_dependencies(rel, deps);
    }

    let mut changed_contracts = HashMap::new();
    for f in changed.iter() {
        changed_contracts.insert(f.clone(), "__changed__".to_string());
        if let Some(keys) = file_to_keys.get(f) {
            for k in keys {
                changed_contracts.insert(k.clone(), "__changed__".to_string());
            }
        }
    }

    let invalidated = graph.find_invalidated_files(&changed_contracts);
    for dep_file in invalidated {
        changed.insert(dep_file);
    }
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
    let config = ClinchConfig::load_from_dir(dir)?;
    let scenario_dir = dir.join(&config.project.scenario_dir);
    fs::create_dir_all(&scenario_dir)?;

    let mode = if opts.force_all {
        MergeMode::ForceAll
    } else if opts.force {
        MergeMode::Force
    } else {
        MergeMode::NonDestructive
    };

    println!("Running clinch generate (mode: {:?})...", mode);

    let mut total_added = 0;
    let mut total_locked = 0;
    let mut all_stale = Vec::new();
    let mut processed_scenario_files: HashSet<PathBuf> = HashSet::new();
    let mut total_source_files = 0;
    let mut total_scanned_files = 0;
    let mut skipped_by_reason: std::collections::BTreeMap<&'static str, Vec<String>> =
        std::collections::BTreeMap::new();

    let solver_base_depth = config.solver.max_depth;
    let solver_base_unroll = config.solver.max_loop_unroll;
    let mut changed_files_opt = opts
        .changed_since
        .as_deref()
        .map(|git_ref| resolve_changed_files(dir, git_ref))
        .transpose()?;

    let mut project_index = ProjectIndex::new();
    project_index.index_bootstrap_files(dir);
    let mut all_extracted_docs: Vec<(PathBuf, ScenarioDocument, EffectiveScope, String)> = Vec::new();
    let mut pending_docs: Vec<(PathBuf, ScenarioDocument, EffectiveScope)> = Vec::new();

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
                    clinch_core::LangId::TypeScript | clinch_core::LangId::JavaScript
                ) {
                    clinch_ts_precheck::TsPrecheckExtractor::index_project_metadata(
                        &mut project_index,
                        &rel_path_str,
                        &content,
                    );
                } else if profile.id == clinch_core::LangId::Php {
                    clinch_php_extractor::PhpExtractor::index_project_metadata(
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

                let norm_rel_path = rel_path_str.replace('\\', "/");
                let eff_scope = config.resolve_scope_for_path(&norm_rel_path);
                let excluded_by_scope_cfg = eff_scope.profile == BudgetProfile::Disabled;
                let excluded_by_changed = changed_files_opt
                    .as_ref()
                    .is_some_and(|set| !set.contains(&norm_rel_path));
                let excluded_by_filter = (!effective_includes.is_empty()
                    && !effective_includes.iter().any(|pat| matches_scope_pattern(&rel_path_str, pat)))
                    || effective_excludes.iter().any(|pat| matches_scope_pattern(&rel_path_str, pat));

                let defer_for_dependents = opts.with_dependents
                    && changed_files_opt.is_some()
                    && excluded_by_changed
                    && !excluded_by_scope_cfg
                    && !excluded_by_filter;

                // Scope filtering
                let out_of_scope = excluded_by_scope_cfg
                    || (excluded_by_changed && !defer_for_dependents)
                    || excluded_by_filter;
                if out_of_scope {
                    // Always index contracts & metadata for cross-file synthesis even when out of scope
                    if !content.starts_with("#!") {
                        if let Some(ref mut client) = primary_rpc_client {
                            if let Ok((ext_doc, maybe_meta)) = client.extract_file_with_metadata(&rel_path_str, &content) {
                                if let Some(ref ext_meta) = maybe_meta {
                                    project_index.ingest_external_metadata(&rel_path_str, &profile, ext_meta);
                                }
                                project_index.index_document(&ext_doc);
                            }
                        } else if matches!(
                            profile.id,
                            clinch_core::LangId::TypeScript | clinch_core::LangId::JavaScript
                        ) {
                            if let Ok(ext_doc) = clinch_ts_precheck::TsPrecheckExtractor::extract_source(&rel_path_str, &content) {
                                project_index.index_document(&ext_doc);
                            }
                        } else if profile.is_php() {
                            if let Ok(ext_doc) = clinch_php_extractor::PhpExtractor::extract_source(&rel_path_str, &content) {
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
                    clinch_core::LangId::TypeScript | clinch_core::LangId::JavaScript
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
                    clinch_ts_precheck::TsPrecheckExtractor::extract_source(&rel_path_str, &content)
                        .map_err(|e| anyhow::anyhow!("{}", e))
                } else if is_php {
                    clinch_php_extractor::PhpExtractor::extract_source(&rel_path_str, &content)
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

                project_index.index_document(&extracted_doc);

                let scenario_filename = if root == "."
                    || root.starts_with("packages/")
                    || root.starts_with("pkgs/")
                    || roots_to_scan.len() > 1
                {
                    format!("{}.clinch.json", rel_path.with_extension("").display())
                } else {
                    let rel_from_root = path.strip_prefix(&root_path).unwrap_or(rel_path);
                    let rel_without_ext = rel_from_root.with_extension("");
                    format!("{}.clinch.json", rel_without_ext.display())
                };
                let target_scenario_path = scenario_dir.join(scenario_filename);
                if opts.with_dependents && changed_files_opt.is_some() {
                    all_extracted_docs.push((
                        target_scenario_path,
                        extracted_doc,
                        eff_scope,
                        norm_rel_path,
                    ));
                } else {
                    total_source_files += 1;
                    pending_docs.push((target_scenario_path, extracted_doc, eff_scope));
                }
            }
        }
    }

    if opts.with_dependents {
        if let Some(ref mut changed_set) = changed_files_opt {
            expand_changed_with_dependents(&all_extracted_docs, changed_set);
            for (sc_path, doc, eff_scope, rel) in all_extracted_docs {
                if changed_set.contains(&rel) {
                    total_source_files += 1;
                    pending_docs.push((sc_path, doc, eff_scope));
                } else {
                    skipped_by_reason
                        .entry("excluded by scope filter")
                        .or_default()
                        .push(rel);
                }
            }
        }
    }

    // Pass 2: Solve all buffered documents with cross-file ProjectIndex
    let mut generated_scenario_paths: Vec<PathBuf> = Vec::new();
    for (target_scenario_path, mut extracted_doc, eff_scope) in pending_docs {
        if let Some(parent) = target_scenario_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let existing_doc = if target_scenario_path.exists() {
            let existing_content = fs::read_to_string(&target_scenario_path)?;
            serde_json::from_str::<ScenarioDocument>(&existing_content).ok()
        } else {
            None
        };

        let solver_profile = match eff_scope.profile {
            BudgetProfile::Smoke => SolverProfile::Smoke,
            BudgetProfile::Exhaustive => SolverProfile::Exhaustive,
            BudgetProfile::Standard | BudgetProfile::Disabled => SolverProfile::Standard,
        };
        let file_solver = SymbolicSolver::new(SolverConfig {
            max_depth: solver_base_depth,
            max_loop_unroll: solver_base_unroll,
            max_scenarios_per_target: eff_scope.max_scenarios_per_target.max(1),
            profile: solver_profile,
        });
        file_solver.solve_document_with_index(&mut extracted_doc, &project_index);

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
        generated_scenario_paths.push(target_scenario_path.clone());
        if let Ok(canonical) = target_scenario_path.canonicalize() {
            processed_scenario_files.insert(canonical);
        } else {
            processed_scenario_files.insert(target_scenario_path.clone());
        }
    }

    // 2. Also re-evaluate any pre-existing orphan IR-only scenarios not backed by a source file
    let is_filtered_run = !opts.include.is_empty()
        || !opts.exclude.is_empty()
        || opts.changed_since.is_some()
        || !config.scopes.is_empty();
    let default_solver = SymbolicSolver::new(SolverConfig {
        max_depth: solver_base_depth,
        max_loop_unroll: solver_base_unroll,
        max_scenarios_per_target: config.solver.max_scenarios_per_target.unwrap_or(28).max(1),
        profile: match config.solver.profile.unwrap_or(BudgetProfile::Standard) {
            BudgetProfile::Smoke => SolverProfile::Smoke,
            BudgetProfile::Exhaustive => SolverProfile::Exhaustive,
            BudgetProfile::Standard | BudgetProfile::Disabled => SolverProfile::Standard,
        },
    });
    if !is_filtered_run && scenario_dir.exists() {
        for entry in walkdir::WalkDir::new(&scenario_dir)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("json") {
                let filename = path.file_name().unwrap().to_string_lossy();
                if filename.ends_with(".clinch.json") && !filename.contains(".staging.") {
                    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
                    if processed_scenario_files.contains(&canonical) {
                        continue;
                    }

                    let content = fs::read_to_string(path)?;
                    if let Ok(existing_doc) = serde_json::from_str::<ScenarioDocument>(&content) {
                        if !existing_doc.source.file.is_empty()
                            && dir.join(&existing_doc.source.file).is_file()
                        {
                            continue;
                        }
                        let mut generated_doc = existing_doc.clone();

                        for target in &mut generated_doc.targets {
                            let new_scenarios = default_solver.solve_target(target);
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
        let is_scoped_record = !opts.include.is_empty()
            || !opts.exclude.is_empty()
            || opts.changed_since.is_some()
            || !config.scopes.is_empty();
        let scoped_slice = is_scoped_record.then_some(generated_scenario_paths.as_slice());
        let any_scope_minimizes = config.minimization.enabled
            || config
                .scopes
                .iter()
                .any(|s| s.minimize == Some(true));
        let rec_opts = RecordOptions {
            minimize: !opts.no_minimize && any_scope_minimizes,
            branch_exact: opts.branch_exact
                || config.minimization.php_driver.eq_ignore_ascii_case("hybrid"),
            process_isolation: opts.process_isolation,
            skip_unrecorded: opts.skip_unrecorded || config.project.skip_unrecorded,
        };
        let _ = handle_record_execution_with_options(dir, &config, scoped_slice, &rec_opts)?;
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
    ("Loader.php", include_str!("../../../adapters/hydrators/phpunit-clinch/src/Loader.php")),
    ("DtoHydrator.php", include_str!("../../../adapters/hydrators/phpunit-clinch/src/DtoHydrator.php")),
    ("MockBinder.php", include_str!("../../../adapters/hydrators/phpunit-clinch/src/MockBinder.php")),
    ("TargetInvoker.php", include_str!("../../../adapters/hydrators/phpunit-clinch/src/TargetInvoker.php")),
    ("OutcomeAsserter.php", include_str!("../../../adapters/hydrators/phpunit-clinch/src/OutcomeAsserter.php")),
    ("RecorderHook.php", include_str!("../../../adapters/hydrators/phpunit-clinch/src/RecorderHook.php")),
    ("SeamController.php", include_str!("../../../adapters/hydrators/phpunit-clinch/src/SeamController.php")),
    ("ClinchHydrator.php", include_str!("../../../adapters/hydrators/phpunit-clinch/src/ClinchHydrator.php")),
];

pub(crate) const EMBEDDED_JS_HYDRATOR_FILES: &[(&str, &str)] = &[
    ("Loader.js", include_str!("../../../adapters/hydrators/jest-clinch/src/Loader.js")),
    ("DtoHydrator.js", include_str!("../../../adapters/hydrators/jest-clinch/src/DtoHydrator.js")),
    ("MockBinder.js", include_str!("../../../adapters/hydrators/jest-clinch/src/MockBinder.js")),
    ("TargetInvoker.js", include_str!("../../../adapters/hydrators/jest-clinch/src/TargetInvoker.js")),
    ("OutcomeAsserter.js", include_str!("../../../adapters/hydrators/jest-clinch/src/OutcomeAsserter.js")),
    ("RecorderHook.js", include_str!("../../../adapters/hydrators/jest-clinch/src/RecorderHook.js")),
    ("SeamController.js", include_str!("../../../adapters/hydrators/jest-clinch/src/SeamController.js")),
    ("ModuleStubber.js", include_str!("../../../adapters/hydrators/jest-clinch/src/ModuleStubber.js")),
    ("index.js", include_str!("../../../adapters/hydrators/jest-clinch/src/index.js")),
    ("index.d.ts", include_str!("../../../adapters/hydrators/jest-clinch/src/index.d.ts")),
    ("module-stub.cjs", include_str!("../../../adapters/hydrators/jest-clinch/src/module-stub.cjs")),
];

pub(crate) fn prepare_standalone_php_runner() -> anyhow::Result<PathBuf> {
    let runner_dir = std::env::temp_dir().join(format!("clinch-php-runner-{}", std::process::id()));
    fs::create_dir_all(&runner_dir)?;

    for (name, content) in EMBEDDED_PHP_HYDRATOR_FILES {
        fs::write(runner_dir.join(name), content)?;
    }

    let runner_script = r#"<?php
declare(strict_types=1);

$projectDir = getcwd();

if (($argv[1] ?? '') === '--xdebug-branches' && isset($argv[2], $argv[3])) {
    $manifestPath = $argv[2];
    $outputPath = $argv[3];
    $manifest = json_decode((string)file_get_contents($manifestPath), true);
    $merged = [];
    if (is_array($manifest) && function_exists('proc_open')) {
        $childEnv = getenv();
        if (!is_array($childEnv)) {
            $childEnv = [];
        }
        $childEnv['XDEBUG_MODE'] = 'coverage';
        foreach ($manifest as $item) {
            $scFile = (string)($item['scenario_file'] ?? '');
            $srcFile = (string)($item['source_file'] ?? '');
            $targetsJson = json_encode($item['targets'] ?? [], JSON_UNESCAPED_SLASHES) ?: '{}';
            if ($scFile === '' || $srcFile === '') continue;
            $tmpOut = tempnam(sys_get_temp_dir(), 'clinch_xdbg_') . '.json';
            $desc = [0 => ['pipe', 'r'], 1 => ['pipe', 'w'], 2 => ['pipe', 'w']];
            $proc = @proc_open(
                [PHP_BINARY, '-d', 'pcov.enabled=0', __FILE__, '--xdebug-single', $scFile, $srcFile, $targetsJson, $tmpOut],
                $desc,
                $pipes,
                $projectDir,
                $childEnv
            );
            if (is_resource($proc)) {
                fclose($pipes[0]);
                stream_set_blocking($pipes[1], false);
                stream_set_blocking($pipes[2], false);
                $deadline = microtime(true) + 20.0;
                while (microtime(true) < $deadline) {
                    $st = proc_get_status($proc);
                    stream_get_contents($pipes[1]);
                    stream_get_contents($pipes[2]);
                    if (!$st['running']) break;
                    usleep(10000);
                }
                $st = proc_get_status($proc);
                if ($st['running']) {
                    proc_terminate($proc, 9);
                }
                fclose($pipes[1]);
                fclose($pipes[2]);
                proc_close($proc);
            }
            if (is_file($tmpOut)) {
                $childMap = json_decode((string)file_get_contents($tmpOut), true);
                if (is_array($childMap)) {
                    foreach ($childMap as $k => $v) {
                        $merged[$scFile . '::' . $k] = $v;
                    }
                }
                @unlink($tmpOut);
            }
        }
    }
    file_put_contents($outputPath, json_encode($merged, JSON_UNESCAPED_SLASHES));
    exit(0);
}

if (($argv[1] ?? '') === '--xdebug-single' && isset($argv[2], $argv[3], $argv[4], $argv[5])) {
    $scFile = $argv[2];
    $srcFileArg = $argv[3];
    $absSrc = realpath($srcFileArg);
    if ($absSrc === false) {
        $absSrc = realpath($projectDir . '/' . ltrim($srcFileArg, '/'));
    }
    if ($absSrc !== false && function_exists('xdebug_set_filter') && defined('XDEBUG_FILTER_CODE_COVERAGE') && defined('XDEBUG_PATH_INCLUDE')) {
        xdebug_set_filter(XDEBUG_FILTER_CODE_COVERAGE, XDEBUG_PATH_INCLUDE, [$absSrc]);
    }
}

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
require_once __DIR__ . '/ClinchHydrator.php';

$hydrator = new \Clinch\Hydrator\ClinchHydrator();
$dummyTestCase = new class {
    public function assertEquals($expected, $actual): void {}
};

if (($argv[1] ?? '') === '--xdebug-single' && isset($argv[2], $argv[3], $argv[4], $argv[5])) {
    $scFile = $argv[2];
    $targetsFilter = json_decode($argv[4], true);
    $outJson = $argv[5];
    if (is_file($scFile) && is_array($targetsFilter)) {
        $data = json_decode((string)file_get_contents($scFile), true);
        if (is_array($data)) {
            $sourceFile = $data['source']['file'] ?? null;
            if ($sourceFile) {
                $fullSource = $projectDir . '/' . ltrim($sourceFile, '/');
                if (file_exists($fullSource)) {
                    require_once $fullSource;
                }
            }
            foreach ($data['targets'] ?? [] as $target) {
                $tid = (string)($target['id'] ?? '');
                if (!isset($targetsFilter[$tid]) || !is_array($targetsFilter[$tid])) continue;
                $wanted = array_flip($targetsFilter[$tid]);
                foreach ($target['scenarios'] ?? [] as $scenario) {
                    $sName = (string)($scenario['name'] ?? '');
                    if (!isset($wanted[$sName])) continue;
                    try {
                        $hydrator->executeScenario($scFile, $scenario, $dummyTestCase, [
                            'record' => true,
                            'target_id' => $tid,
                            'xdebug_branches' => true,
                            'xdebug_out' => $outJson,
                        ]);
                    } catch (\Throwable) {
                    }
                }
            }
        }
    }
    exit(0);
}

$recordFile = static function (string $path, \Clinch\Hydrator\ClinchHydrator $hydrator, object $dummyTestCase, string $projectDir, int &$recordedCount, int &$errorCount): void {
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
                fwrite(STDERR, "[clinch] {$target['id']} :: {$scenario['name']}: {$e->getMessage()}\n");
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
        \Clinch\Hydrator\ClinchHydrator::flushStaging();
    }
    echo "Recorded {$recordedCount} scenarios ({$errorCount} errors)\n";
    exit(0);
}

$scenarioDir = $argv[1] ?? ($projectDir . '/tests/scenarios');
$scenarioFiles = [];
$filesManifest = getenv('CLINCH_FILES');
$singleFileFilter = getenv('CLINCH_FILE');
if ($filesManifest !== false && $filesManifest !== '' && is_file($filesManifest)) {
    $lines = file($filesManifest, FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES) ?: [];
    $seen = [];
    foreach ($lines as $rawLine) {
        $line = trim($rawLine);
        if ($line === '') continue;
        $candidates = [$line, $projectDir . '/' . ltrim($line, '/'), $scenarioDir . '/' . ltrim($line, '/')];
        foreach ($candidates as $cand) {
            if (is_file($cand)) {
                $resolved = realpath($cand) ?: $cand;
                if (!isset($seen[$resolved])) {
                    $seen[$resolved] = true;
                    $scenarioFiles[] = $resolved;
                }
                break;
            }
        }
    }
    sort($scenarioFiles);
} elseif ($singleFileFilter !== false && $singleFileFilter !== '') {
    $candidates = [$singleFileFilter, $projectDir . '/' . ltrim($singleFileFilter, '/'), $scenarioDir . '/' . ltrim($singleFileFilter, '/')];
    foreach ($candidates as $cand) {
        if (is_file($cand)) {
            $scenarioFiles[] = realpath($cand) ?: $cand;
            break;
        }
    }
} else {
    if (!is_dir($scenarioDir)) {
        fwrite(STDERR, "Scenario directory not found: {$scenarioDir}\n");
        exit(1);
    }
    $iterator = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($scenarioDir));
    foreach ($iterator as $file) {
        if (!$file->isFile()) continue;
        $path = $file->getPathname();
        if (!str_ends_with($path, '.clinch.json') || str_ends_with($path, '.staging.json')) {
            continue;
        }
        $scenarioFiles[] = $path;
    }
    sort($scenarioFiles);
}

$canProcOpen = function_exists('proc_open');
foreach ($scenarioFiles as $path) {
    if ($canProcOpen) {
        $desc = [0 => ['pipe', 'r'], 1 => ['pipe', 'w'], 2 => ['pipe', 'w']];
        $cmd = [PHP_BINARY];
        if (getenv('CLINCH_COVERAGE') === '1') {
            $cmd[] = '-d';
            $cmd[] = 'pcov.enabled=1';
            $cmd[] = '-d';
            $cmd[] = 'xdebug.mode=off';
        }
        $cmd[] = __FILE__;
        $cmd[] = '--single';
        $cmd[] = $path;
        $proc = @proc_open($cmd, $desc, $pipes, $projectDir);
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
\Clinch\Hydrator\ClinchHydrator::flushStaging();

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
        if path.is_file() && path.to_string_lossy().ends_with(".clinch.json") {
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
    let hydrator_dir = std::env::temp_dir().join(format!("clinch-js-hydrator-{}", std::process::id()));
    fs::create_dir_all(&hydrator_dir)?;

    for (name, content) in EMBEDDED_JS_HYDRATOR_FILES {
        fs::write(hydrator_dir.join(name), content)?;
    }

    Ok(hydrator_dir.join("index.js"))
}

fn prepare_standalone_ts_runner(dir: &Path) -> anyhow::Result<PathBuf> {
    let vendored_js = dir.join("tests/_clinch/js/index.js");
    let js_hydrator = if vendored_js.is_file() {
        vendored_js
    } else {
        prepare_embedded_js_hydrator()?
    };
    let runner_dir = std::env::temp_dir().join(format!("clinch-ts-runner-{}", std::process::id()));
    fs::create_dir_all(&runner_dir)?;
    fs::write(
        runner_dir.join("package.json"),
        "{\"name\":\"clinch-ts-runner\",\"private\":true,\"type\":\"commonjs\"}\n",
    )?;
    let hydrator_str = serde_json::to_string(&js_hydrator.to_string_lossy().to_string())?;
    let runner_script = format!(
        r#"const fs = require('node:fs');
const path = require('node:path');
const {{ executeClinchScenario, flushAllRecordings, ModuleStubber }} = require({hydrator_str});

const projectDir = process.cwd();
ModuleStubber.install({{ projectRoot: projectDir, registerTs: true }});

function collectFiles(dir) {{
  const filesManifest = process.env.CLINCH_FILES || '';
  if (filesManifest && fs.existsSync(filesManifest)) {{
    const seen = new Set();
    const out = [];
    for (const rawLine of fs.readFileSync(filesManifest, 'utf8').split(/\r?\n/)) {{
      const line = rawLine.trim();
      if (!line) continue;
      const candidates = [line, path.resolve(projectDir, line), path.resolve(dir, line)];
      const found = candidates.find(c => fs.existsSync(c) && fs.statSync(c).isFile());
      if (found) {{
        const resolved = path.resolve(found);
        if (!seen.has(resolved)) {{
          seen.add(resolved);
          out.push(resolved);
        }}
      }}
    }}
    out.sort();
    return out;
  }}
  const singleFile = process.env.CLINCH_FILE || '';
  if (singleFile) {{
    const candidates = [singleFile, path.resolve(projectDir, singleFile), path.resolve(dir, singleFile)];
    const found = candidates.find(c => fs.existsSync(c) && fs.statSync(c).isFile());
    return found ? [path.resolve(found)] : [];
  }}
  const out = [];
  if (!fs.existsSync(dir)) return out;
  const walk = (d) => {{
    for (const ent of fs.readdirSync(d, {{ withFileTypes: true }})) {{
      const p = path.join(d, ent.name);
      if (ent.isDirectory()) walk(p);
      else if (ent.isFile() && ent.name.endsWith('.clinch.json') && !ent.name.endsWith('.staging.json')) out.push(p);
    }}
  }};
  walk(dir);
  out.sort();
  return out;
}}

(async () => {{
  const scenarioDir = process.argv[2] || path.join(projectDir, 'tests/scenarios');
  const verifyMode = process.argv.includes('--verify');
  const record = !verifyMode && Boolean(process.env.CLINCH_RECORD || true);
  let passed = 0, failed = 0, total = 0;
  for (const file of collectFiles(scenarioDir)) {{
    const doc = JSON.parse(fs.readFileSync(file, 'utf8'));
    const srcFile = ((doc.source && doc.source.file) || '').toLowerCase();
    if (srcFile && !/\.(?:[mc]?[jt]sx?)$/.test(srcFile)) continue;
    for (const target of doc.targets || []) {{
      for (const sc of target.scenarios || []) {{
        total++;
        try {{
          await executeClinchScenario(file, {{ ...sc, $target_id: target.id }}, {{ record }});
          passed++;
        }} catch (err) {{
          failed++;
          console.error(`FAIL [${{target.id}} :: ${{sc.name}}]: ${{err && err.message ? err.message : err}}`);
        }}
      }}
    }}
  }}
  flushAllRecordings();
  const stubbed = ModuleStubber.getStubbedModules();
  console.log(`Clinch TS runner: ${{passed}}/${{total}} passed, ${{failed}} failed (stubbed modules: ${{stubbed.length}})`);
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
    if dir.join("node_modules/@clinch/jest/package.json").is_file() {
        return Ok(None);
    }
    let vendored_js = dir.join("tests/_clinch/js/index.js");
    if vendored_js.is_file() {
        return Ok(Some(vendored_js.canonicalize().unwrap_or(vendored_js)));
    }
    Ok(Some(prepare_embedded_js_hydrator()?))
}

pub(crate) fn build_vitest_alias_entries(dir: &Path) -> anyhow::Result<(String, String)> {
    if let Some(hydrator_path) = resolve_js_hydrator_alias_path(dir)? {
        let escaped = serde_json::to_string(&hydrator_path.to_string_lossy().to_string())?;
        Ok((
            format!(r#""@clinch/jest": {}"#, escaped),
            format!(r#", {{ find: "@clinch/jest", replacement: {} }}"#, escaped),
        ))
    } else {
        Ok((String::new(), String::new()))
    }
}

fn prepare_vitest_bridge_config(
    dir: &Path,
    lang_cfg: &config::LanguageConfig,
) -> anyhow::Result<PathBuf> {
    let config_path = std::env::temp_dir().join(format!("clinch.vitest.{}.config.mjs", std::process::id()));
    let escaped_bridge = serde_json::to_string(&lang_cfg.bridge_file)?;

    // Ensure @clinch/jest resolves even if not installed (prefer vendored copy if present)
    let (alias_entry, mut array_alias) = build_vitest_alias_entries(dir)?;
    let stub_alias_items = test_runner::build_vitest_stub_alias_items(dir, &lang_cfg.stub_modules)?;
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
        .map(|name| dir.join(name))
        .find(|p| p.is_file());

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
  const baseResolve = base.resolve || {{}};
  const baseAlias = baseResolve.alias || {{}};
  const existingInclude = Array.isArray(baseTest.include) ? baseTest.include : [];
{alias_merge_js}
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
            alias_merge_js = alias_merge_js
        )
    } else {
        let no_cfg_alias = if stub_alias_items.is_empty() {
            format!("{{ {alias_entry} }}")
        } else {
            format!("[ {} ]", array_alias.trim_start_matches(", "))
        };
        format!(
            "export default {{\n  resolve: {{\n    alias: {no_cfg_alias},\n  }},\n  test: {{\n    include: [{escaped_bridge}],\n  }},\n}};\n",
            no_cfg_alias = no_cfg_alias,
            escaped_bridge = escaped_bridge
        )
    };

    fs::write(&config_path, content)?;
    Ok(config_path)
}

#[derive(Debug, Clone, Default)]
pub struct RecordOptions {
    pub minimize: bool,
    pub branch_exact: bool,
    pub process_isolation: bool,
    pub skip_unrecorded: bool,
}

pub fn handle_record_execution(dir: &Path, config: &ClinchConfig) -> anyhow::Result<()> {
    let rec_opts = RecordOptions {
        minimize: config.minimization.enabled,
        branch_exact: config
            .minimization
            .php_driver
            .eq_ignore_ascii_case("hybrid"),
        process_isolation: false,
        skip_unrecorded: config.project.skip_unrecorded,
    };
    let _ = handle_record_execution_with_options(dir, config, None, &rec_opts)?;
    Ok(())
}

fn scenario_file_matches_language(
    path: &Path,
    lang_name: &str,
    lang_cfg: &config::LanguageConfig,
) -> bool {
    let driver_opt = language_driver::LanguageRegistry::driver_for(lang_name);
    if let Ok(content) = fs::read_to_string(path) {
        if let Ok(doc) = serde_json::from_str::<ScenarioDocument>(&content) {
            let src = &doc.source.file;
            if !lang_cfg.extensions.is_empty() {
                return language_driver::source_file_matches_extensions(src, &lang_cfg.extensions);
            } else if let Some(driver) = driver_opt {
                return driver.matches_source_file(src);
            }
        }
    }
    false
}

fn collect_record_scenario_files(
    dir: &Path,
    config: &ClinchConfig,
    scoped_files: Option<&[PathBuf]>,
) -> Vec<PathBuf> {
    let scenario_dir = dir.join(&config.project.scenario_dir);
    let mut files = Vec::new();
    if let Some(scoped) = scoped_files {
        for f in scoped {
            if f.is_file() {
                files.push(f.clone());
            }
        }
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
    files
}

fn unix_timestamp_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{}", secs)
}

fn stage_unrecorded_as_skip(
    dir: &Path,
    config: &ClinchConfig,
    scoped_files: Option<&[PathBuf]>,
) -> anyhow::Result<usize> {
    let scenario_files = collect_record_scenario_files(dir, config, scoped_files);
    let mut skipped_added = 0usize;
    let now = unix_timestamp_iso();
    for sc_path in scenario_files {
        let Ok(raw) = fs::read_to_string(&sc_path) else {
            continue;
        };
        let Ok(doc) = serde_json::from_str::<ScenarioDocument>(&raw) else {
            continue;
        };
        let st_path = clinch_sandbox::StagingManager::staging_path_for(&sc_path);
        let mut entries = if st_path.is_file() {
            clinch_sandbox::StagingManager::read_staging(&st_path).unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut modified = false;
        let mut existing_keys: HashSet<(String, String)> = HashSet::new();
        for e in &mut entries {
            existing_keys.insert((e.target.clone(), e.scenario.clone()));
            if e.status.as_deref() == Some("unrecordable") {
                e.status = Some("skip".to_string());
                skipped_added += 1;
                modified = true;
            }
        }
        for target in &doc.targets {
            for sc in &target.scenarios {
                let key = (target.id.clone(), sc.name.clone());
                if sc.mode == clinch_core::ScenarioMode::SymbolicContract
                    && !sc.locked
                    && !sc.skipped
                    && !existing_keys.contains(&key)
                {
                    entries.push(clinch_sandbox::StagingEntry {
                        target: target.id.clone(),
                        scenario: sc.name.clone(),
                        recorded_at: now.clone(),
                        mode: "unrecordable".to_string(),
                        expected: serde_json::json!({ "outcome": "no_crash" }),
                        status: Some("skip".to_string()),
                        skip_reason: Some("unrecorded_in_sandbox".to_string()),
                        ..Default::default()
                    });
                    skipped_added += 1;
                    modified = true;
                }
            }
        }
        if modified && !entries.is_empty() {
            clinch_sandbox::StagingManager::write_staging(&st_path, &entries)?;
        }
    }
    Ok(skipped_added)
}

fn prepare_jest_record_config(
    dir: &Path,
    lang_cfg: &config::LanguageConfig,
) -> anyhow::Result<Option<PathBuf>> {
    let abs_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let user_cfg = test_runner::detect_jest_user_config(&abs_dir);
    if matches!(user_cfg, test_runner::JestUserConfig::TypeScript(_)) {
        return Ok(None);
    }
    let need_wrapper = !lang_cfg.stub_modules.is_empty()
        || lang_cfg.jest_diagnostics != Some(true)
        || jest_config_has_projects(dir);
    if !need_wrapper {
        return Ok(None);
    }
    let content = test_runner::build_ephemeral_jest_config(
        dir,
        lang_cfg,
        &test_runner::SuiteTarget::Bridge(lang_cfg.bridge_file.clone()),
        false,
        true,
        Path::new(""),
        &user_cfg,
    )?;
    let cfg_path = std::env::temp_dir().join(format!("clinch.jest.record.{}.config.cjs", std::process::id()));
    fs::write(&cfg_path, content)?;
    Ok(Some(cfg_path))
}

fn log_sandbox_result(lang_name: &str, res: Result<clinch_sandbox::SandboxResult, clinch_sandbox::SandboxError>, config: &ClinchConfig) -> Option<clinch_sandbox::SandboxResult> {
    match res {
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
            Some(result)
        }
        Err(e) => {
            println!("  Sandbox execution note for {}: {}", lang_name, e);
            if config.sandbox.timeout_ms < 5_000 && e.to_string().contains("timed out") {
                println!(
                    "  Hint: sandbox.timeout_ms in clinch.toml is {} ms. Increase it (e.g. timeout_ms = 10000).",
                    config.sandbox.timeout_ms
                );
            }
            None
        }
    }
}

pub fn handle_record_execution_with_options(
    dir: &Path,
    config: &ClinchConfig,
    scoped_files: Option<&[PathBuf]>,
    opts: &RecordOptions,
) -> anyhow::Result<Vec<PathBuf>> {
    println!("\nRecording execution outcomes in OS sandbox...");
    let sandbox_runner = clinch_sandbox::SandboxRunner::new(clinch_sandbox::SandboxConfig {
        mode: config.sandbox.mode.clone(),
        timeout_ms: config.sandbox.timeout_ms.max(600_000),
        block_network: config.sandbox.block_network,
        allow_temp_fs_only: config.sandbox.allow_temp_fs_only,
    });

    if config.project.hydrator_install == "vendor" {
        scaffold_vendored_hydrators(dir, config)?;
    }

    let scenario_dir = dir.join(&config.project.scenario_dir);
    let mut total_staged_entries = 0;

    let manifest_path: Option<PathBuf> = if let Some(files) = scoped_files {
        if files.is_empty() {
            println!("No scoped scenario files to record.");
            return Ok(Vec::new());
        }
        let mpath = std::env::temp_dir().join(format!("clinch-files-{}.txt", std::process::id()));
        let mut lines = Vec::new();
        for f in files {
            let abs = if f.is_absolute() { f.clone() } else { dir.join(f) };
            let resolved = abs.canonicalize().unwrap_or(abs);
            lines.push(resolved.to_string_lossy().to_string());
        }
        fs::write(&mpath, lines.join("\n"))?;
        Some(mpath)
    } else {
        None
    };

    for (lang_name, lang_cfg) in &config.languages {
        if !should_run_language_cfg(dir, lang_name, lang_cfg) {
            continue;
        }
        let has_matching_scenarios = if let Some(files) = scoped_files {
            files
                .iter()
                .any(|f| scenario_file_matches_language(f, lang_name, lang_cfg))
        } else {
            has_scenarios_for_language(&scenario_dir, lang_name, lang_cfg)
        };
        if !has_matching_scenarios {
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

        if let Err(e) = doctor::preflight_check_for_lang(dir, lang_name, lang_cfg, false, false) {
            anyhow::bail!("{}", e);
        }

        println!("Running {} test runner in sandbox (record mode)...", lang_name);

        let local_vitest = dir.join("node_modules/.bin/vitest");
        let local_jest = dir.join("node_modules/.bin/jest");
        let local_phpunit = dir.join("vendor/bin/phpunit");
        let mut extra_env_owned: Vec<(String, String)> = vec![
            ("CLINCH_RECORD".to_string(), "1".to_string()),
            ("CLINCH_BATCH_STAGING".to_string(), "1".to_string()),
        ];
        if opts.minimize {
            extra_env_owned.push(("CLINCH_COVERAGE".to_string(), "1".to_string()));
            if lang_name == "php" {
                extra_env_owned.push(("XDEBUG_MODE".to_string(), "off".to_string()));
            }
        }
        if let Some(ref mpath) = manifest_path {
            extra_env_owned.push((
                "CLINCH_FILES".to_string(),
                mpath.to_string_lossy().to_string(),
            ));
        }

        let mut custom_php_split_ran = false;
        let mut temp_jest_cfg: Option<PathBuf> = None;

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
                        let vendored_js = dir.join("tests/_clinch/js/index.js");
                        let js_hydrator = if config.project.hydrator_install == "vendor" && vendored_js.is_file() {
                            vendored_js
                        } else {
                            prepare_embedded_js_hydrator()?
                        };
                        extra_env_owned.push((
                            "CLINCH_JS_HYDRATOR".to_string(),
                            js_hydrator.to_string_lossy().to_string(),
                        ));
                        (
                            "node".to_string(),
                            vec!["--test".to_string(), lang_cfg.bridge_file.clone()],
                        )
                    } else if fw == "vitest" {
                        let vitest_cfg = prepare_vitest_bridge_config(dir, lang_cfg)?;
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
                    } else if local_jest.exists() {
                        if let Some(cfg_path) = prepare_jest_record_config(dir, lang_cfg)? {
                            let cfg_str = cfg_path.to_string_lossy().to_string();
                            temp_jest_cfg = Some(cfg_path);
                            (
                                local_jest.to_string_lossy().to_string(),
                                vec!["--config".to_string(), cfg_str],
                            )
                        } else {
                            let jest_match = format!("<rootDir>/{}", lang_cfg.bridge_file.trim_start_matches('/'));
                            let mut jest_args = Vec::new();
                            if !jest_config_has_projects(dir) {
                                jest_args.push("--testMatch".to_string());
                                jest_args.push(jest_match);
                            }
                            jest_args.push(lang_cfg.bridge_file.clone());
                            (
                                local_jest.to_string_lossy().to_string(),
                                jest_args,
                            )
                        }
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
                "php" => {
                    let has_hydrator_pkg = dir.join("vendor/clinch/phpunit").exists()
                        || dir.join("vendor/clinch/phpunit-clinch").exists()
                        || (config.project.hydrator_install == "vendor"
                            && dir.join("tests/_clinch/php/autoload.php").is_file());
                    if local_phpunit.exists() && has_hydrator_pkg {
                        let phpunit_str = local_phpunit.to_string_lossy().to_string();
                        let (in_proc_cnt, iso_cnt) =
                            test_runner::php_scenarios_isolation_counts(dir, config, None, scoped_files);
                        if opts.process_isolation || lang_cfg.process_isolation {
                            (
                                phpunit_str,
                                vec![
                                    "--process-isolation".to_string(),
                                    lang_cfg.bridge_file.clone(),
                                ],
                            )
                        } else if iso_cnt > 0 {
                            custom_php_split_ran = true;
                            if in_proc_cnt > 0 {
                                let mut in_proc_envs = extra_env_owned.clone();
                                in_proc_envs.push(("CLINCH_ISOLATION_MODE".to_string(), "in_process".to_string()));
                                let env_refs: Vec<(&str, &str)> = in_proc_envs
                                    .iter()
                                    .map(|(k, v)| (k.as_str(), v.as_str()))
                                    .collect();
                                let res = sandbox_runner.run_command_with_env(
                                    &phpunit_str,
                                    &[lang_cfg.bridge_file.as_str()],
                                    dir,
                                    &env_refs,
                                );
                                log_sandbox_result(lang_name, res, config);
                            }
                            println!(
                                "  Running {} process-isolated PHP target scenarios (`exit`/`die`)...",
                                iso_cnt
                            );
                            let mut iso_envs = extra_env_owned.clone();
                            iso_envs.push(("CLINCH_ISOLATION_MODE".to_string(), "isolated".to_string()));
                            let env_refs: Vec<(&str, &str)> = iso_envs
                                .iter()
                                .map(|(k, v)| (k.as_str(), v.as_str()))
                                .collect();
                            let res = sandbox_runner.run_command_with_env(
                                &phpunit_str,
                                &["--process-isolation", lang_cfg.bridge_file.as_str()],
                                dir,
                                &env_refs,
                            );
                            log_sandbox_result(lang_name, res, config);
                            (phpunit_str, Vec::new())
                        } else {
                            (phpunit_str, vec![lang_cfg.bridge_file.clone()])
                        }
                    } else {
                        let runner_path = prepare_standalone_php_runner()?;
                        let mut php_args = Vec::new();
                        if opts.minimize {
                            php_args.extend([
                                "-d".to_string(),
                                "pcov.enabled=1".to_string(),
                                "-d".to_string(),
                                "xdebug.mode=off".to_string(),
                            ]);
                        }
                        php_args.push(runner_path.to_string_lossy().to_string());
                        php_args.push(scenario_dir.to_string_lossy().to_string());
                        ("php".to_string(), php_args)
                    }
                }
                _ => continue,
            }
        };

        if !custom_php_split_ran {
            let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            let env_refs: Vec<(&str, &str)> = extra_env_owned
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let res = sandbox_runner.run_command_with_env(&program, &arg_refs, dir, &env_refs);
            let logged = log_sandbox_result(lang_name, res, config);
            if lang_name == "php"
                && !opts.process_isolation
                && !lang_cfg.process_isolation
                && lang_cfg.record_command.is_none()
            {
                if let Some(ref r) = logged {
                    let combined = format!("{}\n{}", r.stdout, r.stderr);
                    if r.exit_code != Some(0) && combined.contains("Premature end of PHP process") {
                        println!(
                            "  [clinch record] Detected PHP exit()/die() terminating PHPUnit in-process; retrying with --process-isolation..."
                        );
                        let retry_res = sandbox_runner.run_command_with_env(
                            &program,
                            &["--process-isolation", lang_cfg.bridge_file.as_str()],
                            dir,
                            &env_refs,
                        );
                        log_sandbox_result(lang_name, retry_res, config);
                    }
                }
            }
        }
        if let Some(ref tmp_cfg) = temp_jest_cfg {
            let _ = fs::remove_file(tmp_cfg);
        }
    }

    if let Some(ref mpath) = manifest_path {
        let _ = fs::remove_file(mpath);
    }

    if opts.skip_unrecorded || config.project.skip_unrecorded {
        let skipped_staged = stage_unrecorded_as_skip(dir, config, scoped_files)?;
        if skipped_staged > 0 {
            println!(
                "Marked {} unrecordable/unrecorded scenario(s) as skip in staging.",
                skipped_staged
            );
        }
    }

    // Inspect staged files (filtered to scoped_files when scoped)
    let scoped_staging_set: Option<HashSet<PathBuf>> = scoped_files.map(|files| {
        files
            .iter()
            .map(|f| {
                let sf = clinch_sandbox::StagingManager::staging_path_for(f);
                sf.canonicalize().unwrap_or(sf)
            })
            .collect()
    });
    let mut returned_staging_files = Vec::new();
    if let Ok(staged_files) = clinch_sandbox::StagingManager::find_staging_files(&scenario_dir) {
        for sf in staged_files {
            if let Some(ref allow) = scoped_staging_set {
                let canon = sf.canonicalize().unwrap_or_else(|_| sf.clone());
                if !allow.contains(&canon) {
                    continue;
                }
            }
            if let Ok(entries) = clinch_sandbox::StagingManager::read_staging(&sf) {
                total_staged_entries += entries.len();
                println!("  Staged {} recorded scenarios in {}", entries.len(), sf.display());
            }
            returned_staging_files.push(sf);
        }
    }

    if total_staged_entries > 0 {
        println!(
            "Recorded {} outcomes staged for review. Verify with `clinch verify`.",
            total_staged_entries
        );
    } else {
        println!("No new outcomes were staged.");
    }

    if opts.minimize && !returned_staging_files.is_empty() {
        let mut grouped: BTreeMap<(bool, String, Option<usize>), Vec<PathBuf>> = BTreeMap::new();
        for sf in &returned_staging_files {
            let parent = sf.parent().unwrap_or(Path::new("."));
            let fname = sf.file_name().unwrap_or_default().to_string_lossy();
            let main_name = if let Some(stem) = fname.strip_suffix(".staging.json") {
                format!("{}.json", stem)
            } else {
                fname.replace(".staging.json", ".json")
            };
            let main_path = parent.join(main_name);
            let src_file = fs::read_to_string(&main_path)
                .ok()
                .and_then(|s| serde_json::from_str::<ScenarioDocument>(&s).ok())
                .map(|d| d.source.file)
                .unwrap_or_default();
            let eff = config.resolve_scope_for_path(&src_file);
            if !eff.minimize {
                continue;
            }
            let drv = if opts.branch_exact {
                "hybrid".to_string()
            } else {
                eff.php_driver.clone()
            };
            let max_cap = if config.scopes.is_empty() && config.solver.max_scenarios_per_target.is_none() {
                None
            } else {
                Some(eff.max_scenarios_per_target.max(1))
            };
            grouped
                .entry((eff.minimize, drv, max_cap))
                .or_default()
                .push(sf.clone());
        }

        let mut min_total = minimizer::MinimizeSummary::default();
        for ((_en, drv_str, max_cap), files_batch) in grouped {
            let min_cfg = minimizer::MinimizeConfig {
                enabled: true,
                php_driver: minimizer::PhpCoverageDriver::from_str_opt(&drv_str),
                max_scenarios_per_target: max_cap,
                inline_branch_tiebreak_cap: config.minimization.inline_branch_tiebreak_cap,
            };
            let sum = minimizer::minimize_staging_files(dir, config, &files_batch, &min_cfg)?;
            min_total.merge_from(&sum);
        }

        if min_total.total_scenarios > 0 {
            println!(
                "Minimization: kept {}/{} scenarios (pruned {}: {} duplicate exceptions, {} redundant coverage, {} budget cap)",
                min_total.kept_scenarios,
                min_total.total_scenarios,
                min_total.pruned_scenarios,
                min_total.pruned_duplicate_exception,
                min_total.pruned_redundant_coverage,
                min_total.pruned_budget_cap
            );
            if min_total.xdebug_rechecked_scenarios > 0 {
                println!(
                    "  Hybrid Xdebug branch check: rechecked {}, rescued {}",
                    min_total.xdebug_rechecked_scenarios, min_total.xdebug_rescued_scenarios
                );
            }
            if min_total.fallback_no_coverage {
                println!(
                    "  Notice: runtime line/branch coverage unavailable for some targets; collapsed duplicate exceptions and distinct outcomes only."
                );
            }
        }
    }

    Ok(returned_staging_files)
}

pub fn handle_verify(dir: &Path) -> anyhow::Result<()> {
    let config = ClinchConfig::load_from_dir(dir)?;
    let scenario_dir = dir.join(&config.project.scenario_dir);
    let conformance_dir = dir.join("conformance");

    let mut staging_files = Vec::new();
    let mut stale_scenarios = Vec::new();
    let mut total_scenarios = 0u64;
    let mut skipped_scenarios = 0u64;
    let mut total_targets = 0u64;

    // Scan both scenario_dir and conformance directories
    let scan_dirs: Vec<std::path::PathBuf> = vec![scenario_dir, conformance_dir]
        .into_iter()
        .filter(|d| d.exists())
        .collect();

    for scan_dir in &scan_dirs {
        // Use StagingManager to find staging files
        let found_staging = clinch_sandbox::StagingManager::find_staging_files(scan_dir)
            .unwrap_or_default();
        staging_files.extend(found_staging);

        for entry in walkdir::WalkDir::new(scan_dir)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if path.is_file() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if name.ends_with(".clinch.json") && !name.contains(".staging.") {
                    let content = fs::read_to_string(path)?;
                    if let Ok(doc) = serde_json::from_str::<ScenarioDocument>(&content) {
                        for target in &doc.targets {
                            total_targets += 1;
                            for scenario in &target.scenarios {
                                total_scenarios += 1;
                                if scenario.skipped {
                                    skipped_scenarios += 1;
                                }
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
        eprintln!("Hint: Run `clinch approve` to review and merge staged outcomes into primary scenarios.");
    }

    if !stale_scenarios.is_empty() {
        has_errors = true;
        eprintln!("Verification failed: Unresolved stale scenarios found:");
        for (file, target, sc_name) in &stale_scenarios {
            eprintln!("  - {} :: {} ({})", file.display(), target, sc_name);
        }
        eprintln!("Hint: Run `clinch generate --force` or `--force-all` to re-synchronize stale assertions.");
    }

    if has_errors {
        anyhow::bail!("clinch verify failed: please resolve stale assertions or commit verified staging files.");
    }

    if skipped_scenarios > 0 {
        println!(
            "clinch verify: All scenarios and staging checks passed cleanly.\n  {} targets, {} scenarios ({} skipped) across {} directories",
            total_targets,
            total_scenarios,
            skipped_scenarios,
            scan_dirs.len()
        );
    } else {
        println!(
            "clinch verify: All scenarios and staging checks passed cleanly.\n  {} targets, {} scenarios across {} directories",
            total_targets,
            total_scenarios,
            scan_dirs.len()
        );
    }
    Ok(())
}

pub fn handle_approve(dir: &Path, file_filter: Option<&str>) -> anyhow::Result<()> {
    handle_approve_with_options(dir, file_filter, false)
}

pub fn handle_approve_with_options(
    dir: &Path,
    file_filter: Option<&str>,
    skip_unrecorded: bool,
) -> anyhow::Result<()> {
    let config = ClinchConfig::load_from_dir(dir)?;
    let scenario_dir = dir.join(&config.project.scenario_dir);
    let effective_skip = skip_unrecorded || config.project.skip_unrecorded;

    let staging_files = if let Some(target_file) = file_filter {
        let p = PathBuf::from(target_file);
        let path = if p.is_absolute() { p } else { dir.join(p) };
        if !path.exists() {
            anyhow::bail!("Specified file does not exist: {}", path.display());
        }
        let staging_path = if path.file_name().unwrap_or_default().to_string_lossy().contains(".staging.") {
            path.clone()
        } else {
            clinch_sandbox::StagingManager::staging_path_for(&path)
        };
        if !staging_path.exists() {
            anyhow::bail!("No staging file found for {}", path.display());
        }
        vec![staging_path]
    } else {
        clinch_sandbox::StagingManager::find_staging_files(&scenario_dir)?
    };

    if staging_files.is_empty() {
        if effective_skip {
            let scoped_vec = file_filter.map(|tf| {
                let p = PathBuf::from(tf);
                vec![if p.is_absolute() { p } else { dir.join(p) }]
            });
            let marked = clinch_sandbox::StagingManager::mark_unrecorded_scenarios_skipped(
                &scenario_dir,
                scoped_vec.as_deref(),
            )?;
            if marked > 0 {
                println!("Marked {} unrecorded symbolic scenario(s) as skipped.", marked);
                return Ok(());
            }
        }
        println!("No pending staging files found to approve in {}", scenario_dir.display());
        return Ok(());
    }

    let mut total_scenarios = 0;
    let mut total_pruned = 0;
    let mut total_skipped = 0;
    let mut total_files = 0;

    for sf in staging_files {
        let (count, pruned, skipped) =
            clinch_sandbox::StagingManager::merge_verified_staging_with_options(
                &sf,
                effective_skip,
            )?;
        let mut details = Vec::new();
        if pruned > 0 {
            details.push(format!("{} pruned", pruned));
        }
        if skipped > 0 {
            details.push(format!("{} skipped", skipped));
        }
        let detail_suffix = if details.is_empty() {
            String::new()
        } else {
            format!(" ({})", details.join(", "))
        };
        println!(
            "  Approved and merged {} scenario(s){} from {}",
            count,
            detail_suffix,
            sf.display()
        );
        total_files += 1;
        total_scenarios += count;
        total_pruned += pruned;
        total_skipped += skipped;
    }

    if effective_skip && file_filter.is_none() {
        total_skipped += clinch_sandbox::StagingManager::mark_unrecorded_scenarios_skipped(
            &scenario_dir,
            None,
        )?;
    }

    let mut total_details = Vec::new();
    if total_pruned > 0 {
        total_details.push(format!("{} pruned", total_pruned));
    }
    if total_skipped > 0 {
        total_details.push(format!("{} skipped", total_skipped));
    }
    let total_suffix = if total_details.is_empty() {
        String::new()
    } else {
        format!(" ({})", total_details.join(", "))
    };
    println!(
        "\nSuccessfully approved: {} scenarios merged{} across {} file(s).",
        total_scenarios, total_suffix, total_files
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
    config: &ClinchConfig,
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
    let config = ClinchConfig::load_from_dir(dir)?;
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
        if fname.ends_with(".clinch.json") && !fname.ends_with(".clinch.staging.json") {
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

pub(crate) fn jest_config_has_projects(dir: &Path) -> bool {
    let re = regex::Regex::new(r#"(?m)(?:^|[{,\s])["']?projects["']?\s*:"#).unwrap();
    for name in [
        "jest.config.js",
        "jest.config.ts",
        "jest.config.mjs",
        "jest.config.cjs",
    ] {
        if let Ok(content) = fs::read_to_string(dir.join(name)) {
            if re.is_match(&content) {
                return true;
            }
        }
    }
    if let Ok(pkg) = fs::read_to_string(dir.join("package.json")) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&pkg) {
            if v.get("jest")
                .and_then(|j| j.get("projects"))
                .and_then(|p| p.as_array())
                .is_some()
            {
                return true;
            }
        }
    }
    false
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

    #[test]
    fn jest_config_has_projects_detects_multi_project_configs() {
        let tmp_single = tempfile::tempdir().unwrap();
        fs::write(
            tmp_single.path().join("jest.config.js"),
            "module.exports = { testEnvironment: 'node' };",
        )
        .unwrap();
        assert!(!jest_config_has_projects(tmp_single.path()));

        let tmp_multi = tempfile::tempdir().unwrap();
        fs::write(
            tmp_multi.path().join("jest.config.js"),
            "module.exports = { projects: [{ displayName: 'dom-tests' }, { displayName: 'node-tests' }] };",
        )
        .unwrap();
        assert!(jest_config_has_projects(tmp_multi.path()));
    }
}
