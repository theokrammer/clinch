use std::collections::BTreeMap;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCENARIO_SCHEMA_URL: &str =
    "https://raw.githubusercontent.com/theokrammer/clinch/main/schema/scenario.v1.schema.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScenarioDocument {
    #[serde(rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub schema_version: String,
    pub source: SourceMetadata,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fixtures: BTreeMap<String, FixtureDefinition>,
    pub targets: Vec<TargetDefinition>,
}

impl Default for ScenarioDocument {
    fn default() -> Self {
        Self {
            schema: Some(SCENARIO_SCHEMA_URL.to_string()),
            schema_version: "1.0".to_string(),
            source: SourceMetadata::default(),
            fixtures: BTreeMap::new(),
            targets: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, JsonSchema)]
pub struct SourceMetadata {
    pub file: String,
    pub content_hash: String,
    pub analyzer: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dependencies: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FixtureDefinition {
    pub target: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when_args: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub returns: Vec<FixtureReturn>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mutate_args: BTreeMap<String, serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_calls: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FixtureReturn {
    #[serde(rename = "return", skip_serializing_if = "Option::is_none")]
    pub return_value: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exception: Option<FixtureException>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FixtureException {
    #[serde(rename = "type")]
    pub exception_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FactorySignature {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<ParameterDefinition>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MetadataSeed {
    pub key: String,
    pub value: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_param: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_method: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default, JsonSchema)]
pub struct SeamConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_iso: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rng_seed: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub http_responses: BTreeMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fs_files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env_vars: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub constants: BTreeMap<String, serde_json::Value>,
}

impl SeamConfig {
    pub fn is_empty(&self) -> bool {
        self.clock_iso.is_none()
            && self.rng_seed.is_none()
            && self.http_responses.is_empty()
            && self.fs_files.is_empty()
            && self.env_vars.is_empty()
            && self.constants.is_empty()
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MockCallHint {
    pub target: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub literal_args: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub unconditional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutate_arg_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutate_prop: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TargetDefinition {
    pub id: String,
    pub kind: TargetKind,
    pub signature: SignatureDefinition,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detected_side_effects: Vec<DetectedSideEffect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metadata_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relational_constraints: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sequential_mock_targets: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_catch_block: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emitted_events: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads_props: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes_props: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mock_call_hints: Vec<MockCallHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_range: Option<[usize; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_env_vars: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_constants: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub process_isolation: bool,
    #[serde(default)]
    pub scenarios: Vec<ScenarioDefinition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Method,
    Function,
    HttpEndpoint,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default, JsonSchema)]
pub struct SignatureDefinition {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constructor_args: Vec<ParameterDefinition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<ParameterDefinition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub static_factories: Vec<FactorySignature>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub implements: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub private_constructor: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_abstract: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub returned_callable_params: Vec<ParameterDefinition>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ParameterDefinition {
    pub name: String,
    #[serde(rename = "type")]
    pub param_type: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_value: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DetectedSideEffect {
    #[serde(rename = "type")]
    pub effect_type: String,
    pub target: String,
    pub mockable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetupCall {
    pub method: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScenarioDefinition {
    pub name: String,
    pub mode: ScenarioMode,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mocks: Vec<MockReferenceOrInline>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup_calls: Vec<SetupCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub post_calls: Vec<SetupCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invoke_returned_args: Option<Vec<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factory: Option<SetupCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concrete_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concrete_source_file: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub constructor_overrides: BTreeMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metadata_seeds: Vec<MetadataSeed>,
    #[serde(default, skip_serializing_if = "SeamConfig::is_empty")]
    pub seams: SeamConfig,
    pub inputs: serde_json::Value,
    pub expected: ExpectedOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioMode {
    SymbolicContract,
    Recorded,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum MockReferenceOrInline {
    Reference {
        #[serde(rename = "$ref")]
        reference: String,
    },
    Inline(FixtureDefinition),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExpectedOutcome {
    pub outcome: OutcomeKind,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub expected_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exception_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_contains: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_events: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeKind {
    Return,
    Exception,
    NoCrash,
}
