use std::collections::BTreeMap;
use std::path::Path;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetProfile {
    Smoke,
    Standard,
    Exhaustive,
    Disabled,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScopeConfig {
    pub paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<BudgetProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_scenarios: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimize: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub php_driver: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MinimizationSection {
    pub enabled: bool,
    pub php_driver: String,
    pub inline_branch_tiebreak_cap: usize,
}

impl Default for MinimizationSection {
    fn default() -> Self {
        Self {
            enabled: true,
            php_driver: "pcov".to_string(),
            inline_branch_tiebreak_cap: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveScope {
    pub profile: BudgetProfile,
    pub max_scenarios_per_target: usize,
    pub minimize: bool,
    pub php_driver: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClinchConfig {
    pub project: ProjectConfig,
    pub solver: SolverSection,
    pub minimization: MinimizationSection,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<ScopeConfig>,
    pub languages: BTreeMap<String, LanguageConfig>,
    pub sandbox: SandboxSection,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub scenario_dir: String,
    pub hydrator_install: String,
    pub deduplicate_fixtures: bool,
    pub canonical_sort: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub skip_unrecorded: bool,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            scenario_dir: "tests/scenarios".to_string(),
            hydrator_install: "vendor".to_string(),
            deduplicate_fixtures: true,
            canonical_sort: true,
            skip_unrecorded: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SolverSection {
    pub max_depth: usize,
    pub max_loop_unroll: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_scenarios_per_target: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<BudgetProfile>,
}

impl Default for SolverSection {
    fn default() -> Self {
        Self {
            max_depth: clinch_core::solver::DEFAULT_MAX_DEPTH,
            max_loop_unroll: 2,
            max_scenarios_per_target: None,
            profile: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LanguageConfig {
    pub source_roots: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tsconfig: Option<String>,
    pub extractor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_extractor: Option<String>,
    pub test_framework: String,
    pub bridge_file: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub include_paths: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_paths: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_format: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub process_isolation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jest_diagnostics: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stub_modules: Vec<String>,
}

impl Default for LanguageConfig {
    fn default() -> Self {
        Self {
            source_roots: vec!["src".to_string()],
            tsconfig: None,
            extractor: String::new(),
            fallback_extractor: None,
            test_framework: String::new(),
            bridge_file: String::new(),
            include_paths: Vec::new(),
            exclude_paths: Vec::new(),
            extensions: Vec::new(),
            record_command: None,
            coverage_command: None,
            coverage_format: None,
            process_isolation: false,
            jest_diagnostics: None,
            stub_modules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxSection {
    pub mode: String,
    pub timeout_ms: u64,
    pub block_network: bool,
    pub allow_temp_fs_only: bool,
}

impl Default for SandboxSection {
    fn default() -> Self {
        Self {
            mode: "os_native".to_string(),
            timeout_ms: 10_000,
            block_network: true,
            allow_temp_fs_only: true,
        }
    }
}

impl Default for ClinchConfig {
    fn default() -> Self {
        let mut languages = BTreeMap::new();
        languages.insert(
            "php".to_string(),
            LanguageConfig {
                source_roots: vec!["src".to_string()],
                tsconfig: None,
                extractor: "builtin:mago".to_string(),
                fallback_extractor: None,
                test_framework: "phpunit".to_string(),
                bridge_file: "tests/ClinchBridgeTest.php".to_string(),
                include_paths: Vec::new(),
                exclude_paths: Vec::new(),
                extensions: Vec::new(),
                record_command: None,
                coverage_command: None,
                coverage_format: None,
                process_isolation: false,
                jest_diagnostics: None,
                stub_modules: Vec::new(),
            },
        );
        languages.insert(
            "typescript".to_string(),
            LanguageConfig {
                source_roots: vec!["src".to_string()],
                tsconfig: Some("tsconfig.json".to_string()),
                extractor: "builtin:oxc".to_string(),
                fallback_extractor: None,
                test_framework: "vitest".to_string(),
                bridge_file: "tests/clinch.bridge.test.ts".to_string(),
                include_paths: Vec::new(),
                exclude_paths: Vec::new(),
                extensions: Vec::new(),
                record_command: None,
                coverage_command: None,
                coverage_format: None,
                process_isolation: false,
                jest_diagnostics: None,
                stub_modules: Vec::new(),
            },
        );

        Self {
            project: ProjectConfig::default(),
            solver: SolverSection::default(),
            minimization: MinimizationSection::default(),
            scopes: Vec::new(),
            languages,
            sandbox: SandboxSection {
                mode: "os_native".to_string(),
                timeout_ms: 10_000,
                block_network: true,
                allow_temp_fs_only: true,
            },
        }
    }
}

impl ClinchConfig {
    pub fn resolve_scope_for_path(&self, rel_path: &str) -> EffectiveScope {
        let mut profile = self.solver.profile.unwrap_or(BudgetProfile::Standard);
        let mut explicit_max = self.solver.max_scenarios_per_target;
        let mut minimize = self.minimization.enabled;
        let mut explicit_minimize: Option<bool> = None;
        let mut php_driver = self.minimization.php_driver.clone();

        for scope in &self.scopes {
            if scope
                .paths
                .iter()
                .any(|pat| crate::matches_scope_pattern(rel_path, pat))
            {
                if let Some(p) = scope.profile {
                    profile = p;
                }
                if let Some(m) = scope.max_scenarios {
                    explicit_max = Some(m);
                }
                if let Some(min) = scope.minimize {
                    explicit_minimize = Some(min);
                }
                if let Some(ref drv) = scope.php_driver {
                    php_driver = drv.clone();
                }
            }
        }

        if let Some(min) = explicit_minimize {
            minimize = min;
        } else if profile == BudgetProfile::Exhaustive {
            minimize = false;
        }

        let default_max = match profile {
            BudgetProfile::Smoke => 3,
            BudgetProfile::Standard | BudgetProfile::Exhaustive => 28,
            BudgetProfile::Disabled => 0,
        };

        EffectiveScope {
            profile,
            max_scenarios_per_target: explicit_max.unwrap_or(default_max),
            minimize,
            php_driver,
        }
    }

    pub fn load_from_dir(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join("clinch.toml");
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = std::fs::read_to_string(path)?;
        let config: Self = toml::from_str(&content)?;
        Ok(config)
    }

    pub fn save_to_dir(&self, dir: &Path) -> anyhow::Result<()> {
        let path = dir.join("clinch.toml");
        let content = toml::to_string_pretty(self)?;
        std::fs::write(path, content)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scopes_last_match_wins_and_profile_defaults() {
        let raw = r#"
[minimization]
enabled = true
php_driver = "pcov"

[[scopes]]
paths = ["src/**"]
profile = "smoke"

[[scopes]]
paths = ["src/billing/**"]
profile = "standard"
max_scenarios = 12
php_driver = "hybrid"

[[scopes]]
paths = ["src/billing/legacy/**"]
profile = "disabled"

[[scopes]]
paths = ["src/exhaustive/**"]
profile = "exhaustive"
"#;
        let cfg: ClinchConfig = toml::from_str(raw).unwrap();

        let s1 = cfg.resolve_scope_for_path("src/dto/User.php");
        assert_eq!(s1.profile, BudgetProfile::Smoke);
        assert_eq!(s1.max_scenarios_per_target, 3);
        assert!(s1.minimize);

        let s2 = cfg.resolve_scope_for_path("src/billing/Invoice.php");
        assert_eq!(s2.profile, BudgetProfile::Standard);
        assert_eq!(s2.max_scenarios_per_target, 12);
        assert_eq!(s2.php_driver, "hybrid");

        let s3 = cfg.resolve_scope_for_path("src/billing/legacy/Old.php");
        assert_eq!(s3.profile, BudgetProfile::Disabled);

        let s4 = cfg.resolve_scope_for_path("src/exhaustive/Core.php");
        assert_eq!(s4.profile, BudgetProfile::Exhaustive);
        assert!(!s4.minimize);
    }

    #[test]
    fn test_default_extractors_use_builtins_without_fallbacks() {
        let cfg = ClinchConfig::default();
        assert_eq!(cfg.languages["php"].extractor, "builtin:mago");
        assert!(cfg.languages["php"].fallback_extractor.is_none());
        assert_eq!(cfg.languages["typescript"].extractor, "builtin:oxc");
        assert!(cfg.languages["typescript"].fallback_extractor.is_none());
    }
}
