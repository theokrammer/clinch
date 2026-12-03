use std::collections::{BTreeMap, HashSet};
use regex::Regex;
use serde_json::{json, Map, Value};
use tracing::debug;
use crate::ir::{
    DetectedSideEffect, ExpectedOutcome, FixtureDefinition, FixtureException, FixtureReturn,
    MetadataSeed, MockReferenceOrInline, OutcomeKind, ParameterDefinition, ScenarioDefinition,
    ScenarioDocument, ScenarioMode, SeamConfig, SetupCall, TargetDefinition, TargetKind,
};
use crate::language::LanguageProfile;
use crate::project_index::{invalid_sample_from_regex, ClassIndexEntry, ClassPropMethodEntry, ProjectIndex};

const DEFAULT_MAX_SCENARIOS: usize = 28;
pub const DEFAULT_MAX_DEPTH: usize = 4;
pub const MIN_MAX_DEPTH: usize = 1;
pub const MAX_MAX_DEPTH: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SolverProfile {
    Smoke,
    #[default]
    Standard,
    Exhaustive,
}

#[derive(Debug, Clone)]
pub struct SolverConfig {
    pub max_depth: usize,
    pub max_loop_unroll: usize,
    pub max_scenarios_per_target: usize,
    pub profile: SolverProfile,
}

impl Default for SolverConfig {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
            max_loop_unroll: 2,
            max_scenarios_per_target: DEFAULT_MAX_SCENARIOS,
            profile: SolverProfile::Standard,
        }
    }
}

pub struct SymbolicSolver {
    pub config: SolverConfig,
}

impl SymbolicSolver {
    pub fn new(config: SolverConfig) -> Self {
        Self { config }
    }

    /// Evaluates if a target has unmockable side effects according to the 6 criteria
    pub fn has_unmockable_side_effect(effects: &[DetectedSideEffect]) -> Option<&DetectedSideEffect> {
        effects.iter().find(|e| !e.mockable)
    }

    /// Generates boundary and contract scenarios for a target (without cross-file index)
    pub fn solve_target(&self, target: &TargetDefinition) -> Vec<ScenarioDefinition> {
        self.solve_target_with_index(target, "", &ProjectIndex::default())
    }

    /// Generates boundary and contract scenarios for a target using cross-file ProjectIndex
    pub fn solve_target_with_index(
        &self,
        target: &TargetDefinition,
        source_file: &str,
        index: &ProjectIndex,
    ) -> Vec<ScenarioDefinition> {
        debug!("Solving target {}", target.id);
        if let Some(_blocked) = Self::has_unmockable_side_effect(&target.detected_side_effects) {
            return Vec::new();
        }

        let profile = LanguageProfile::infer(source_file, &target.id);
        let max_depth = self.config.max_depth.clamp(MIN_MAX_DEPTH, MAX_MAX_DEPTH);
        let max_scenarios = self.config.max_scenarios_per_target.max(1);
        let mut scenarios = Vec::new();
        let mut seen_fps: HashSet<String> = HashSet::new();
        let target_prefix = target.id.replace("::", "_").replace('\\', "_").replace('.', "_");

        // Determine default static factory for private-constructor classes
        let owner_cls = split_class_method(&target.id).map(|(c, _)| c);
        let target_short_cls = owner_cls.map(short_name_of).unwrap_or("");
        let mut chosen_factory_sig = if target.signature.private_constructor && !target.signature.static_factories.is_empty() {
            choose_best_static_factory(&target.signature.static_factories, target_short_cls)
                .or_else(|| target.signature.static_factories.first())
        } else {
            None
        };
        let mut default_factory = chosen_factory_sig.map(|chosen| {
            let fargs: Vec<Value> = chosen
                .parameters
                .iter()
                .map(|p| synthesize_value_for_param(p, index, source_file, false, &profile, 0, max_depth))
                .collect();
            SetupCall {
                method: chosen.name.clone(),
                args: fargs,
            }
        });

        // Stage 2: Abstract class resolution -> concrete subclass, factory fallback, or ctor overrides
        let mut concrete_class: Option<String> = None;
        let mut concrete_source_file: Option<String> = None;
        let mut default_ctor_overrides: BTreeMap<String, Value> = BTreeMap::new();
        if target.kind == TargetKind::Method && target.signature.is_abstract {
            if let Some(concrete_entry) = owner_cls.and_then(|cls| index.resolve_concrete_subclass(cls)) {
                concrete_class = Some(concrete_entry.name.clone());
                concrete_source_file = (profile.emit_dto_source_file
                    && !concrete_entry.source_file.is_empty()
                    && concrete_entry.source_file != source_file)
                    .then(|| concrete_entry.source_file.clone());
                if default_factory.is_none() {
                    let picked = if concrete_entry.private_constructor {
                        choose_best_static_factory(&concrete_entry.static_factories, &concrete_entry.short_name)
                    } else {
                        None
                    };
                    if let Some(cf) = picked {
                        chosen_factory_sig = Some(cf);
                        let fargs: Vec<Value> = cf
                            .parameters
                            .iter()
                            .map(|p| synthesize_value_for_param(p, index, source_file, false, &profile, 0, max_depth))
                            .collect();
                        default_factory = Some(SetupCall {
                            method: cf.name.clone(),
                            args: fargs,
                        });
                    } else {
                        for cp in &concrete_entry.constructor_params {
                            if cp.default_value.is_none()
                                && !target.signature.constructor_args.iter().any(|tp| tp.name == cp.name)
                            {
                                default_ctor_overrides.insert(
                                    cp.name.clone(),
                                    synthesize_value_for_param(cp, index, source_file, false, &profile, 0, max_depth),
                                );
                            }
                        }
                    }
                }
            }
        }

        let receiver_names: Vec<String> = if target.kind == TargetKind::Method {
            owner_cls
                .map(|cls| collect_receiver_names(cls, &target.signature.implements, index))
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        // 1. Happy-path boundary scenario (preferring receiver peer DTOs for self-typed params)
        let (mut boundary_inputs, _) = self.generate_boundary_inputs_with_index(
            &target.signature.parameters,
            false,
            index,
            source_file,
            &profile,
        );
        if target.kind == TargetKind::Method {
            if let Some(cls) = owner_cls {
                for param in &target.signature.parameters {
                    if param_matches_receiver(&param.param_type, &receiver_names) {
                        if let Some(peer_dto) = build_receiver_peer_dto(
                            target,
                            cls,
                            concrete_class.as_deref(),
                            concrete_source_file.as_deref(),
                            default_factory.as_ref(),
                            &default_ctor_overrides,
                            index,
                            source_file,
                            false,
                            &profile,
                            max_depth,
                        ) {
                            boundary_inputs.insert(param.name.clone(), peer_dto);
                        }
                    }
                }
            }
        }
        push_unique_scenario(
            &mut scenarios,
            &mut seen_fps,
            ScenarioDefinition {
                name: format!("{}_boundary_nominal", target.id.replace("::", "_").replace('\\', "_")),
                mode: ScenarioMode::SymbolicContract,
                locked: false,
                stale: false,
                skipped: false,
                skip_reason: None,
                tags: vec!["boundary".to_string(), "happy_path".to_string()],
                mocks: Vec::new(),
                setup_calls: Vec::new(),
                post_calls: Vec::new(),
                invoke_returned_args: None,
                factory: default_factory.clone(),
                concrete_class: None,
                concrete_source_file: None,
                constructor_overrides: BTreeMap::new(),
                metadata_seeds: Vec::new(),
                seams: SeamConfig::default(),
                inputs: Value::Object(boundary_inputs.clone()),
                expected: ExpectedOutcome {
                    outcome: OutcomeKind::Return,
                    expected_type: target.signature.return_type.clone(),
                    value: target.signature.return_type.as_deref().map(default_return_for_type),
                    exception_type: None,
                    message_contains: None,
                    expected_events: Vec::new(),
                },
            },
            max_scenarios,
        );

        if self.config.profile == SolverProfile::Smoke {
            // Curated smoke suite: nominal + at most 1 negative/guard + 1 mocked dependency (+ fallback alt)
            'smoke_neg: for param in &target.signature.parameters {
                for constraint in &param.constraints {
                    if let Some((invalid_val, exc_name)) =
                        generate_negative_sample(&param.param_type, constraint, &profile)
                    {
                        let mut inputs = Map::new();
                        for other in &target.signature.parameters {
                            if other.name == param.name {
                                inputs.insert(param.name.clone(), invalid_val.clone());
                            } else {
                                inputs.insert(
                                    other.name.clone(),
                                    boundary_inputs.get(&other.name).cloned().unwrap_or_else(|| {
                                        synthesize_value_for_param(
                                            other,
                                            index,
                                            source_file,
                                            false,
                                            &profile,
                                            0,
                                            max_depth,
                                        )
                                    }),
                                );
                            }
                        }
                        if push_unique_scenario(
                            &mut scenarios,
                            &mut seen_fps,
                            ScenarioDefinition {
                                name: format!(
                                    "{}_guard_{}_{}_throws",
                                    target_prefix,
                                    param.name,
                                    sanitize_tag(constraint)
                                ),
                                mode: ScenarioMode::SymbolicContract,
                                locked: false,
                                stale: false,
                                skipped: false,
                                skip_reason: None,
                                tags: vec!["guard_clause".to_string(), "negative".to_string()],
                                mocks: Vec::new(),
                                setup_calls: Vec::new(),
                                post_calls: Vec::new(),
                                invoke_returned_args: None,
                                factory: default_factory.clone(),
                                concrete_class: None,
                                concrete_source_file: None,
                                constructor_overrides: BTreeMap::new(),
                                metadata_seeds: Vec::new(),
                                seams: SeamConfig::default(),
                                inputs: Value::Object(inputs),
                                expected: ExpectedOutcome {
                                    outcome: OutcomeKind::Exception,
                                    expected_type: None,
                                    value: None,
                                    exception_type: Some(exc_name),
                                    message_contains: Some(param.name.clone()),
                                    expected_events: Vec::new(),
                                },
                            },
                            max_scenarios,
                        ) {
                            break 'smoke_neg;
                        }
                    }
                }
            }

            if !target.signature.constructor_args.is_empty() {
                let mut unique_effects: Vec<(&str, &str, Option<&str>)> = Vec::new();
                let mut seen_targets = HashSet::new();
                for eff in &target.detected_side_effects {
                    if eff.mockable
                        && (eff.effect_type == "interface_call" || eff.effect_type == "service_call")
                        && seen_targets.insert(eff.target.clone())
                    {
                        let (dep_name, dep_method) = eff
                            .target
                            .split_once('.')
                            .or_else(|| eff.target.split_once("::"))
                            .unwrap_or(("", eff.target.as_str()));
                        let dep_type = target
                            .signature
                            .constructor_args
                            .iter()
                            .find(|p| p.name == dep_name)
                            .map(|p| p.param_type.as_str())
                            .unwrap_or("");
                        let ret_type = if !dep_type.is_empty() {
                            index.resolve_method_return_type(dep_type, dep_method)
                        } else {
                            None
                        };
                        unique_effects.push((eff.target.as_str(), dep_method, ret_type));
                    }
                }
                if !unique_effects.is_empty() {
                    let inline_mocks: Vec<MockReferenceOrInline> = unique_effects
                        .iter()
                        .map(|(eff_target, dep_method, ret_ty)| {
                            let mock_ret = if let Some(rt) = ret_ty {
                                synthesize_value_for_type(
                                    rt,
                                    dep_method,
                                    index,
                                    source_file,
                                    true,
                                    &profile,
                                    0,
                                    max_depth,
                                )
                            } else {
                                synthesize_mock_return_for_target(eff_target)
                            };
                            make_inline_mock(eff_target, mock_ret)
                        })
                        .collect();
                    push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        ScenarioDefinition {
                            name: format!("{}_with_mocked_dep", target_prefix),
                            mode: ScenarioMode::SymbolicContract,
                            locked: false,
                            stale: false,
                            skipped: false,
                            skip_reason: None,
                            tags: vec!["mocked_dependency".to_string(), "branch_coverage".to_string()],
                            mocks: inline_mocks,
                            setup_calls: Vec::new(),
                            post_calls: Vec::new(),
                            invoke_returned_args: None,
                            factory: default_factory.clone(),
                            concrete_class: None,
                            concrete_source_file: None,
                            constructor_overrides: BTreeMap::new(),
                            metadata_seeds: Vec::new(),
                            seams: SeamConfig::default(),
                            inputs: Value::Object(boundary_inputs.clone()),
                            expected: ExpectedOutcome {
                                outcome: OutcomeKind::Return,
                                expected_type: target.signature.return_type.clone(),
                                value: target.signature.return_type.as_deref().map(default_return_for_type),
                                exception_type: None,
                                message_contains: None,
                                expected_events: Vec::new(),
                            },
                        },
                        max_scenarios,
                    );
                }
            }

            if scenarios.len() <= 1 {
                let (alt_inputs, _) = self.generate_boundary_inputs_with_index(
                    &target.signature.parameters,
                    true,
                    index,
                    source_file,
                    &profile,
                );
                if !alt_inputs.is_empty() && alt_inputs != boundary_inputs {
                    push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        make_simple_scenario(
                            format!("{}_boundary_alt", target_prefix),
                            vec!["boundary".to_string(), "branch_coverage".to_string()],
                            default_factory.clone(),
                            BTreeMap::new(),
                            Value::Object(alt_inputs),
                            target.signature.return_type.as_deref(),
                        ),
                        max_scenarios,
                    );
                }
            }
        } else {
        // 1b. Contrasting boundary scenario
        let (mut alt_inputs, _) = self.generate_boundary_inputs_with_index(
            &target.signature.parameters,
            true,
            index,
            source_file,
            &profile,
        );
        if target.kind == TargetKind::Method {
            for param in &target.signature.parameters {
                if param_matches_receiver(&param.param_type, &receiver_names) {
                    if let Some(nom_peer) = boundary_inputs.get(&param.name) {
                        alt_inputs.insert(param.name.clone(), nom_peer.clone());
                    }
                }
            }
        }
        let non_special_alt_differs = target.signature.parameters.iter().any(|p| {
            let is_peer = target.kind == TargetKind::Method && param_matches_receiver(&p.param_type, &receiver_names);
            let resolved_cs = index.resolve_dynamic_constraints_for_file(source_file, &p.constraints, 0);
            let is_cb = is_callback_param(p, &resolved_cs);
            !is_peer && !is_cb && alt_inputs.get(&p.name) != boundary_inputs.get(&p.name)
        });
        if !alt_inputs.is_empty() && alt_inputs != boundary_inputs && non_special_alt_differs {
            push_unique_scenario(
                &mut scenarios,
                &mut seen_fps,
                ScenarioDefinition {
                    name: format!("{}_boundary_alt", target_prefix),
                    mode: ScenarioMode::SymbolicContract,
                    locked: false,
                    stale: false,
                    skipped: false,
                    skip_reason: None,
                    tags: vec!["boundary".to_string(), "branch_coverage".to_string()],
                    mocks: Vec::new(),
                    setup_calls: Vec::new(),
                    post_calls: Vec::new(),
                    invoke_returned_args: None,
                    factory: default_factory.clone(),
                    concrete_class: None,
                    concrete_source_file: None,
                    constructor_overrides: BTreeMap::new(),
                    metadata_seeds: Vec::new(),
                    seams: SeamConfig::default(),
                    inputs: Value::Object(alt_inputs.clone()),
                    expected: ExpectedOutcome {
                        outcome: OutcomeKind::Return,
                        expected_type: target.signature.return_type.clone(),
                        value: target.signature.return_type.as_deref().map(default_return_for_type),
                        exception_type: None,
                        message_contains: None,
                        expected_events: Vec::new(),
                    },
                },
                max_scenarios,
            );
        }

        // Stage 3: Contrasting peer self-typed argument scenarios (`_peer_alt_{param}`)
        if target.kind == TargetKind::Method {
            if let Some(cls) = owner_cls {
                for param in &target.signature.parameters {
                    if param_matches_receiver(&param.param_type, &receiver_names) {
                        if let Some(peer_alt) = build_receiver_peer_dto(
                            target,
                            cls,
                            concrete_class.as_deref(),
                            concrete_source_file.as_deref(),
                            default_factory.as_ref(),
                            &default_ctor_overrides,
                            index,
                            source_file,
                            true,
                            &profile,
                            max_depth,
                        ) {
                            if Some(&peer_alt) != boundary_inputs.get(&param.name) {
                                let mut inputs = boundary_inputs.clone();
                                inputs.insert(param.name.clone(), peer_alt);
                                push_unique_scenario(
                                    &mut scenarios,
                                    &mut seen_fps,
                                    make_simple_scenario(
                                        format!("{}_peer_alt_{}", target_prefix, param.name),
                                        vec!["peer_dto".to_string(), "branch_coverage".to_string()],
                                        default_factory.clone(),
                                        BTreeMap::new(),
                                        Value::Object(inputs),
                                        target.signature.return_type.as_deref(),
                                    ),
                                    max_scenarios,
                                );
                            }
                        }
                    }
                }
            }
        }

        // Stage 5: Contrasting typed callback scenarios (`_cb_alt_{param}`)
        for param in &target.signature.parameters {
            let resolved_cs = index.resolve_dynamic_constraints_for_file(source_file, &param.constraints, 0);
            if is_callback_param(param, &resolved_cs) {
                let nominal_val = boundary_inputs.get(&param.name).cloned().unwrap_or(Value::Null);
                let mut alt_val = synthesize_value_for_param(param, index, source_file, true, &profile, 0, max_depth);
                if alt_val == nominal_val
                    && nominal_val.get("$type").and_then(|v| v.as_str()) == Some("Callback")
                {
                    let has_void = resolved_cs.iter().any(|c| c == "cb_return:void")
                        || extract_arrow_return_type(&param.param_type)
                            .map(|r| r.eq_ignore_ascii_case("void"))
                            .unwrap_or(false);
                    if !has_void {
                        let nom_ret = nominal_val.get("returns");
                        let alt_ret = if nom_ret == Some(&json!(true)) { json!(false) } else { json!(true) };
                        alt_val = json!({ "$type": "Callback", "returns": alt_ret });
                    }
                }
                if alt_val != nominal_val {
                    let mut inputs = boundary_inputs.clone();
                    inputs.insert(param.name.clone(), alt_val);
                    push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        make_simple_scenario(
                            format!("{}_cb_alt_{}", target_prefix, param.name),
                            vec!["callback_alt".to_string(), "branch_coverage".to_string()],
                            default_factory.clone(),
                            BTreeMap::new(),
                            Value::Object(inputs),
                            target.signature.return_type.as_deref(),
                        ),
                        max_scenarios,
                    );
                }
            }
        }

        // 1b-factory. Named static factory variants when class exposes multiple factories
        if target.kind == TargetKind::Method && target.signature.static_factories.len() >= 2 {
            for f in target.signature.static_factories.iter().take(2) {
                let fargs: Vec<Value> = f
                    .parameters
                    .iter()
                    .map(|p| synthesize_value_for_param(p, index, source_file, false, &profile, 0, max_depth))
                    .collect();
                let sc_name = format!("{}_via_{}", target_prefix, f.name);
                push_unique_scenario(
                    &mut scenarios,
                    &mut seen_fps,
                    make_simple_scenario(
                        sc_name,
                        vec!["static_factory".to_string(), "branch_coverage".to_string()],
                        Some(SetupCall {
                            method: f.name.clone(),
                            args: fargs,
                        }),
                        BTreeMap::new(),
                        Value::Object(boundary_inputs.clone()),
                        target.signature.return_type.as_deref(),
                    ),
                    max_scenarios,
                );
            }
        }

        // 1c. Stage 4: Higher-order / callable return invocation
        if is_higher_order_target(target) {
            if !target.signature.returned_callable_params.is_empty() {
                let nominal_ret_args: Vec<Value> = target
                    .signature
                    .returned_callable_params
                    .iter()
                    .map(|p| synthesize_returned_callable_arg(p, index, source_file, false, &profile, max_depth))
                    .collect();
                let alt_ret_args: Vec<Value> = target
                    .signature
                    .returned_callable_params
                    .iter()
                    .map(|p| synthesize_returned_callable_arg(p, index, source_file, true, &profile, max_depth))
                    .collect();
                push_unique_scenario(
                    &mut scenarios,
                    &mut seen_fps,
                    ScenarioDefinition {
                        name: format!("{}_invoke_returned", target_prefix),
                        mode: ScenarioMode::SymbolicContract,
                        locked: false,
                        stale: false,
                        skipped: false,
                        skip_reason: None,
                        tags: vec!["higher_order".to_string(), "branch_coverage".to_string()],
                        mocks: Vec::new(),
                        setup_calls: Vec::new(),
                        post_calls: Vec::new(),
                        invoke_returned_args: Some(nominal_ret_args.clone()),
                        factory: default_factory.clone(),
                        concrete_class: None,
                        concrete_source_file: None,
                        constructor_overrides: BTreeMap::new(),
                        metadata_seeds: Vec::new(),
                        seams: SeamConfig::default(),
                        inputs: Value::Object(boundary_inputs.clone()),
                        expected: ExpectedOutcome {
                            outcome: OutcomeKind::Return,
                            expected_type: None,
                            value: None,
                            exception_type: None,
                            message_contains: None,
                            expected_events: Vec::new(),
                        },
                    },
                    max_scenarios,
                );
                if (!alt_inputs.is_empty() && alt_inputs != boundary_inputs) || alt_ret_args != nominal_ret_args {
                    let alt_in = if !alt_inputs.is_empty() {
                        alt_inputs.clone()
                    } else {
                        boundary_inputs.clone()
                    };
                    push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        ScenarioDefinition {
                            name: format!("{}_invoke_returned_alt", target_prefix),
                            mode: ScenarioMode::SymbolicContract,
                            locked: false,
                            stale: false,
                            skipped: false,
                            skip_reason: None,
                            tags: vec!["higher_order".to_string(), "branch_coverage".to_string()],
                            mocks: Vec::new(),
                            setup_calls: Vec::new(),
                            post_calls: Vec::new(),
                            invoke_returned_args: Some(alt_ret_args),
                            factory: default_factory.clone(),
                            concrete_class: None,
                            concrete_source_file: None,
                            constructor_overrides: BTreeMap::new(),
                            metadata_seeds: Vec::new(),
                            seams: SeamConfig::default(),
                            inputs: Value::Object(alt_in),
                            expected: ExpectedOutcome {
                                outcome: OutcomeKind::Return,
                                expected_type: None,
                                value: None,
                                exception_type: None,
                                message_contains: None,
                                expected_events: Vec::new(),
                            },
                        },
                        max_scenarios,
                    );
                }
            } else {
                push_unique_scenario(
                    &mut scenarios,
                    &mut seen_fps,
                    ScenarioDefinition {
                        name: format!("{}_invoke_returned", target_prefix),
                        mode: ScenarioMode::SymbolicContract,
                        locked: false,
                        stale: false,
                        skipped: false,
                        skip_reason: None,
                        tags: vec!["higher_order".to_string(), "branch_coverage".to_string()],
                        mocks: Vec::new(),
                        setup_calls: Vec::new(),
                        post_calls: Vec::new(),
                        invoke_returned_args: Some(Vec::new()),
                        factory: default_factory.clone(),
                        concrete_class: None,
                        concrete_source_file: None,
                        constructor_overrides: BTreeMap::new(),
                        metadata_seeds: Vec::new(),
                        seams: SeamConfig::default(),
                        inputs: Value::Object(boundary_inputs.clone()),
                        expected: ExpectedOutcome {
                            outcome: OutcomeKind::Return,
                            expected_type: None,
                            value: None,
                            exception_type: None,
                            message_contains: None,
                            expected_events: Vec::new(),
                        },
                    },
                    max_scenarios,
                );
                if !alt_inputs.is_empty() && alt_inputs != boundary_inputs {
                    push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        ScenarioDefinition {
                            name: format!("{}_invoke_returned_alt", target_prefix),
                            mode: ScenarioMode::SymbolicContract,
                            locked: false,
                            stale: false,
                            skipped: false,
                            skip_reason: None,
                            tags: vec!["higher_order".to_string(), "branch_coverage".to_string()],
                            mocks: Vec::new(),
                            setup_calls: Vec::new(),
                            post_calls: Vec::new(),
                            invoke_returned_args: Some(vec![json!(10)]),
                            factory: default_factory.clone(),
                            concrete_class: None,
                            concrete_source_file: None,
                            constructor_overrides: BTreeMap::new(),
                            metadata_seeds: Vec::new(),
                            seams: SeamConfig::default(),
                            inputs: Value::Object(alt_inputs.clone()),
                            expected: ExpectedOutcome {
                                outcome: OutcomeKind::Return,
                                expected_type: None,
                                value: None,
                                exception_type: None,
                                message_contains: None,
                                expected_events: Vec::new(),
                            },
                        },
                        max_scenarios,
                    );
                }
            }
        }

        // 1c-post. Stage 1: Post-call chaining on returned builders / query objects (`post_calls`)
        if let Some(ref raw_rt) = target.signature.return_type {
            if let Some(rt) = unwrap_return_type(raw_rt) {
                if let Some(ret_cls) = index.resolve_class(rt).or_else(|| index.resolve_implementer(rt)) {
                    if !ret_cls.consumer_methods.is_empty() {
                        let target_method_name = split_class_method(&target.id).map(|(_, m)| m);
                        let same_class = target.kind == TargetKind::Method
                            && owner_cls
                                .map(|o| o == ret_cls.name || short_name_of(o) == ret_cls.short_name)
                                .unwrap_or(false);
                        let is_static_factory = target_method_name
                            .map(|tm| {
                                target.signature.static_factories.iter().any(|f| f.name == tm)
                                    || ret_cls.static_factories.iter().any(|f| f.name == tm)
                            })
                            .unwrap_or(false);
                        let is_fluent_builder = target_method_name
                            .map(is_fluent_builder_method)
                            .unwrap_or(false);
                        if !same_class || is_static_factory || is_fluent_builder {
                            for (m_name, m_params) in ret_cls
                                .consumer_methods
                                .iter()
                                .filter(|(m, _)| !(same_class && Some(m.as_str()) == target_method_name))
                                .take(2)
                            {
                                let post_args: Vec<Value> = m_params
                                    .iter()
                                    .map(|p| synthesize_value_for_param(p, index, source_file, false, &profile, 0, max_depth))
                                    .collect();
                                push_unique_scenario(
                                    &mut scenarios,
                                    &mut seen_fps,
                                    ScenarioDefinition {
                                        name: format!("{}_post_{}", target_prefix, sanitize_tag(m_name)),
                                        mode: ScenarioMode::SymbolicContract,
                                        locked: false,
                                        stale: false,
                                        skipped: false,
                                        skip_reason: None,
                                        tags: vec!["post_call_chain".to_string(), "branch_coverage".to_string()],
                                        mocks: Vec::new(),
                                        setup_calls: Vec::new(),
                                        post_calls: vec![SetupCall {
                                            method: m_name.clone(),
                                            args: post_args,
                                        }],
                                        invoke_returned_args: None,
                                        factory: default_factory.clone(),
                                        concrete_class: None,
                                        concrete_source_file: None,
                                        constructor_overrides: BTreeMap::new(),
                                        metadata_seeds: Vec::new(),
                                        seams: SeamConfig::default(),
                                        inputs: Value::Object(boundary_inputs.clone()),
                                        expected: ExpectedOutcome {
                                            outcome: OutcomeKind::Return,
                                            expected_type: None,
                                            value: None,
                                            exception_type: None,
                                            message_contains: None,
                                            expected_events: Vec::new(),
                                        },
                                    },
                                    max_scenarios,
                                );
                            }
                        }
                    }
                }
            }
        }

        // 1d. Branch-guided input synthesis (`eq:`, `branch_num:`, `cmp:`, `regex:`) + Enum / Literal union enumeration
        let mut branch_count = 0usize;
        for param in &target.signature.parameters {
            let resolved_cs = index.resolve_dynamic_constraints_for_file(source_file, &param.constraints, 0);
            let pt_lower = param.param_type.to_lowercase();
            let is_float = pt_lower.contains("float") || pt_lower.contains("double");

            // Numeric bracketing for `cmp:<op>:<n>` and interval bounds
            let mut lower_bound: Option<f64> = None;
            let mut upper_bound: Option<f64> = None;
            let mut cmp_count = 0usize;
            for c in &resolved_cs {
                if cmp_count >= 4 {
                    break;
                }
                if let Some(rest) = c.strip_prefix("cmp:") {
                    if let Some((op, num_str)) = rest.split_once(':') {
                        if let Ok(n) = num_str.parse::<f64>() {
                            match op {
                                ">" | ">=" => lower_bound = Some(lower_bound.map_or(n, |cur| cur.max(n))),
                                "<" | "<=" => upper_bound = Some(upper_bound.map_or(n, |cur| cur.min(n))),
                                _ => {}
                            }
                            let neighbor = if matches!(op, "<" | "<=") {
                                if is_float || num_str.contains('.') { json!(n - 0.5) } else { json!((n as i64) - 1) }
                            } else if is_float || num_str.contains('.') {
                                json!(n + 0.5)
                            } else {
                                json!((n as i64) + 1)
                            };
                            let exact_val = if is_float || num_str.contains('.') {
                                json!(n)
                            } else {
                                json!(n as i64)
                            };
                            for (suffix, val) in [("exact", exact_val), ("adj", neighbor)] {
                                let mut inputs = boundary_inputs.clone();
                                inputs.insert(param.name.clone(), val);
                                let sc_name = format!(
                                    "{}_cmp_{}_{}_{}",
                                    target_prefix,
                                    param.name,
                                    sanitize_tag(num_str),
                                    suffix
                                );
                                push_unique_scenario(
                                    &mut scenarios,
                                    &mut seen_fps,
                                    make_simple_scenario(
                                        sc_name,
                                        vec!["numeric_boundary".to_string(), "branch_coverage".to_string()],
                                        default_factory.clone(),
                                        BTreeMap::new(),
                                        Value::Object(inputs),
                                        target.signature.return_type.as_deref(),
                                    ),
                                    max_scenarios,
                                );
                            }
                            cmp_count += 1;
                        }
                    }
                }
            }
            if let (Some(lo), Some(hi)) = (lower_bound, upper_bound) {
                if hi > lo + 1.0 {
                    let mid = (lo + hi) / 2.0;
                    let mid_val = if is_float { json!(mid) } else { json!(mid.round() as i64) };
                    let below_val = if is_float { json!(lo - 1.0) } else { json!((lo as i64) - 1) };
                    let above_val = if is_float { json!(hi + 1.0) } else { json!((hi as i64) + 1) };
                    for (tag, val) in [("mid", mid_val), ("below", below_val), ("above", above_val)] {
                        let mut inputs = boundary_inputs.clone();
                        inputs.insert(param.name.clone(), val);
                        push_unique_scenario(
                            &mut scenarios,
                            &mut seen_fps,
                            make_simple_scenario(
                                format!("{}_range_{}_{}", target_prefix, param.name, tag),
                                vec!["numeric_range".to_string(), "branch_coverage".to_string()],
                                default_factory.clone(),
                                BTreeMap::new(),
                                Value::Object(inputs),
                                target.signature.return_type.as_deref(),
                            ),
                            max_scenarios,
                        );
                    }
                }
            }

            // Explicit eq / branch_num / negative regex counter-examples
            for constraint in &resolved_cs {
                if branch_count >= 10 {
                    break;
                }
                if let Some(pat) = constraint.strip_prefix("regex:") {
                    if let Some(bad) = invalid_sample_from_regex(pat) {
                        let mut inputs = boundary_inputs.clone();
                        inputs.insert(param.name.clone(), json!(bad));
                        push_unique_scenario(
                            &mut scenarios,
                            &mut seen_fps,
                            make_simple_scenario(
                                format!("{}_branch_{}_invalid_regex", target_prefix, param.name),
                                vec!["negative_regex".to_string(), "branch_coverage".to_string()],
                                default_factory.clone(),
                                BTreeMap::new(),
                                Value::Object(inputs),
                                target.signature.return_type.as_deref(),
                            ),
                            max_scenarios,
                        );
                        branch_count += 1;
                    }
                    continue;
                }

                let branch_val = if let Some(lit) = constraint.strip_prefix("eq:") {
                    Some((json!(lit), sanitize_tag(lit)))
                } else if let Some(num_str) = constraint.strip_prefix("branch_num:") {
                    num_str.parse::<i64>().ok().map(|n| (json!(n), sanitize_tag(num_str)))
                } else {
                    None
                };
                if let Some((val, tag)) = branch_val {
                    let mut inputs = Map::new();
                    for other in &target.signature.parameters {
                        if other.name == param.name {
                            inputs.insert(param.name.clone(), val.clone());
                        } else {
                            inputs.insert(
                                other.name.clone(),
                                boundary_inputs.get(&other.name).cloned().unwrap_or_else(|| {
                                    synthesize_value_for_param(other, index, source_file, false, &profile, 0, max_depth)
                                }),
                            );
                        }
                    }
                    let sc_name = format!("{}_branch_{}_{}", target_prefix, param.name, tag);
                    if push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        make_simple_scenario(
                            sc_name,
                            vec!["branch_guided".to_string(), "branch_coverage".to_string()],
                            default_factory.clone(),
                            BTreeMap::new(),
                            Value::Object(inputs),
                            target.signature.return_type.as_deref(),
                        ),
                        max_scenarios,
                    ) {
                        branch_count += 1;
                    }
                }
            }

            // Stage 6: Structural string token samples (`struct_sample:<sample>`)
            let mut struct_count = 0usize;
            for constraint in &resolved_cs {
                if struct_count >= 2 {
                    break;
                }
                if let Some(sample) = constraint.strip_prefix("struct_sample:") {
                    let mut inputs = boundary_inputs.clone();
                    inputs.insert(param.name.clone(), json!(sample));
                    let sc_name = format!("{}_struct_{}_{}", target_prefix, param.name, struct_count + 1);
                    if push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        make_simple_scenario(
                            sc_name,
                            vec!["struct_token".to_string(), "branch_coverage".to_string()],
                            default_factory.clone(),
                            BTreeMap::new(),
                            Value::Object(inputs),
                            target.signature.return_type.as_deref(),
                        ),
                        max_scenarios,
                    ) {
                        struct_count += 1;
                    }
                }
            }

            // Enum & literal union enumeration (up to 4 distinct cases)
            let variants = enumerate_param_variants(&param.param_type, index);
            if variants.len() >= 2 {
                for (tag, val) in variants.into_iter().take(4) {
                    let mut inputs = boundary_inputs.clone();
                    inputs.insert(param.name.clone(), val);
                    push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        make_simple_scenario(
                            format!("{}_enum_{}_{}", target_prefix, param.name, sanitize_tag(&tag)),
                            vec!["enum_variant".to_string(), "branch_coverage".to_string()],
                            default_factory.clone(),
                            BTreeMap::new(),
                            Value::Object(inputs),
                            target.signature.return_type.as_deref(),
                        ),
                        max_scenarios,
                    );
                }
            }
        }

        // 1d-loop. Loop-unrolled collection sizing (`max_loop_unroll`)
        if self.config.max_loop_unroll >= 2 {
            let unroll_n = self.config.max_loop_unroll.min(3);
            if let Some(col_param) = target.signature.parameters.iter().find(|p| {
                is_collection_type(&p.param_type)
                    || (p.constraints.iter().any(|c| c == "loop_iter")
                        && p.param_type.to_lowercase() != "string"
                        && !is_string_name_hint(&p.name))
            }) {
                let empty_val = empty_collection_for_type(&col_param.param_type);
                let mut empty_inputs = boundary_inputs.clone();
                empty_inputs.insert(col_param.name.clone(), empty_val);
                push_unique_scenario(
                    &mut scenarios,
                    &mut seen_fps,
                    make_simple_scenario(
                        format!("{}_loop_empty", target_prefix),
                        vec!["loop_unroll".to_string(), "branch_coverage".to_string()],
                        default_factory.clone(),
                        BTreeMap::new(),
                        Value::Object(empty_inputs),
                        target.signature.return_type.as_deref(),
                    ),
                    max_scenarios,
                );

                let multi_val = multi_element_collection_for_type(
                    &col_param.param_type,
                    &col_param.name,
                    unroll_n,
                    index,
                    source_file,
                    &profile,
                    max_depth,
                );
                let mut multi_inputs = boundary_inputs.clone();
                multi_inputs.insert(col_param.name.clone(), multi_val);
                push_unique_scenario(
                    &mut scenarios,
                    &mut seen_fps,
                    make_simple_scenario(
                        format!("{}_loop_multi", target_prefix),
                        vec!["loop_unroll".to_string(), "branch_coverage".to_string()],
                        default_factory.clone(),
                        BTreeMap::new(),
                        Value::Object(multi_inputs),
                        target.signature.return_type.as_deref(),
                    ),
                    max_scenarios,
                );
            }
        }

        // 1d-rel. Relational (`rel:`), linear arithmetic (`arith:`) & compound MC/DC (`compound:`) synthesis
        if !target.relational_constraints.is_empty() {
            for rc in target.relational_constraints.iter().take(6) {
                if let Some(rel_expr) = rc.strip_prefix("rel:") {
                    for (tag, ovs) in solve_relational_cases(rel_expr, &target.signature.parameters) {
                        let mut inputs = boundary_inputs.clone();
                        for (k, v) in ovs {
                            inputs.insert(k, v);
                        }
                        push_unique_scenario(
                            &mut scenarios,
                            &mut seen_fps,
                            make_simple_scenario(
                                format!("{}_rel_{}", target_prefix, sanitize_tag(&format!("{}_{}", rel_expr, tag))),
                                vec!["relational".to_string(), "branch_coverage".to_string()],
                                default_factory.clone(),
                                BTreeMap::new(),
                                Value::Object(inputs),
                                target.signature.return_type.as_deref(),
                            ),
                            max_scenarios,
                        );
                    }
                } else if let Some(arith_expr) = rc.strip_prefix("arith:") {
                    for (tag, ovs) in solve_linear_arith_cases(arith_expr, &target.signature.parameters) {
                        let mut inputs = boundary_inputs.clone();
                        for (k, v) in ovs {
                            inputs.insert(k, v);
                        }
                        push_unique_scenario(
                            &mut scenarios,
                            &mut seen_fps,
                            make_simple_scenario(
                                format!("{}_arith_{}_{}", target_prefix, sanitize_tag(arith_expr), tag),
                                vec!["linear_arith".to_string(), "branch_coverage".to_string()],
                                default_factory.clone(),
                                BTreeMap::new(),
                                Value::Object(inputs),
                                target.signature.return_type.as_deref(),
                            ),
                            max_scenarios,
                        );
                    }
                } else if let Some(comp_expr) = rc.strip_prefix("compound:") {
                    for (idx_case, ovs) in solve_compound_mcdc(comp_expr, &target.signature.parameters)
                        .into_iter()
                        .enumerate()
                    {
                        let mut inputs = boundary_inputs.clone();
                        for (k, v) in ovs {
                            inputs.insert(k, v);
                        }
                        push_unique_scenario(
                            &mut scenarios,
                            &mut seen_fps,
                            make_simple_scenario(
                                format!("{}_mcdc_{}_{}", target_prefix, sanitize_tag(comp_expr), idx_case + 1),
                                vec!["mcdc".to_string(), "branch_coverage".to_string()],
                                default_factory.clone(),
                                BTreeMap::new(),
                                Value::Object(inputs),
                                target.signature.return_type.as_deref(),
                            ),
                            max_scenarios,
                        );
                    }
                }
            }
        }

        // 1d-ctor. Constructor & static-factory argument variation
        if target.kind == TargetKind::Method && !target.signature.constructor_args.is_empty() && !target.signature.private_constructor {
            let mut ctor_vars = 0usize;
            for cp in &target.signature.constructor_args {
                if ctor_vars >= 4 {
                    break;
                }
                let cs = index.resolve_dynamic_constraints_for_file(source_file, &cp.constraints, 0);
                let mut candidates: Vec<(String, Value)> = Vec::new();
                for c in &cs {
                    if let Some(lit) = c.strip_prefix("eq:") {
                        candidates.push((sanitize_tag(lit), json!(lit)));
                    } else if let Some(rest) = c.strip_prefix("cmp:") {
                        if let Some((op, ns)) = rest.split_once(':') {
                            if let Ok(n) = ns.parse::<i64>() {
                                let v = if matches!(op, "<" | "<=") { n - 1 } else { n + 1 };
                                candidates.push((format!("adj_{}", sanitize_tag(ns)), json!(v)));
                            }
                        }
                    } else if let Some(ns) = c.strip_prefix("branch_num:") {
                        if let Ok(n) = ns.parse::<i64>() {
                            candidates.push((sanitize_tag(ns), json!(n)));
                        }
                    }
                }
                if matches!(cp.param_type.to_lowercase().as_str(), "bool" | "boolean") {
                    candidates.push(("true".to_string(), json!(true)));
                    candidates.push(("false".to_string(), json!(false)));
                }
                let cp_t = cp.param_type.trim();
                let cp_tl = cp_t.to_lowercase();
                if cp_t.starts_with('?')
                    || cp_tl.contains("| null")
                    || cp_tl.contains("|null")
                    || cp_tl.contains("| undefined")
                    || cp.default_value.is_some()
                    || cs.iter().any(|c| c == "nullable_guard")
                {
                    let present_val = synthesize_present_value_for_optional(cp, &cs, index, source_file, &profile, max_depth);
                    candidates.push(("present".to_string(), present_val));
                    let allow_ctor_null = if profile.strict_null_types {
                        !is_strictly_non_nullable_typed(cp_t) || matches!(cp.default_value, Some(Value::Null))
                    } else {
                        cp_t.starts_with('?')
                            || cp_tl.contains("| null")
                            || cp_tl.contains("|null")
                            || cp_tl.contains("| undefined")
                            || cs.iter().any(|c| c == "nullable_guard")
                            || matches!(cp.default_value, None | Some(Value::Null))
                    };
                    if allow_ctor_null {
                        candidates.push(("null".to_string(), Value::Null));
                    }
                }
                if cp_tl == "string" {
                    candidates.push(("empty".to_string(), json!("")));
                    candidates.push(("words".to_string(), json!("foo bar")));
                } else if cp_tl == "array"
                    || cp_tl == "iterable"
                    || cp_tl.ends_with("[]")
                    || cp_tl.starts_with("array<")
                {
                    candidates.push(("empty_arr".to_string(), json!([])));
                    candidates.push(("populated_arr".to_string(), json!(["test"])));
                }
                for (et, ev) in enumerate_param_variants(&cp.param_type, index).into_iter().take(2) {
                    candidates.push((et, ev));
                }
                for (tag, val) in candidates.into_iter().take(2) {
                    if ctor_vars >= 4 {
                        break;
                    }
                    let mut overrides = BTreeMap::new();
                    overrides.insert(cp.name.clone(), val);
                    if push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        make_simple_scenario(
                            format!("{}_ctor_{}_{}", target_prefix, cp.name, tag),
                            vec!["ctor_variation".to_string(), "branch_coverage".to_string()],
                            default_factory.clone(),
                            overrides,
                            Value::Object(boundary_inputs.clone()),
                            target.signature.return_type.as_deref(),
                        ),
                        max_scenarios,
                    ) {
                        ctor_vars += 1;
                    }
                }
            }
        }
        if let Some(f_sig) = chosen_factory_sig {
            let mut f_vars = 0usize;
            for (f_idx, fp) in f_sig.parameters.iter().enumerate() {
                if f_vars >= 3 {
                    break;
                }
                let mut f_candidates: Vec<(String, Value)> = Vec::new();
                for c in &fp.constraints {
                    if let Some(lit) = c.strip_prefix("eq:") {
                        f_candidates.push((sanitize_tag(lit), json!(lit)));
                    } else if let Some(ns) = c.strip_prefix("branch_num:") {
                        if let Ok(n) = ns.parse::<i64>() {
                            f_candidates.push((sanitize_tag(ns), json!(n)));
                        }
                    }
                }
                if matches!(fp.param_type.to_lowercase().as_str(), "bool" | "boolean") {
                    f_candidates.push(("alt_bool".to_string(), json!(true)));
                }
                for (et, ev) in enumerate_param_variants(&fp.param_type, index).into_iter().take(2) {
                    f_candidates.push((et, ev));
                }
                for (tag, val) in f_candidates.into_iter().take(2) {
                    if f_vars >= 3 {
                        break;
                    }
                    let mut fargs: Vec<Value> = f_sig
                        .parameters
                        .iter()
                        .map(|p| synthesize_value_for_param(p, index, source_file, false, &profile, 0, max_depth))
                        .collect();
                    fargs[f_idx] = val;
                    if push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        make_simple_scenario(
                            format!("{}_factory_{}_{}", target_prefix, fp.name, tag),
                            vec!["factory_variation".to_string(), "branch_coverage".to_string()],
                            Some(SetupCall {
                                method: f_sig.name.clone(),
                                args: fargs,
                            }),
                            BTreeMap::new(),
                            Value::Object(boundary_inputs.clone()),
                            target.signature.return_type.as_deref(),
                        ),
                        max_scenarios,
                    ) {
                        f_vars += 1;
                    }
                }
            }
        }

        // 1d-props. Object-shape scenario when non-class parameters have `prop:*` constraints
        let has_prop_constraints = target
            .signature
            .parameters
            .iter()
            .any(|p| {
                has_prop_constraint(&p.constraints)
                    && index.resolve_class(strip_nullable_type(&p.param_type)).is_none()
            });
        if has_prop_constraints {
            let mut prop_inputs = Map::new();
            for p in &target.signature.parameters {
                if has_prop_constraint(&p.constraints)
                    && index.resolve_class(strip_nullable_type(&p.param_type)).is_none()
                {
                    prop_inputs.insert(p.name.clone(), synthesize_object_from_prop_constraints(&p.constraints));
                } else {
                    prop_inputs.insert(
                        p.name.clone(),
                        synthesize_value_for_param(p, index, source_file, false, &profile, 0, max_depth),
                    );
                }
            }
            push_unique_scenario(
                &mut scenarios,
                &mut seen_fps,
                make_simple_scenario(
                    format!("{}_with_props", target_prefix),
                    vec!["object_shape".to_string(), "branch_coverage".to_string()],
                    default_factory.clone(),
                    BTreeMap::new(),
                    Value::Object(prop_inputs),
                    target.signature.return_type.as_deref(),
                ),
                max_scenarios,
            );
        }

        // 1d-polarity. Isolated per-param union, bool, nullable/optional, options-object, type-guard, and NaN/Date variants
        synthesize_branch_polarity_scenarios(
            target,
            &target_prefix,
            &default_factory,
            &boundary_inputs,
            index,
            source_file,
            &profile,
            max_depth,
            max_scenarios,
            &mut scenarios,
            &mut seen_fps,
        );

        // 1e. Type-aware mock returns, boolean flips, multi-factory variants, sequential mocks, & proactive error mocks
        if !target.signature.constructor_args.is_empty() {
            let mut unique_effects: Vec<(&str, &str, Option<&str>)> = Vec::new();
            let mut seen_targets = HashSet::new();
            for eff in &target.detected_side_effects {
                if eff.mockable
                    && (eff.effect_type == "interface_call" || eff.effect_type == "service_call")
                    && seen_targets.insert(eff.target.clone())
                {
                    let (dep_name, dep_method) = eff
                        .target
                        .split_once('.')
                        .or_else(|| eff.target.split_once("::"))
                        .unwrap_or(("", eff.target.as_str()));
                    let dep_type = target
                        .signature
                        .constructor_args
                        .iter()
                        .find(|p| p.name == dep_name)
                        .map(|p| p.param_type.as_str())
                        .unwrap_or("");
                    let ret_type = if !dep_type.is_empty() {
                        index.resolve_method_return_type(dep_type, dep_method)
                    } else {
                        None
                    };
                    unique_effects.push((eff.target.as_str(), dep_method, ret_type));
                }
            }

            if !unique_effects.is_empty() {
                // Base type-aware mocked dependency scenario
                let inline_mocks: Vec<MockReferenceOrInline> = unique_effects
                    .iter()
                    .map(|(eff_target, _m, ret_ty)| {
                        let mock_ret = if let Some(rt) = ret_ty {
                            synthesize_value_for_type(rt, _m, index, source_file, true, &profile, 0, max_depth)
                        } else {
                            synthesize_mock_return_for_target(eff_target)
                        };
                        make_inline_mock(eff_target, mock_ret)
                    })
                    .collect();

                push_unique_scenario(
                    &mut scenarios,
                    &mut seen_fps,
                    ScenarioDefinition {
                        name: format!("{}_with_mocked_dep", target_prefix),
                        mode: ScenarioMode::SymbolicContract,
                        locked: false,
                        stale: false,
                        skipped: false,
                        skip_reason: None,
                        tags: vec!["mocked_dependency".to_string(), "branch_coverage".to_string()],
                        mocks: inline_mocks,
                        setup_calls: Vec::new(),
                        post_calls: Vec::new(),
                        invoke_returned_args: None,
                        factory: default_factory.clone(),
                        concrete_class: None,
                        concrete_source_file: None,
                        constructor_overrides: BTreeMap::new(),
                        metadata_seeds: Vec::new(),
                        seams: SeamConfig::default(),
                        inputs: Value::Object(boundary_inputs.clone()),
                        expected: ExpectedOutcome {
                            outcome: OutcomeKind::Return,
                            expected_type: target.signature.return_type.clone(),
                            value: target.signature.return_type.as_deref().map(default_return_for_type),
                            exception_type: None,
                            message_contains: None,
                            expected_events: Vec::new(),
                        },
                    },
                    max_scenarios,
                );

                // Sequential multi-return mock scenarios
                let seq_len = self.config.max_loop_unroll.max(2).min(3);
                for seq_target in target.sequential_mock_targets.iter().take(2) {
                    if let Some((_, dep_method, ret_ty)) = unique_effects.iter().find(|(t, _, _)| t == seq_target) {
                        let first_ret = if let Some(rt) = ret_ty {
                            synthesize_value_for_type(rt, dep_method, index, source_file, false, &profile, 0, max_depth)
                        } else {
                            synthesize_mock_return_for_target(seq_target)
                        };
                        let second_ret = if first_ret.is_boolean() {
                            json!(!first_ret.as_bool().unwrap_or(false))
                        } else if let Some(rt) = ret_ty {
                            if let Some(ret_cls) = index.resolve_class(rt) {
                                if ret_cls.static_factories.len() >= 2 {
                                    let f = &ret_cls.static_factories[1];
                                    let fargs: Vec<Value> = f
                                        .parameters
                                        .iter()
                                        .map(|p| synthesize_value_for_param(p, index, source_file, false, &profile, 1, max_depth))
                                        .collect();
                                    json!({ "$type": ret_cls.name, "$factory": f.name, "$ctor": fargs })
                                } else {
                                    Value::Null
                                }
                            } else {
                                Value::Null
                            }
                        } else {
                            Value::Null
                        };
                        let mut returns_seq = vec![
                            FixtureReturn { return_value: Some(first_ret.clone()), exception: None },
                            FixtureReturn { return_value: Some(second_ret), exception: None },
                        ];
                        if seq_len >= 3 {
                            returns_seq.push(FixtureReturn { return_value: Some(first_ret), exception: None });
                        }
                        let seq_mock = MockReferenceOrInline::Inline(FixtureDefinition {
                            target: seq_target.clone(),
                            when_args: Vec::new(),
                            returns: returns_seq,
                            mutate_args: BTreeMap::new(),
                            expect_calls: None,
                        });
                        let mut mocks = vec![seq_mock];
                        for (other_t, other_m, other_rt) in &unique_effects {
                            if other_t != seq_target {
                                let v = if let Some(rt) = other_rt {
                                    synthesize_value_for_type(rt, other_m, index, source_file, true, &profile, 0, max_depth)
                                } else {
                                    synthesize_mock_return_for_target(other_t)
                                };
                                mocks.push(make_inline_mock(other_t, v));
                            }
                        }
                        push_unique_scenario(
                            &mut scenarios,
                            &mut seen_fps,
                            ScenarioDefinition {
                                name: format!("{}_mock_seq_{}", target_prefix, sanitize_tag(dep_method)),
                                mode: ScenarioMode::SymbolicContract,
                                locked: false,
                                stale: false,
                                skipped: false,
                                skip_reason: None,
                                tags: vec!["mock_sequential".to_string(), "branch_coverage".to_string()],
                                mocks,
                                setup_calls: Vec::new(),
                                post_calls: Vec::new(),
                                invoke_returned_args: None,
                                factory: default_factory.clone(),
                                concrete_class: None,
                                concrete_source_file: None,
                                constructor_overrides: BTreeMap::new(),
                                metadata_seeds: Vec::new(),
                                seams: SeamConfig::default(),
                                inputs: Value::Object(boundary_inputs.clone()),
                                expected: ExpectedOutcome {
                                    outcome: OutcomeKind::Return,
                                    expected_type: target.signature.return_type.clone(),
                                    value: target.signature.return_type.as_deref().map(default_return_for_type),
                                    exception_type: None,
                                    message_contains: None,
                                    expected_events: Vec::new(),
                                },
                            },
                            max_scenarios,
                        );
                    }
                }

                // Proactive error-path mock when method contains a try/catch block
                if target.has_catch_block {
                    let (first_t, first_m, _) = unique_effects[0];
                    let exc_type = profile.default_exception_type;
                    let mut mocks = vec![MockReferenceOrInline::Inline(FixtureDefinition {
                        target: first_t.to_string(),
                        when_args: Vec::new(),
                        returns: vec![FixtureReturn {
                            return_value: None,
                            exception: Some(FixtureException {
                                exception_type: exc_type.to_string(),
                                message: Some("simulated dependency failure".to_string()),
                            }),
                        }],
                        mutate_args: BTreeMap::new(),
                        expect_calls: None,
                    })];
                    for &(other_t, other_m, other_rt) in unique_effects.iter().skip(1) {
                        let v = if let Some(rt) = other_rt {
                            synthesize_value_for_type(rt, other_m, index, source_file, true, &profile, 0, max_depth)
                        } else {
                            synthesize_mock_return_for_target(other_t)
                        };
                        mocks.push(make_inline_mock(other_t, v));
                    }
                    push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        ScenarioDefinition {
                            name: format!("{}_mock_throws_{}", target_prefix, sanitize_tag(first_m)),
                            mode: ScenarioMode::SymbolicContract,
                            locked: false,
                            stale: false,
                            skipped: false,
                            skip_reason: None,
                            tags: vec!["mock_exception".to_string(), "exception_path".to_string()],
                            mocks,
                            setup_calls: Vec::new(),
                            post_calls: Vec::new(),
                            invoke_returned_args: None,
                            factory: default_factory.clone(),
                            concrete_class: None,
                            concrete_source_file: None,
                            constructor_overrides: BTreeMap::new(),
                            metadata_seeds: Vec::new(),
                            seams: SeamConfig::default(),
                            inputs: Value::Object(boundary_inputs.clone()),
                            expected: ExpectedOutcome {
                                outcome: OutcomeKind::Return,
                                expected_type: target.signature.return_type.clone(),
                                value: target.signature.return_type.as_deref().map(default_return_for_type),
                                exception_type: None,
                                message_contains: None,
                                expected_events: Vec::new(),
                            },
                        },
                        max_scenarios,
                    );
                }

                // Boolean branch flips if any mocked method returns bool
                let has_bool_mock = unique_effects.iter().any(|(_, m, rt)| {
                    let ml = m.to_lowercase();
                    rt.map(|r| r.contains("bool")).unwrap_or(false)
                        || ml.starts_with("is")
                        || ml.starts_with("has")
                        || ml.starts_with("can")
                });
                if has_bool_mock {
                    for bool_val in [true, false] {
                        let mocks: Vec<MockReferenceOrInline> = unique_effects
                            .iter()
                            .map(|(eff_target, m, rt)| {
                                let ml = m.to_lowercase();
                                let is_bool = rt.map(|r| r.contains("bool")).unwrap_or(false)
                                    || ml.starts_with("is")
                                    || ml.starts_with("has")
                                    || ml.starts_with("can");
                                let val = if is_bool {
                                    json!(bool_val)
                                } else if let Some(rt) = rt {
                                    synthesize_value_for_type(rt, m, index, source_file, true, &profile, 0, max_depth)
                                } else {
                                    synthesize_mock_return_for_target(eff_target)
                                };
                                make_inline_mock(eff_target, val)
                            })
                            .collect();
                        push_unique_scenario(
                            &mut scenarios,
                            &mut seen_fps,
                            ScenarioDefinition {
                                name: format!("{}_mock_{}", target_prefix, bool_val),
                                mode: ScenarioMode::SymbolicContract,
                                locked: false,
                                stale: false,
                                skipped: false,
                                skip_reason: None,
                                tags: vec!["mock_branch_flip".to_string(), "branch_coverage".to_string()],
                                mocks,
                                setup_calls: Vec::new(),
                                post_calls: Vec::new(),
                                invoke_returned_args: None,
                                factory: default_factory.clone(),
                                concrete_class: None,
                                concrete_source_file: None,
                                constructor_overrides: BTreeMap::new(),
                                metadata_seeds: Vec::new(),
                                seams: SeamConfig::default(),
                                inputs: Value::Object(boundary_inputs.clone()),
                                expected: ExpectedOutcome {
                                    outcome: OutcomeKind::Return,
                                    expected_type: target.signature.return_type.clone(),
                                    value: target.signature.return_type.as_deref().map(default_return_for_type),
                                    exception_type: None,
                                    message_contains: None,
                                    expected_events: Vec::new(),
                                },
                            },
                            max_scenarios,
                        );
                    }
                }

                // Multi-factory return variants
                for (idx_eff, (_eff_target, _m, ret_ty)) in unique_effects.iter().enumerate() {
                    if let Some(rt) = ret_ty {
                        if let Some(ret_cls) = index.resolve_class(rt) {
                            if ret_cls.static_factories.len() >= 2 {
                                for f in ret_cls.static_factories.iter().take(2) {
                                    let fargs: Vec<Value> = f
                                        .parameters
                                        .iter()
                                        .map(|p| synthesize_value_for_param(p, index, source_file, true, &profile, 1, max_depth))
                                        .collect();
                                    let mut dto = json!({
                                        "$type": ret_cls.name,
                                        "$factory": f.name,
                                        "$ctor": fargs
                                    });
                                    if profile.emit_dto_source_file && !ret_cls.source_file.is_empty() {
                                        dto["$source_file"] = json!(ret_cls.source_file);
                                    }
                                    let mut mocks: Vec<MockReferenceOrInline> = Vec::new();
                                    for (j, (other_target, other_m, other_rt)) in unique_effects.iter().enumerate() {
                                        if j == idx_eff {
                                            mocks.push(make_inline_mock(other_target, dto.clone()));
                                        } else {
                                            let val = if let Some(ort) = other_rt {
                                                synthesize_value_for_type(ort, other_m, index, source_file, true, &profile, 0, max_depth)
                                            } else {
                                                synthesize_mock_return_for_target(other_target)
                                            };
                                            mocks.push(make_inline_mock(other_target, val));
                                        }
                                    }
                                    push_unique_scenario(
                                        &mut scenarios,
                                        &mut seen_fps,
                                        ScenarioDefinition {
                                            name: format!("{}_mock_{}", target_prefix, f.name),
                                            mode: ScenarioMode::SymbolicContract,
                                            locked: false,
                                            stale: false,
                                            skipped: false,
                                            skip_reason: None,
                                            tags: vec!["mock_factory_variant".to_string(), "branch_coverage".to_string()],
                                            mocks,
                                            setup_calls: Vec::new(),
                                            post_calls: Vec::new(),
                                            invoke_returned_args: None,
                                            factory: default_factory.clone(),
                                            concrete_class: None,
                                            concrete_source_file: None,
                                            constructor_overrides: BTreeMap::new(),
                                            metadata_seeds: Vec::new(),
                                            seams: SeamConfig::default(),
                                            inputs: Value::Object(boundary_inputs.clone()),
                                            expected: ExpectedOutcome {
                                                outcome: OutcomeKind::Return,
                                                expected_type: target.signature.return_type.clone(),
                                                value: target.signature.return_type.as_deref().map(default_return_for_type),
                                                exception_type: None,
                                                message_contains: None,
                                                expected_events: Vec::new(),
                                            },
                                        },
                                        max_scenarios,
                                    );
                                }
                            }
                        }
                    }
                }

                // Nullable dependency mock variant
                let nullable_idx = unique_effects.iter().position(|(_, dep_method, ret_ty)| {
                    if let Some(rt) = ret_ty {
                        let rtl = rt.to_lowercase();
                        rt.trim_start().starts_with('?') || rtl.contains("null") || rtl.contains("undefined")
                    } else {
                        let ml = dep_method.to_lowercase();
                        ml.starts_with("get") || ml.starts_with("find")
                    }
                });
                if let Some(n_idx) = nullable_idx {
                    let mocks: Vec<MockReferenceOrInline> = unique_effects
                        .iter()
                        .enumerate()
                        .map(|(j, (eff_target, m, rt))| {
                            if j == n_idx {
                                make_inline_mock(eff_target, Value::Null)
                            } else {
                                let v = if let Some(rt) = rt {
                                    synthesize_value_for_type(rt, m, index, source_file, true, &profile, 0, max_depth)
                                } else {
                                    synthesize_mock_return_for_target(eff_target)
                                };
                                make_inline_mock(eff_target, v)
                            }
                        })
                        .collect();
                    push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        ScenarioDefinition {
                            name: format!("{}_mock_null", target_prefix),
                            mode: ScenarioMode::SymbolicContract,
                            locked: false,
                            stale: false,
                            skipped: false,
                            skip_reason: None,
                            tags: vec!["mock_nullable".to_string(), "branch_coverage".to_string()],
                            mocks,
                            setup_calls: Vec::new(),
                            post_calls: Vec::new(),
                            invoke_returned_args: None,
                            factory: default_factory.clone(),
                            concrete_class: None,
                            concrete_source_file: None,
                            constructor_overrides: BTreeMap::new(),
                            metadata_seeds: Vec::new(),
                            seams: SeamConfig::default(),
                            inputs: Value::Object(boundary_inputs.clone()),
                            expected: ExpectedOutcome {
                                outcome: OutcomeKind::Return,
                                expected_type: target.signature.return_type.clone(),
                                value: target.signature.return_type.as_deref().map(default_return_for_type),
                                exception_type: None,
                                message_contains: None,
                                expected_events: Vec::new(),
                            },
                        },
                        max_scenarios,
                    );
                }

                // Argument-dependent `when_args`, `expect_calls`, and `mutate_args` mock synthesis
                if !target.mock_call_hints.is_empty() {
                    let mut when_groups: BTreeMap<String, Vec<Vec<Value>>> = BTreeMap::new();
                    let mut uncond_counts: BTreeMap<String, usize> = BTreeMap::new();
                    let mut mutate_groups: BTreeMap<(String, usize), BTreeMap<String, Value>> = BTreeMap::new();

                    for hint in &target.mock_call_hints {
                        if !hint.literal_args.is_empty() {
                            let entry = when_groups.entry(hint.target.clone()).or_default();
                            if !entry.contains(&hint.literal_args) && entry.len() < 3 {
                                entry.push(hint.literal_args.clone());
                            }
                        }
                        if hint.unconditional {
                            *uncond_counts.entry(hint.target.clone()).or_insert(0) += 1;
                        }
                        if let (Some(arg_idx), Some(ref prop)) = (hint.mutate_arg_index, &hint.mutate_prop) {
                            let props = mutate_groups.entry((hint.target.clone(), arg_idx)).or_default();
                            if props.len() < 4 {
                                props.insert(prop.clone(), json!("mocked"));
                            }
                        }
                    }

                    // when_args multi-fixture dispatch scenario when >=2 distinct literal calls exist
                    for (dep_t, arg_tuples) in when_groups.into_iter().take(1) {
                        if arg_tuples.len() >= 2 {
                            let (_, dep_m, ret_ty) = unique_effects
                                .iter()
                                .find(|(t, _, _)| *t == dep_t)
                                .copied()
                                .unwrap_or((dep_t.as_str(), dep_t.rsplit(['.', ':']).next().unwrap_or(&dep_t), None));
                            let mut mocks: Vec<MockReferenceOrInline> = Vec::new();
                            for (idx_tup, tup) in arg_tuples.iter().enumerate() {
                                let rv = if idx_tup == 0 {
                                    if let Some(rt) = ret_ty {
                                        synthesize_value_for_type(rt, dep_m, index, source_file, false, &profile, 0, max_depth)
                                    } else {
                                        synthesize_mock_return_for_target(&dep_t)
                                    }
                                } else {
                                    Value::Null
                                };
                                mocks.push(MockReferenceOrInline::Inline(FixtureDefinition {
                                    target: dep_t.clone(),
                                    when_args: tup.clone(),
                                    returns: vec![FixtureReturn { return_value: Some(rv), exception: None }],
                                    mutate_args: BTreeMap::new(),
                                    expect_calls: None,
                                }));
                            }
                            for (other_t, other_m, other_rt) in &unique_effects {
                                if *other_t != dep_t {
                                    let v = if let Some(rt) = other_rt {
                                        synthesize_value_for_type(rt, other_m, index, source_file, true, &profile, 0, max_depth)
                                    } else {
                                        synthesize_mock_return_for_target(other_t)
                                    };
                                    mocks.push(make_inline_mock(other_t, v));
                                }
                            }
                            push_unique_scenario(
                                &mut scenarios,
                                &mut seen_fps,
                                ScenarioDefinition {
                                    name: format!("{}_mock_when_args_{}", target_prefix, sanitize_tag(dep_m)),
                                    mode: ScenarioMode::SymbolicContract,
                                    locked: false,
                                    stale: false,
                                    skipped: false,
                                    skip_reason: None,
                                    tags: vec!["mock_when_args".to_string(), "branch_coverage".to_string()],
                                    mocks,
                                    setup_calls: Vec::new(),
                                    post_calls: Vec::new(),
                                    invoke_returned_args: None,
                                    factory: default_factory.clone(),
                                    concrete_class: None,
                                    concrete_source_file: None,
                                    constructor_overrides: BTreeMap::new(),
                                    metadata_seeds: Vec::new(),
                                    seams: SeamConfig::default(),
                                    inputs: Value::Object(boundary_inputs.clone()),
                                    expected: ExpectedOutcome {
                                        outcome: OutcomeKind::Return,
                                        expected_type: target.signature.return_type.clone(),
                                        value: target.signature.return_type.as_deref().map(default_return_for_type),
                                        exception_type: None,
                                        message_contains: None,
                                        expected_events: Vec::new(),
                                    },
                                },
                                max_scenarios,
                            );
                        }
                    }

                    // expect_calls for unconditional side-effect / void / repeated dependencies
                    if let Some((dep_t, dep_m, ret_ty, cnt)) = uncond_counts
                        .into_iter()
                        .filter(|(_, cnt)| *cnt >= 1)
                        .filter_map(|(dep_t, cnt)| {
                            let (_, dep_m, ret_ty) = unique_effects.iter().find(|(t, _, _)| *t == dep_t)?;
                            let ml = dep_m.to_lowercase();
                            let tl = dep_t.to_lowercase();
                            let is_void = ret_ty.map(|r| r == "void" || r == "null").unwrap_or(false);
                            let is_side_eff = tl.contains("logger")
                                || tl.contains("audit")
                                || ml.starts_with("log")
                                || ml.starts_with("notify")
                                || ml.starts_with("save")
                                || ml.starts_with("record")
                                || ml.starts_with("publish")
                                || ml.starts_with("send")
                                || ml.starts_with("emit")
                                || ml.starts_with("write");
                            if is_void || is_side_eff || cnt >= 2 {
                                Some((dep_t, *dep_m, *ret_ty, cnt))
                            } else {
                                None
                            }
                        })
                        .next()
                    {
                        let val = if let Some(rt) = ret_ty {
                            synthesize_value_for_type(rt, dep_m, index, source_file, true, &profile, 0, max_depth)
                        } else {
                            synthesize_mock_return_for_target(&dep_t)
                        };
                        let mut mocks = vec![MockReferenceOrInline::Inline(FixtureDefinition {
                            target: dep_t.clone(),
                            when_args: Vec::new(),
                            returns: vec![FixtureReturn { return_value: Some(val), exception: None }],
                            mutate_args: BTreeMap::new(),
                            expect_calls: Some(cnt),
                        })];
                        for (other_t, other_m, other_rt) in &unique_effects {
                            if *other_t != dep_t {
                                let v = if let Some(rt) = other_rt {
                                    synthesize_value_for_type(rt, other_m, index, source_file, true, &profile, 0, max_depth)
                                } else {
                                    synthesize_mock_return_for_target(other_t)
                                };
                                mocks.push(make_inline_mock(other_t, v));
                            }
                        }
                        push_unique_scenario(
                            &mut scenarios,
                            &mut seen_fps,
                            ScenarioDefinition {
                                name: format!("{}_mock_expect_calls_{}", target_prefix, sanitize_tag(dep_m)),
                                mode: ScenarioMode::SymbolicContract,
                                locked: false,
                                stale: false,
                                skipped: false,
                                skip_reason: None,
                                tags: vec!["mock_expect_calls".to_string(), "branch_coverage".to_string()],
                                mocks,
                                setup_calls: Vec::new(),
                                post_calls: Vec::new(),
                                invoke_returned_args: None,
                                factory: default_factory.clone(),
                                concrete_class: None,
                                concrete_source_file: None,
                                constructor_overrides: BTreeMap::new(),
                                metadata_seeds: Vec::new(),
                                seams: SeamConfig::default(),
                                inputs: Value::Object(boundary_inputs.clone()),
                                expected: ExpectedOutcome {
                                    outcome: OutcomeKind::Return,
                                    expected_type: target.signature.return_type.clone(),
                                    value: target.signature.return_type.as_deref().map(default_return_for_type),
                                    exception_type: None,
                                    message_contains: None,
                                    expected_events: Vec::new(),
                                },
                            },
                            max_scenarios,
                        );
                    }

                    // mutate_args for out-param / buffer/object mutation hints
                    if let Some(((dep_t, arg_idx), props)) = mutate_groups.into_iter().next() {
                        let (_, dep_m, ret_ty) = unique_effects
                            .iter()
                            .find(|(t, _, _)| *t == dep_t)
                            .copied()
                            .unwrap_or((dep_t.as_str(), dep_t.rsplit(['.', ':']).next().unwrap_or(&dep_t), None));
                        let mut mutate_args = BTreeMap::new();
                        mutate_args.insert(arg_idx.to_string(), Value::Object(props.into_iter().collect()));
                        let val = if let Some(rt) = ret_ty {
                            synthesize_value_for_type(rt, dep_m, index, source_file, true, &profile, 0, max_depth)
                        } else {
                            json!(true)
                        };
                        let mut mocks = vec![MockReferenceOrInline::Inline(FixtureDefinition {
                            target: dep_t.clone(),
                            when_args: Vec::new(),
                            returns: vec![FixtureReturn { return_value: Some(val), exception: None }],
                            mutate_args,
                            expect_calls: None,
                        })];
                        for (other_t, other_m, other_rt) in &unique_effects {
                            if *other_t != dep_t {
                                let v = if let Some(rt) = other_rt {
                                    synthesize_value_for_type(rt, other_m, index, source_file, true, &profile, 0, max_depth)
                                } else {
                                    synthesize_mock_return_for_target(other_t)
                                };
                                mocks.push(make_inline_mock(other_t, v));
                            }
                        }
                        push_unique_scenario(
                            &mut scenarios,
                            &mut seen_fps,
                            ScenarioDefinition {
                                name: format!("{}_mock_mutate_{}", target_prefix, sanitize_tag(dep_m)),
                                mode: ScenarioMode::SymbolicContract,
                                locked: false,
                                stale: false,
                                skipped: false,
                                skip_reason: None,
                                tags: vec!["mock_mutate_args".to_string(), "branch_coverage".to_string()],
                                mocks,
                                setup_calls: Vec::new(),
                                post_calls: Vec::new(),
                                invoke_returned_args: None,
                                factory: default_factory.clone(),
                                concrete_class: None,
                                concrete_source_file: None,
                                constructor_overrides: BTreeMap::new(),
                                metadata_seeds: Vec::new(),
                                seams: SeamConfig::default(),
                                inputs: Value::Object(boundary_inputs.clone()),
                                expected: ExpectedOutcome {
                                    outcome: OutcomeKind::Return,
                                    expected_type: target.signature.return_type.clone(),
                                    value: target.signature.return_type.as_deref().map(default_return_for_type),
                                    exception_type: None,
                                    message_contains: None,
                                    expected_events: Vec::new(),
                                },
                            },
                            max_scenarios,
                        );
                    }
                }
            }
        }

        // 1f. Metadata seeding scenarios (for Reflect.getMetadata / reflector.get targets)
        if !target.metadata_keys.is_empty() {
            let mut seeds = Vec::new();
            let mut class_meta = Map::new();
            for raw_key in &target.metadata_keys {
                let resolved_key = index.resolve_constant(raw_key);
                let val = infer_metadata_value(&resolved_key, &profile);
                class_meta.insert(resolved_key.clone(), val.clone());
                seeds.push(MetadataSeed {
                    key: resolved_key,
                    value: val,
                    target_param: None,
                    on_method: None,
                });
            }

            let mut meta_inputs = Map::new();
            for p in &target.signature.parameters {
                let pn = p.name.to_lowercase();
                let pt = p.param_type.to_lowercase();
                if pn.contains("prototype") {
                    meta_inputs.insert(p.name.clone(), json!({
                        "$type": "DecoratedClass",
                        "kind": "prototype",
                        "metadata": class_meta,
                        "method_name": "handle",
                        "method_metadata": class_meta
                    }));
                } else if pn.contains("instance") || pn.contains("controller") {
                    meta_inputs.insert(p.name.clone(), json!({
                        "$type": "DecoratedClass",
                        "kind": "instance",
                        "metadata": class_meta,
                        "method_name": "handle",
                        "method_metadata": class_meta
                    }));
                } else if pn == "method" || pn == "methodname" || pn == "propertykey" {
                    meta_inputs.insert(p.name.clone(), json!("handle"));
                } else if pn == "target" || pn == "metatype" || pn == "type" || pt.contains("type<") || pt == "function" {
                    meta_inputs.insert(p.name.clone(), json!({
                        "$type": "DecoratedClass",
                        "kind": "class",
                        "metadata": class_meta,
                        "method_name": "handle",
                        "method_metadata": class_meta
                    }));
                } else if pn == "targets" || pt.contains("type<any>[]") || pt.contains("function)[]") {
                    meta_inputs.insert(p.name.clone(), json!([{
                        "$type": "DecoratedClass",
                        "kind": "class",
                        "metadata": class_meta,
                        "method_name": "handle",
                        "method_metadata": class_meta
                    }]));
                } else {
                    meta_inputs.insert(
                        p.name.clone(),
                        synthesize_value_for_param(p, index, source_file, false, &profile, 0, max_depth),
                    );
                }
            }

            push_unique_scenario(
                &mut scenarios,
                &mut seen_fps,
                ScenarioDefinition {
                    name: format!("{}_with_metadata", target_prefix),
                    mode: ScenarioMode::SymbolicContract,
                    locked: false,
                    stale: false,
                    skipped: false,
                    skip_reason: None,
                    tags: vec!["metadata_seed".to_string(), "branch_coverage".to_string()],
                    mocks: Vec::new(),
                    setup_calls: Vec::new(),
                    post_calls: Vec::new(),
                    invoke_returned_args: None,
                    factory: default_factory.clone(),
                    concrete_class: None,
                    concrete_source_file: None,
                    constructor_overrides: BTreeMap::new(),
                    metadata_seeds: seeds,
                    seams: SeamConfig::default(),
                    inputs: Value::Object(meta_inputs),
                    expected: ExpectedOutcome {
                        outcome: OutcomeKind::Return,
                        expected_type: target.signature.return_type.clone(),
                        value: target.signature.return_type.as_deref().map(default_return_for_type),
                        exception_type: None,
                        message_contains: None,
                        expected_events: Vec::new(),
                    },
                },
                max_scenarios,
            );
        }

        // 1g. Global I/O seams & Event emissions
        let mut seams = SeamConfig::default();
        for eff in &target.detected_side_effects {
            if !eff.mockable {
                continue;
            }
            match eff.effect_type.as_str() {
                "clock_read" => {
                    seams.clock_iso = Some("2024-01-15T12:00:00.000Z".to_string());
                }
                "rng" => {
                    seams.rng_seed = Some(42);
                }
                "http_call" => {
                    seams.http_responses.insert(
                        "default".to_string(),
                        json!({ "status": 200, "body": {} }),
                    );
                }
                "fs_read" => {
                    if let Some(lit_path) = eff.target.strip_prefix("fs.read:") {
                        if !lit_path.is_empty() {
                            seams.fs_files.insert(lit_path.to_string(), "clinch".to_string());
                        }
                    }
                    if seams.fs_files.is_empty() {
                        seams.fs_files.insert("default.txt".to_string(), "clinch".to_string());
                    }
                }
                _ => {}
            }
        }
        if !seams.is_empty() {
            let has_http_seam = !seams.http_responses.is_empty();
            push_unique_scenario(
                &mut scenarios,
                &mut seen_fps,
                ScenarioDefinition {
                    name: format!("{}_with_seams", target_prefix),
                    mode: ScenarioMode::SymbolicContract,
                    locked: false,
                    stale: false,
                    skipped: false,
                    skip_reason: None,
                    tags: vec!["io_seam".to_string(), "branch_coverage".to_string()],
                    mocks: Vec::new(),
                    setup_calls: Vec::new(),
                    post_calls: Vec::new(),
                    invoke_returned_args: None,
                    factory: default_factory.clone(),
                    concrete_class: None,
                    concrete_source_file: None,
                    constructor_overrides: BTreeMap::new(),
                    metadata_seeds: Vec::new(),
                    seams: seams.clone(),
                    inputs: Value::Object(boundary_inputs.clone()),
                    expected: ExpectedOutcome {
                        outcome: OutcomeKind::Return,
                        expected_type: target.signature.return_type.clone(),
                        value: target.signature.return_type.as_deref().map(default_return_for_type),
                        exception_type: None,
                        message_contains: None,
                        expected_events: Vec::new(),
                    },
                },
                max_scenarios,
            );
            if has_http_seam && self.config.profile != SolverProfile::Smoke {
                let mut err_seams = seams;
                err_seams.http_responses.insert(
                    "default".to_string(),
                    json!({ "status": 500, "body": "error" }),
                );
                push_unique_scenario(
                    &mut scenarios,
                    &mut seen_fps,
                    ScenarioDefinition {
                        name: format!("{}_with_seams_http_error", target_prefix),
                        mode: ScenarioMode::SymbolicContract,
                        locked: false,
                        stale: false,
                        skipped: false,
                        skip_reason: None,
                        tags: vec!["io_seam".to_string(), "branch_coverage".to_string()],
                        mocks: Vec::new(),
                        setup_calls: Vec::new(),
                        post_calls: Vec::new(),
                        invoke_returned_args: None,
                        factory: default_factory.clone(),
                        concrete_class: None,
                        concrete_source_file: None,
                        constructor_overrides: BTreeMap::new(),
                        metadata_seeds: Vec::new(),
                        seams: err_seams,
                        inputs: Value::Object(boundary_inputs.clone()),
                        expected: ExpectedOutcome {
                            outcome: OutcomeKind::Return,
                            expected_type: target.signature.return_type.clone(),
                            value: target.signature.return_type.as_deref().map(default_return_for_type),
                            exception_type: None,
                            message_contains: None,
                            expected_events: Vec::new(),
                        },
                    },
                    max_scenarios,
                );
            }
        }

        if !target.emitted_events.is_empty() {
            let expected_events: Vec<Value> = target
                .emitted_events
                .iter()
                .map(|ev| json!({ "name": ev }))
                .collect();
            push_unique_scenario(
                &mut scenarios,
                &mut seen_fps,
                ScenarioDefinition {
                    name: format!("{}_emits_events", target_prefix),
                    mode: ScenarioMode::SymbolicContract,
                    locked: false,
                    stale: false,
                    skipped: false,
                    skip_reason: None,
                    tags: vec!["events".to_string(), "branch_coverage".to_string()],
                    mocks: Vec::new(),
                    setup_calls: Vec::new(),
                    post_calls: Vec::new(),
                    invoke_returned_args: None,
                    factory: default_factory.clone(),
                    concrete_class: None,
                    concrete_source_file: None,
                    constructor_overrides: BTreeMap::new(),
                    metadata_seeds: Vec::new(),
                    seams: SeamConfig::default(),
                    inputs: Value::Object(boundary_inputs.clone()),
                    expected: ExpectedOutcome {
                        outcome: OutcomeKind::Return,
                        expected_type: target.signature.return_type.clone(),
                        value: target.signature.return_type.as_deref().map(default_return_for_type),
                        exception_type: None,
                        message_contains: None,
                        expected_events,
                    },
                },
                max_scenarios,
            );
        }

        // 2. Guard-clause / negative test scenarios
        for param in &target.signature.parameters {
            for constraint in &param.constraints {
                if let Some((invalid_val, exc_name)) = generate_negative_sample(&param.param_type, constraint, &profile) {
                    let mut inputs = Map::new();
                    for other in &target.signature.parameters {
                        if other.name == param.name {
                            inputs.insert(param.name.clone(), invalid_val.clone());
                        } else {
                            inputs.insert(
                                other.name.clone(),
                                boundary_inputs.get(&other.name).cloned().unwrap_or_else(|| {
                                    synthesize_value_for_param(other, index, source_file, false, &profile, 0, max_depth)
                                }),
                            );
                        }
                    }

                    push_unique_scenario(
                        &mut scenarios,
                        &mut seen_fps,
                        ScenarioDefinition {
                            name: format!("{}_guard_{}_{}_throws", target_prefix, param.name, sanitize_tag(constraint)),
                            mode: ScenarioMode::SymbolicContract,
                            locked: false,
                            stale: false,
                            skipped: false,
                            skip_reason: None,
                            tags: vec!["guard_clause".to_string(), "negative".to_string()],
                            mocks: Vec::new(),
                            setup_calls: Vec::new(),
                            post_calls: Vec::new(),
                            invoke_returned_args: None,
                            factory: default_factory.clone(),
                            concrete_class: None,
                            concrete_source_file: None,
                            constructor_overrides: BTreeMap::new(),
                            metadata_seeds: Vec::new(),
                            seams: SeamConfig::default(),
                            inputs: Value::Object(inputs),
                            expected: ExpectedOutcome {
                                outcome: OutcomeKind::Exception,
                                expected_type: None,
                                value: None,
                                exception_type: Some(exc_name),
                                message_contains: Some(param.name.clone()),
                                expected_events: Vec::new(),
                            },
                        },
                        max_scenarios,
                    );
                }
            }
        }
        }

        // Bootstrap env vars & constants seeding + branch-driving seam variants
        let mut base_env_vars: BTreeMap<String, String> = BTreeMap::new();
        let mut env_branches: Vec<(String, String)> = Vec::new();
        for spec in &target.required_env_vars {
            if let Some((k, v)) = spec.split_once('=') {
                if !k.is_empty() {
                    base_env_vars.entry(k.to_string()).or_insert_with(|| {
                        index
                            .env_defaults
                            .get(k)
                            .cloned()
                            .unwrap_or_else(|| default_env_dummy_for_key(k))
                    });
                    env_branches.push((k.to_string(), v.to_string()));
                }
            } else if !spec.is_empty() && spec != "NODE_ENV" {
                base_env_vars.entry(spec.clone()).or_insert_with(|| {
                    index
                        .env_defaults
                        .get(spec)
                        .cloned()
                        .unwrap_or_else(|| default_env_dummy_for_key(spec))
                });
            }
        }

        let mut base_constants: BTreeMap<String, Value> = BTreeMap::new();
        let mut const_branches: Vec<(String, String)> = Vec::new();
        let mut combined_constants: Vec<String> = target.required_constants.clone();
        if let Some((cls, _)) = crate::project_index::split_class_method(&target.id) {
            for ic in index.inherited_constants_for(cls) {
                if !combined_constants.contains(&ic) {
                    combined_constants.push(ic);
                }
            }
        }
        for spec in &combined_constants {
            if let Some((k, v)) = spec.split_once('=') {
                if !k.is_empty() {
                    base_constants.entry(k.to_string()).or_insert_with(|| {
                        index
                            .constant_defaults
                            .get(k)
                            .cloned()
                            .unwrap_or_else(|| default_const_dummy_for_name(k))
                    });
                    const_branches.push((k.to_string(), v.to_string()));
                }
            } else if !spec.is_empty() {
                base_constants.entry(spec.clone()).or_insert_with(|| {
                    index
                        .constant_defaults
                        .get(spec)
                        .cloned()
                        .unwrap_or_else(|| default_const_dummy_for_name(spec))
                });
            }
        }
        if profile.id == crate::language::LangId::Php && !index.constant_defaults.is_empty() {
            for (k, v) in index.constant_defaults.iter().take(60) {
                base_constants.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }

        if self.config.profile != SolverProfile::Smoke {
        for (k, v) in env_branches {
            if base_env_vars.get(&k).map(|s| s.as_str()) == Some(v.as_str()) {
                continue;
            }
            let mut seams = SeamConfig {
                env_vars: base_env_vars.clone(),
                constants: base_constants.clone(),
                ..Default::default()
            };
            seams.env_vars.insert(k.clone(), v.clone());
            push_unique_scenario(
                &mut scenarios,
                &mut seen_fps,
                ScenarioDefinition {
                    name: format!("{}_seam_env_{}_{}", target_prefix, sanitize_tag(&k), sanitize_tag(&v)),
                    mode: ScenarioMode::SymbolicContract,
                    locked: false,
                    stale: false,
                    skipped: false,
                    skip_reason: None,
                    tags: vec!["env_seam".to_string(), "branch_coverage".to_string()],
                    mocks: Vec::new(),
                    setup_calls: Vec::new(),
                    post_calls: Vec::new(),
                    invoke_returned_args: None,
                    factory: default_factory.clone(),
                    concrete_class: None,
                    concrete_source_file: None,
                    constructor_overrides: BTreeMap::new(),
                    metadata_seeds: Vec::new(),
                    seams,
                    inputs: Value::Object(boundary_inputs.clone()),
                    expected: ExpectedOutcome {
                        outcome: OutcomeKind::Return,
                        expected_type: target.signature.return_type.clone(),
                        value: target.signature.return_type.as_deref().map(default_return_for_type),
                        exception_type: None,
                        message_contains: None,
                        expected_events: Vec::new(),
                    },
                },
                max_scenarios,
            );
        }

        for (k, v) in const_branches {
            if base_constants.get(&k).and_then(|x| x.as_str()) == Some(v.as_str()) {
                continue;
            }
            let mut seams = SeamConfig {
                env_vars: base_env_vars.clone(),
                constants: base_constants.clone(),
                ..Default::default()
            };
            seams.constants.insert(k.clone(), Value::String(v.clone()));
            push_unique_scenario(
                &mut scenarios,
                &mut seen_fps,
                ScenarioDefinition {
                    name: format!("{}_seam_const_{}_{}", target_prefix, sanitize_tag(&k), sanitize_tag(&v)),
                    mode: ScenarioMode::SymbolicContract,
                    locked: false,
                    stale: false,
                    skipped: false,
                    skip_reason: None,
                    tags: vec!["const_seam".to_string(), "branch_coverage".to_string()],
                    mocks: Vec::new(),
                    setup_calls: Vec::new(),
                    post_calls: Vec::new(),
                    invoke_returned_args: None,
                    factory: default_factory.clone(),
                    concrete_class: None,
                    concrete_source_file: None,
                    constructor_overrides: BTreeMap::new(),
                    metadata_seeds: Vec::new(),
                    seams,
                    inputs: Value::Object(boundary_inputs.clone()),
                    expected: ExpectedOutcome {
                        outcome: OutcomeKind::Return,
                        expected_type: target.signature.return_type.clone(),
                        value: target.signature.return_type.as_deref().map(default_return_for_type),
                        exception_type: None,
                        message_contains: None,
                        expected_events: Vec::new(),
                    },
                },
                max_scenarios,
            );
        }
        }

        // Propagate resolved concrete class / constructor overrides / bootstrap seams onto all generated scenarios
        if concrete_class.is_some() || !default_ctor_overrides.is_empty() {
            for sc in &mut scenarios {
                if sc.concrete_class.is_none() {
                    sc.concrete_class = concrete_class.clone();
                }
                if sc.concrete_source_file.is_none() {
                    sc.concrete_source_file = concrete_source_file.clone();
                }
                if sc.constructor_overrides.is_empty() && !default_ctor_overrides.is_empty() {
                    sc.constructor_overrides = default_ctor_overrides.clone();
                }
            }
        }

        let has_http_call = target
            .detected_side_effects
            .iter()
            .any(|e| e.mockable && e.effect_type == "http_call");

        for sc in &mut scenarios {
            if sc.seams.clock_iso.is_none() {
                if let Some(ref f) = sc.factory {
                    let fm = f.method.to_lowercase();
                    if matches!(fm.as_str(), "now" | "local" | "utc" | "fromdatetimes") {
                        sc.seams.clock_iso = Some("2024-01-15T12:00:00.000Z".to_string());
                    }
                }
            }
            if has_http_call && sc.seams.http_responses.is_empty() {
                sc.seams.http_responses.insert(
                    "default".to_string(),
                    json!({ "status": 200, "body": {} }),
                );
            }
            for (k, v) in &base_env_vars {
                sc.seams.env_vars.entry(k.clone()).or_insert_with(|| v.clone());
            }
            for (k, v) in &base_constants {
                sc.seams.constants.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }

        scenarios
    }

    /// Solves all targets in a document (without cross-file index)
    pub fn solve_document(&self, doc: &mut ScenarioDocument) {
        self.solve_document_with_index(doc, &ProjectIndex::default());
    }

    /// Solves all targets in a document using cross-file ProjectIndex:
    /// - Single-class multi-mutator stateful call chains (`setup_calls`)
    /// - Multi-class producer -> consumer chains (`constructor_overrides`)
    pub fn solve_document_with_index(&self, doc: &mut ScenarioDocument, index: &ProjectIndex) {
        let source_file = doc.source.file.clone();
        let profile = LanguageProfile::infer(&source_file, "");
        let max_depth = self.config.max_depth.clamp(MIN_MAX_DEPTH, MAX_MAX_DEPTH);
        let max_scenarios = self.config.max_scenarios_per_target.max(1);

        // Resolve inter-procedural forwarded and scoped lookup-table constraints before solving targets
        for target in &mut doc.targets {
            for p in &mut target.signature.parameters {
                p.constraints = index.resolve_dynamic_constraints_for_file(&source_file, &p.constraints, 0);
            }
            for p in &mut target.signature.constructor_args {
                p.constraints = index.resolve_dynamic_constraints_for_file(&source_file, &p.constraints, 0);
            }
            for f in &mut target.signature.static_factories {
                for p in &mut f.parameters {
                    p.constraints = index.resolve_dynamic_constraints_for_file(&source_file, &p.constraints, 0);
                }
            }
        }

        for target in &mut doc.targets {
            let new_scenarios = self.solve_target_with_index(target, &source_file, index);
            if !new_scenarios.is_empty() {
                target.scenarios = new_scenarios;
            }
        }

        // Collect up to 3 complementary mutators per class AND full property-flow methods (with cross-file inheritance)
        let mut class_mutators: BTreeMap<String, Vec<(String, Vec<Value>)>> = BTreeMap::new();
        let mut class_prop_methods: BTreeMap<String, Vec<ClassPropMethodEntry>> = BTreeMap::new();
        for target in &doc.targets {
            if target.kind != TargetKind::Method {
                continue;
            }
            if Self::has_unmockable_side_effect(&target.detected_side_effects).is_some() {
                continue;
            }
            if let Some((cls, method)) = split_class_method(&target.id) {
                if is_mutator_method(method) {
                    let args: Vec<Value> = target
                        .signature
                        .parameters
                        .iter()
                        .map(|p| synthesize_value_for_param(p, index, &source_file, true, &profile, 0, max_depth))
                        .collect();
                    let list = class_mutators.entry(cls.to_string()).or_default();
                    if list.len() < 3 && !list.iter().any(|(m, _)| m == method) {
                        list.push((method.to_string(), args));
                    }
                }
                if !target.reads_props.is_empty() || !target.writes_props.is_empty() {
                    let entries = class_prop_methods.entry(cls.to_string()).or_default();
                    if !entries.iter().any(|e| e.method == method) {
                        entries.push(ClassPropMethodEntry {
                            method: method.to_string(),
                            parameters: target.signature.parameters.clone(),
                            reads_props: target.reads_props.clone(),
                            writes_props: target.writes_props.clone(),
                        });
                    }
                }
            }
        }
        for (cls, entries) in &mut class_prop_methods {
            for inherited in index.collect_inherited_prop_methods(cls) {
                if !entries.iter().any(|e| e.method == inherited.method) {
                    entries.push(inherited);
                }
            }
        }

        for target in &mut doc.targets {
            if target.kind != TargetKind::Method || target.scenarios.is_empty() {
                continue;
            }
            let target_prefix = target.id.replace("::", "_").replace('\\', "_").replace('.', "_");
            let base_factory = target.scenarios[0].factory.clone();
            let base_concrete_class = target.scenarios[0].concrete_class.clone();
            let base_concrete_source_file = target.scenarios[0].concrete_source_file.clone();
            let base_ctor_overrides = if target.signature.is_abstract {
                target.scenarios[0].constructor_overrides.clone()
            } else {
                BTreeMap::new()
            };
            let base_inputs = target.scenarios[0].inputs.clone();

            // A. Single-class multi-mutator chains for reader/getter methods
            if self.config.profile != SolverProfile::Smoke && target.scenarios.len() < max_scenarios {
                if let Some((cls, method)) = split_class_method(&target.id) {
                if is_reader_method(method, &profile) {
                    if let Some(mutators) = class_mutators.get(cls) {
                        let setup_calls: Vec<SetupCall> = mutators
                            .iter()
                            .filter(|(m, _)| m != method)
                            .map(|(m, args)| SetupCall {
                                method: m.clone(),
                                args: args.clone(),
                            })
                            .collect();
                        if !setup_calls.is_empty() {
                            let first_mut = &setup_calls[0].method;
                            let sc_name = format!("{}_after_{}", target_prefix, first_mut);
                            if !target.scenarios.iter().any(|s| s.name == sc_name) {
                                target.scenarios.push(ScenarioDefinition {
                                    name: sc_name,
                                    mode: ScenarioMode::SymbolicContract,
                                    locked: false,
                                    stale: false,
                                    skipped: false,
                                    skip_reason: None,
                                    tags: vec!["stateful_chain".to_string(), "branch_coverage".to_string()],
                                    mocks: Vec::new(),
                                    setup_calls,
                                    post_calls: Vec::new(),
                                    invoke_returned_args: None,
                                    factory: base_factory.clone(),
                                    concrete_class: base_concrete_class.clone(),
                                    concrete_source_file: base_concrete_source_file.clone(),
                                    constructor_overrides: base_ctor_overrides.clone(),
                                    metadata_seeds: Vec::new(),
                                    seams: SeamConfig::default(),
                                    inputs: base_inputs.clone(),
                                    expected: ExpectedOutcome {
                                        outcome: OutcomeKind::Return,
                                        expected_type: target.signature.return_type.clone(),
                                        value: target.signature.return_type.as_deref().map(default_return_for_type),
                                        exception_type: None,
                                        message_contains: None,
                                        expected_events: Vec::new(),
                                    },
                                });
                            }
                        }
                    }
                }

                // A2. Multi-step ordered property-flow stateful chains (`writes_props` -> `reads_props`, including inherited writers)
                if !target.reads_props.is_empty() && target.scenarios.len() < max_scenarios {
                    let available = class_prop_methods
                        .get(cls)
                        .cloned()
                        .unwrap_or_else(|| index.collect_inherited_prop_methods(cls));
                    let planned = plan_prop_setup_chain(method, &target.reads_props, &available, 4);
                    let prop_setup_calls: Vec<SetupCall> = planned
                        .iter()
                        .map(|pm| SetupCall {
                            method: pm.method.clone(),
                            args: pm
                                .parameters
                                .iter()
                                .map(|p| synthesize_value_for_param(p, index, &source_file, true, &profile, 0, max_depth))
                                .collect(),
                        })
                        .collect();
                    if !prop_setup_calls.is_empty() {
                        let sc_name = if prop_setup_calls.len() == 1 {
                            format!("{}_after_{}", target_prefix, prop_setup_calls[0].method)
                        } else {
                            format!(
                                "{}_after_{}_to_{}",
                                target_prefix,
                                prop_setup_calls[0].method,
                                prop_setup_calls.last().unwrap().method
                            )
                        };
                        if !target.scenarios.iter().any(|s| s.name == sc_name) {
                            let sc = ScenarioDefinition {
                                name: sc_name,
                                mode: ScenarioMode::SymbolicContract,
                                locked: false,
                                stale: false,
                                skipped: false,
                                skip_reason: None,
                                tags: vec!["stateful_prop_chain".to_string(), "branch_coverage".to_string()],
                                mocks: Vec::new(),
                                setup_calls: prop_setup_calls,
                                post_calls: Vec::new(),
                                invoke_returned_args: None,
                                factory: base_factory.clone(),
                                concrete_class: base_concrete_class.clone(),
                                concrete_source_file: base_concrete_source_file.clone(),
                                constructor_overrides: base_ctor_overrides.clone(),
                                metadata_seeds: Vec::new(),
                                seams: SeamConfig::default(),
                                inputs: base_inputs.clone(),
                                expected: ExpectedOutcome {
                                    outcome: OutcomeKind::Return,
                                    expected_type: target.signature.return_type.clone(),
                                    value: target.signature.return_type.as_deref().map(default_return_for_type),
                                    exception_type: None,
                                    message_contains: None,
                                    expected_events: Vec::new(),
                                },
                            };
                            let fp = scenario_fingerprint(&sc);
                            if !target.scenarios.iter().any(|s| scenario_fingerprint(s) == fp) {
                                target.scenarios.push(sc);
                            }
                        }
                    }
                }
            }

            // B. Cross-class producer -> consumer chains
            if !target.signature.constructor_args.is_empty() {
                let mut overrides = BTreeMap::new();
                for ctor_p in &target.signature.constructor_args {
                    let producer_entry = index
                        .resolve_implementer(&ctor_p.param_type)
                        .or_else(|| index.resolve_class(&ctor_p.param_type));
                    if let Some(producer) = producer_entry {
                        if let Some(producer_dto) = build_producer_dto(producer, index, &source_file, &profile, max_depth) {
                            overrides.insert(ctor_p.name.clone(), producer_dto);
                        }
                    }
                }

                if !overrides.is_empty() {
                    for (k, v) in &base_ctor_overrides {
                        overrides.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                    let sc_name = format!("{}_with_producer_chain", target_prefix);
                    if !target.scenarios.iter().any(|s| s.name == sc_name) {
                        let nominal_inputs = base_inputs.as_object().cloned().unwrap_or_default();
                        target.scenarios.push(ScenarioDefinition {
                            name: sc_name,
                            mode: ScenarioMode::SymbolicContract,
                            locked: false,
                            stale: false,
                            skipped: false,
                            skip_reason: None,
                            tags: vec!["producer_chain".to_string(), "branch_coverage".to_string()],
                            mocks: Vec::new(),
                            setup_calls: Vec::new(),
                            post_calls: Vec::new(),
                            invoke_returned_args: None,
                            factory: base_factory.clone(),
                            concrete_class: base_concrete_class.clone(),
                            concrete_source_file: base_concrete_source_file.clone(),
                            constructor_overrides: overrides.clone(),
                            metadata_seeds: Vec::new(),
                            seams: SeamConfig::default(),
                            inputs: Value::Object(nominal_inputs.clone()),
                            expected: ExpectedOutcome {
                                outcome: OutcomeKind::Return,
                                expected_type: target.signature.return_type.clone(),
                                value: target.signature.return_type.as_deref().map(default_return_for_type),
                                exception_type: None,
                                message_contains: None,
                                expected_events: Vec::new(),
                            },
                        });

                        let (alt_inputs, _) = self.generate_boundary_inputs_with_index(
                            &target.signature.parameters,
                            true,
                            index,
                            &source_file,
                            &profile,
                        );
                        if !alt_inputs.is_empty() && alt_inputs != nominal_inputs {
                            let alt_name = format!("{}_with_producer_chain_alt", target_prefix);
                            if !target.scenarios.iter().any(|s| s.name == alt_name) {
                                target.scenarios.push(ScenarioDefinition {
                                    name: alt_name,
                                    mode: ScenarioMode::SymbolicContract,
                                    locked: false,
                                    stale: false,
                                    skipped: false,
                                    skip_reason: None,
                                    tags: vec!["producer_chain".to_string(), "branch_coverage".to_string()],
                                    mocks: Vec::new(),
                                    setup_calls: Vec::new(),
                                    post_calls: Vec::new(),
                                    invoke_returned_args: None,
                                    factory: base_factory,
                                    concrete_class: base_concrete_class,
                                    concrete_source_file: base_concrete_source_file,
                                    constructor_overrides: overrides,
                                    metadata_seeds: Vec::new(),
                                    seams: SeamConfig::default(),
                                    inputs: Value::Object(alt_inputs),
                                    expected: ExpectedOutcome {
                                        outcome: OutcomeKind::Return,
                                        expected_type: target.signature.return_type.clone(),
                                        value: target.signature.return_type.as_deref().map(default_return_for_type),
                                        exception_type: None,
                                        message_contains: None,
                                        expected_events: Vec::new(),
                                    },
                                });
                            }
                        }
                    }
                }
            }
            }
        }
    }

    fn generate_boundary_inputs_with_index(
        &self,
        params: &[ParameterDefinition],
        alt: bool,
        index: &ProjectIndex,
        source_file: &str,
        profile: &LanguageProfile,
    ) -> (Map<String, Value>, String) {
        let max_depth = self.config.max_depth.clamp(MIN_MAX_DEPTH, MAX_MAX_DEPTH);
        let mut map = Map::new();
        for p in params {
            let val = synthesize_value_for_param(p, index, source_file, alt, profile, 0, max_depth);
            map.insert(p.name.clone(), val);
        }
        (map, if alt { "alt" } else { "nominal" }.to_string())
    }
}

fn scenario_fingerprint(sc: &ScenarioDefinition) -> String {
    serde_json::to_string(&(
        &sc.inputs,
        &sc.mocks,
        &sc.setup_calls,
        &sc.post_calls,
        &sc.factory,
        &sc.concrete_class,
        &sc.constructor_overrides,
        &sc.invoke_returned_args,
        &sc.metadata_seeds,
        &sc.seams,
        &sc.expected.expected_events,
    ))
    .unwrap_or_default()
}

fn push_unique_scenario(
    scenarios: &mut Vec<ScenarioDefinition>,
    seen_fps: &mut HashSet<String>,
    sc: ScenarioDefinition,
    cap: usize,
) -> bool {
    if scenarios.len() >= cap {
        return false;
    }
    if scenarios.iter().any(|s| s.name == sc.name) {
        return false;
    }
    let fp = scenario_fingerprint(&sc);
    if !seen_fps.insert(fp) {
        return false;
    }
    scenarios.push(sc);
    true
}

fn make_simple_scenario(
    name: String,
    tags: Vec<String>,
    factory: Option<SetupCall>,
    constructor_overrides: BTreeMap<String, Value>,
    inputs: Value,
    return_type: Option<&str>,
) -> ScenarioDefinition {
    ScenarioDefinition {
        name,
        mode: ScenarioMode::SymbolicContract,
        locked: false,
        stale: false,
        skipped: false,
        skip_reason: None,
        tags,
        mocks: Vec::new(),
        setup_calls: Vec::new(),
        post_calls: Vec::new(),
        invoke_returned_args: None,
        factory,
        concrete_class: None,
        concrete_source_file: None,
        constructor_overrides,
        metadata_seeds: Vec::new(),
        seams: SeamConfig::default(),
        inputs,
        expected: ExpectedOutcome {
            outcome: OutcomeKind::Return,
            expected_type: return_type.map(|s| s.to_string()),
            value: return_type.map(default_return_for_type),
            exception_type: None,
            message_contains: None,
            expected_events: Vec::new(),
        },
    }
}

fn make_inline_mock(target: &str, return_value: Value) -> MockReferenceOrInline {
    MockReferenceOrInline::Inline(FixtureDefinition {
        target: target.to_string(),
        when_args: Vec::new(),
        returns: vec![FixtureReturn {
            return_value: Some(return_value),
            exception: None,
        }],
        mutate_args: BTreeMap::new(),
        expect_calls: None,
    })
}

fn choose_best_static_factory<'a>(
    factories: &'a [ crate::ir::FactorySignature ],
    class_short_name: &str,
) -> Option<&'a crate::ir::FactorySignature> {
    if factories.is_empty() {
        return None;
    }
    let is_non_recursive = |f: &&crate::ir::FactorySignature| -> bool {
        if class_short_name.is_empty() {
            return true;
        }
        !f.parameters.iter().any(|p| {
            let pt = p.param_type.trim();
            pt == class_short_name || pt.ends_with(&format!("\\{}", class_short_name))
        })
    };
    let is_deterministic = |f: &&crate::ir::FactorySignature| -> bool {
        let fl = f.name.to_lowercase();
        !fl.contains("random") && !matches!(fl.as_str(), "now" | "local" | "utc")
    };
    let priority = [
        "fromSuccess", "of", "fromString", "new", "create", "get", "from", "fromISO", "zero", "fromFailure",
    ];
    for name in priority {
        if let Some(f) = factories.iter().filter(|f| is_non_recursive(f) && is_deterministic(f)).find(|f| f.name == name) {
            return Some(f);
        }
    }
    if let Some(f) = factories.iter().find(|f| is_non_recursive(f) && is_deterministic(f)) {
        return Some(f);
    }
    for name in priority {
        if let Some(f) = factories.iter().filter(is_non_recursive).find(|f| f.name == name) {
            return Some(f);
        }
    }
    if let Some(f) = factories.iter().find(is_non_recursive) {
        return Some(f);
    }
    for name in priority {
        if let Some(f) = factories.iter().find(|f| f.name == name) {
            return Some(f);
        }
    }
    factories.first()
}

fn build_producer_dto(
    producer: &ClassIndexEntry,
    index: &ProjectIndex,
    source_file: &str,
    profile: &LanguageProfile,
    max_depth: usize,
) -> Option<Value> {
    if producer.private_constructor && producer.static_factories.is_empty() {
        return None;
    }
    let mut setup_calls = Vec::new();
    for (m_name, m_params) in producer.mutators.iter().take(3) {
        let args: Vec<Value> = m_params
            .iter()
            .map(|p| synthesize_value_for_param(p, index, source_file, true, profile, 1, max_depth))
            .collect();
        setup_calls.push(json!({
            "method": m_name,
            "args": args
        }));
    }

    let mut dto = if producer.private_constructor {
        let factory = choose_best_static_factory(&producer.static_factories, &producer.short_name)?;
        let fargs: Vec<Value> = factory
            .parameters
            .iter()
            .map(|p| synthesize_value_for_param(p, index, source_file, false, profile, 1, max_depth))
            .collect();
        json!({
            "$type": producer.name,
            "$factory": factory.name,
            "$ctor": fargs,
        })
    } else {
        let ctor_args: Vec<Value> = producer
            .constructor_params
            .iter()
            .map(|p| synthesize_value_for_param(p, index, source_file, true, profile, 1, max_depth))
            .collect();
        if setup_calls.is_empty() && ctor_args.is_empty() {
            return None;
        }
        json!({
            "$type": producer.name,
            "$ctor": ctor_args,
        })
    };
    if !setup_calls.is_empty() {
        dto["$setup_calls"] = Value::Array(setup_calls);
    }
    if profile.emit_dto_source_file && !producer.source_file.is_empty() {
        dto["$source_file"] = json!(producer.source_file);
    }
    Some(dto)
}

fn synthesize_object_from_prop_constraints(constraints: &[String]) -> Value {
    let mut obj = Map::new();
    let mut bool_hints: BTreeMap<String, bool> = BTreeMap::new();
    let mut arr_hints: HashSet<String> = HashSet::new();

    for c in constraints {
        if let Some(rest) = c.strip_prefix("prop_bool:") {
            if let Some((field, val_str)) = rest.split_once(':') {
                bool_hints.insert(field.to_string(), val_str == "true");
            }
        } else if let Some(field) = c.strip_prefix("prop_arr:") {
            arr_hints.insert(field.to_string());
        }
    }

    for c in constraints {
        if let Some(field) = c.strip_prefix("prop:") {
            if obj.contains_key(field) {
                continue;
            }
            let fl = field.to_lowercase();
            let val = if let Some(&b) = bool_hints.get(field) {
                json!(b)
            } else if arr_hints.contains(field) || fl.ends_with('s') || fl.contains("list") {
                json!(["test"])
            } else if fl.contains("versioning") || fl.contains("options") || fl.contains("config") {
                json!({ "type": 0, "prefix": "v" })
            } else if fl.contains("version") {
                json!("1")
            } else if fl.contains("prefix") || fl.contains("path") {
                json!("/test")
            } else if fl.contains("is") || fl.contains("has") || fl.contains("enabled") {
                json!(true)
            } else if fl.contains("count") || fl.contains("port") || fl.contains("status") || fl.contains("code") {
                json!(1)
            } else {
                json!("test")
            };
            obj.insert(field.to_string(), val);
        }
    }
    for (field, b) in bool_hints {
        obj.entry(field).or_insert_with(|| json!(b));
    }
    for field in arr_hints {
        obj.entry(field).or_insert_with(|| json!(["test"]));
    }
    for c in constraints {
        if let Some(field) = c.strip_prefix("prop_nullish:") {
            obj.entry(field.to_string()).or_insert_with(|| json!("test"));
        }
    }
    Value::Object(obj)
}

fn has_prop_constraint(constraints: &[String]) -> bool {
    constraints.iter().any(|c| {
        c.starts_with("prop:")
            || c.starts_with("prop_bool:")
            || c.starts_with("prop_arr:")
            || c.starts_with("prop_nullish:")
    })
}

fn split_top_level_union(raw_type: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth_angle = 0usize;
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let mut depth_brace = 0usize;
    let mut start = 0usize;

    let bytes = raw_type.as_bytes();
    for (i, ch) in raw_type.char_indices() {
        match ch {
            '<' => depth_angle += 1,
            '>' => {
                if i > 0 && bytes[i - 1] != b'=' {
                    depth_angle = depth_angle.saturating_sub(1);
                }
            }
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            '{' => depth_brace += 1,
            '}' => depth_brace = depth_brace.saturating_sub(1),
            '|' if depth_angle == 0 && depth_paren == 0 && depth_bracket == 0 && depth_brace == 0 => {
                let slice = raw_type[start..i].trim();
                if !slice.is_empty() {
                    parts.push(slice);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = raw_type[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn strip_nullable_type(raw_type: &str) -> &str {
    let trimmed = raw_type.trim().trim_start_matches('?');
    let arms = split_top_level_union(trimmed);
    arms.into_iter()
        .find(|p| !matches!(p.to_ascii_lowercase().as_str(), "null" | "undefined" | "void"))
        .unwrap_or(trimmed)
}

fn push_param_override_scenario(
    scenarios: &mut Vec<ScenarioDefinition>,
    seen_fps: &mut HashSet<String>,
    boundary_inputs: &Map<String, Value>,
    param_name: &str,
    val: Value,
    name: String,
    tags: &[&str],
    default_factory: &Option<SetupCall>,
    return_type: Option<&str>,
    max_scenarios: usize,
) {
    let mut inputs = boundary_inputs.clone();
    inputs.insert(param_name.to_string(), val);
    push_unique_scenario(
        scenarios,
        seen_fps,
        make_simple_scenario(
            name,
            tags.iter().map(|s| (*s).to_string()).collect(),
            default_factory.clone(),
            BTreeMap::new(),
            Value::Object(inputs),
            return_type,
        ),
        max_scenarios,
    );
}

fn contrasting_value_for_default(def: &Value) -> Option<Value> {
    match def {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(json!(if i == 0 { 1 } else { 0 }))
            } else if let Some(f) = n.as_f64() {
                Some(json!(if f == 0.0 { 1.0 } else { 0.0 }))
            } else {
                None
            }
        }
        Value::Bool(b) => Some(json!(!b)),
        Value::String(s) => Some(json!(if s.is_empty() { "test" } else { "" })),
        Value::Array(a) => Some(if a.is_empty() { json!(["test"]) } else { json!([]) }),
        _ => None,
    }
}

fn is_strictly_non_nullable_typed(raw_type: &str) -> bool {
    let t = raw_type.trim();
    if t.is_empty() || t.starts_with('?') {
        return false;
    }
    let tl = t.to_ascii_lowercase();
    if tl.contains("| null")
        || tl.contains("|null")
        || tl.contains("null |")
        || tl.contains("null|")
        || tl.contains("| undefined")
        || tl.contains("|undefined")
    {
        return false;
    }
    !matches!(tl.as_str(), "mixed" | "any" | "unknown" | "null" | "undefined" | "void")
}

fn synthesize_present_value_for_optional(
    param: &ParameterDefinition,
    resolved_cs: &[String],
    index: &ProjectIndex,
    source_file: &str,
    profile: &LanguageProfile,
    max_depth: usize,
) -> Value {
    let t = param.param_type.trim();
    let inner = strip_nullable_type(t);
    if has_prop_constraint(resolved_cs) && index.resolve_class(inner).is_none() {
        return synthesize_object_from_prop_constraints(resolved_cs);
    }
    let inner_tl = inner.to_ascii_lowercase();
    if matches!(inner_tl.as_str(), "any" | "unknown" | "mixed") {
        if let Some(ref def) = param.default_value {
            if let Some(contrast) = contrasting_value_for_default(def) {
                return contrast;
            }
        }
    }
    let v = synthesize_value_for_type(inner, &param.name, index, source_file, false, profile, 0, max_depth);
    if v.is_null() { json!("test") } else { v }
}

#[allow(clippy::too_many_arguments)]
fn synthesize_branch_polarity_scenarios(
    target: &TargetDefinition,
    target_prefix: &str,
    default_factory: &Option<SetupCall>,
    boundary_inputs: &Map<String, Value>,
    index: &ProjectIndex,
    source_file: &str,
    profile: &LanguageProfile,
    max_depth: usize,
    max_scenarios: usize,
    scenarios: &mut Vec<ScenarioDefinition>,
    seen_fps: &mut HashSet<String>,
) {
    let return_type = target.signature.return_type.as_deref();
    let mut bool_flipped = 0usize;
    let mut opt_toggled = 0usize;

    for param in &target.signature.parameters {
        if scenarios.len() >= max_scenarios {
            break;
        }
        let resolved_cs = index.resolve_dynamic_constraints_for_file(source_file, &param.constraints, 0);
        let t = param.param_type.trim();
        let tl = t.to_lowercase();
        let nominal = boundary_inputs.get(&param.name).cloned().unwrap_or(Value::Null);

        // Pass 1: Non-literal union arm enumeration (e.g. `string|iterable`, `Function | ValidationOptions`)
        if enumerate_param_variants(t, index).len() < 2 {
            let arms: Vec<&str> = split_top_level_union(t)
                .into_iter()
                .filter(|p| !matches!(p.to_ascii_lowercase().as_str(), "null" | "undefined" | "void" | "never"))
                .collect();
            if arms.len() >= 2 {
                for (arm_idx, arm) in arms.iter().take(3).enumerate() {
                    let v_nom = synthesize_value_for_type(
                        arm,
                        &param.name,
                        index,
                        source_file,
                        false,
                        profile,
                        0,
                        max_depth,
                    );
                    let val = if v_nom.as_array().is_some_and(|a| a.is_empty()) || v_nom.is_null() {
                        synthesize_value_for_type(
                            arm,
                            &param.name,
                            index,
                            source_file,
                            true,
                            profile,
                            0,
                            max_depth,
                        )
                    } else {
                        v_nom
                    };
                    push_param_override_scenario(
                        scenarios,
                        seen_fps,
                        boundary_inputs,
                        &param.name,
                        val,
                        format!("{}_union_{}_{}", target_prefix, param.name, arm_idx + 1),
                        &["union_variant", "branch_coverage"],
                        default_factory,
                        return_type,
                        max_scenarios,
                    );
                }
            }
        }

        // Pass 2: Isolated per-parameter boolean flip
        if bool_flipped < 4 && (tl == "bool" || tl == "boolean") {
            let flipped = !nominal.as_bool().unwrap_or(false);
            push_param_override_scenario(
                scenarios,
                seen_fps,
                boundary_inputs,
                &param.name,
                json!(flipped),
                format!("{}_bool_{}_{}", target_prefix, param.name, flipped),
                &["bool_polarity", "branch_coverage"],
                default_factory,
                return_type,
                max_scenarios,
            );
            bool_flipped += 1;
        }

        // Pass 3: Isolated optional / nullable / default-value toggle
        let type_is_nullable = t.starts_with('?') || tl.contains("| null") || tl.contains("|null") || tl.contains("| undefined");
        let has_nullable_guard = resolved_cs.iter().any(|c| c == "nullable_guard");
        if opt_toggled < 4 && (type_is_nullable || param.default_value.is_some() || has_nullable_guard) {
            let is_nominal_default = nominal.is_null() || param.default_value.as_ref() == Some(&nominal);
            if is_nominal_default {
                let present = synthesize_present_value_for_optional(param, &resolved_cs, index, source_file, profile, max_depth);
                if !present.is_null() {
                    push_param_override_scenario(
                        scenarios,
                        seen_fps,
                        boundary_inputs,
                        &param.name,
                        present,
                        format!("{}_opt_{}_present", target_prefix, param.name),
                        &["optional_present", "branch_coverage"],
                        default_factory,
                        return_type,
                        max_scenarios,
                    );
                    opt_toggled += 1;
                }
            }
            let allow_null = if profile.strict_null_types {
                !is_strictly_non_nullable_typed(t) || matches!(param.default_value, Some(Value::Null))
            } else {
                type_is_nullable || has_nullable_guard || matches!(param.default_value, None | Some(Value::Null))
            };
            if allow_null && !nominal.is_null() {
                push_param_override_scenario(
                    scenarios,
                    seen_fps,
                    boundary_inputs,
                    &param.name,
                    Value::Null,
                    format!("{}_opt_{}_null", target_prefix, param.name),
                    &["optional_null", "branch_coverage"],
                    default_factory,
                    return_type,
                    max_scenarios,
                );
                opt_toggled += 1;
            }
        }

        // Pass 4: Isolated options-object variants (`empty`, `populated`, and `prop_bool` flips) — skip concrete class parameters
        if has_prop_constraint(&resolved_cs) && index.resolve_class(strip_nullable_type(t)).is_none() {
            let populated = synthesize_object_from_prop_constraints(&resolved_cs);
            let base_type_lower = strip_nullable_type(t).to_ascii_lowercase();
            let param_name_lower = param.name.to_ascii_lowercase();
            let is_options_bag = param_name_lower.contains("opt")
                || param_name_lower.contains("config")
                || param_name_lower.contains("cfg")
                || param_name_lower.contains("setting")
                || base_type_lower.ends_with("options")
                || base_type_lower.ends_with("option")
                || base_type_lower.ends_with("config")
                || base_type_lower.ends_with("settings")
                || base_type_lower.ends_with("props");
            let is_js_automock = profile.supports_js_automock_props
                && !is_options_bag
                && nominal.get("$type").and_then(|v| v.as_str()) == Some("AutoMock");
            let wrap_opts_value = |val: Value| -> Value {
                if is_js_automock {
                    let mut wrapped = nominal.as_object().cloned().unwrap_or_default();
                    wrapped.insert("props".to_string(), val);
                    Value::Object(wrapped)
                } else {
                    val
                }
            };
            push_param_override_scenario(
                scenarios,
                seen_fps,
                boundary_inputs,
                &param.name,
                wrap_opts_value(populated.clone()),
                format!("{}_opts_{}_populated", target_prefix, param.name),
                &["options_populated", "branch_coverage"],
                default_factory,
                return_type,
                max_scenarios,
            );
            let empty_val = if is_js_automock {
                let mut undefined_props = Map::new();
                if let Value::Object(ref pop_obj) = populated {
                    for k in pop_obj.keys() {
                        undefined_props.insert(k.clone(), json!({ "$type": "Undefined" }));
                    }
                }
                wrap_opts_value(Value::Object(undefined_props))
            } else {
                json!({})
            };
            push_param_override_scenario(
                scenarios,
                seen_fps,
                boundary_inputs,
                &param.name,
                empty_val,
                format!("{}_opts_{}_empty", target_prefix, param.name),
                &["options_empty", "branch_coverage"],
                default_factory,
                return_type,
                max_scenarios,
            );
            if let Value::Object(base_obj) = populated {
                let mut bool_fields = Vec::new();
                for c in &resolved_cs {
                    if let Some(rest) = c.strip_prefix("prop_bool:") {
                        if let Some((field, _)) = rest.split_once(':') {
                            if !bool_fields.iter().any(|f| f == field) {
                                bool_fields.push(field.to_string());
                            }
                        }
                    }
                }
                for field in bool_fields.into_iter().take(2) {
                    for b in [true, false] {
                        let mut variant = base_obj.clone();
                        variant.insert(field.clone(), json!(b));
                        push_param_override_scenario(
                            scenarios,
                            seen_fps,
                            boundary_inputs,
                            &param.name,
                            wrap_opts_value(Value::Object(variant)),
                            format!("{}_opts_{}_{}_{}", target_prefix, param.name, field, b),
                            &["options_bool_flip", "branch_coverage"],
                            default_factory,
                            return_type,
                            max_scenarios,
                        );
                    }
                }
            }
        }

        // Pass 5: Runtime type-guard (`type_guard:`, `instanceof:`) & JS/TS `NaN` / Invalid Date
        let flexible_type = tl == "any" || tl == "unknown" || tl == "mixed" || tl == "object" || t.contains('|');
        if flexible_type {
            for c in &resolved_cs {
                if let Some(kind) = c.strip_prefix("type_guard:") {
                    let (matching, contrasting) = match kind {
                        "function" | "callable" => (json!({ "$type": "Callback", "returns": null }), json!("non_fn")),
                        "array" => (json!(["test"]), json!("non_arr")),
                        "string" => (json!("test"), json!(123)),
                        "number" | "int" => (json!(1), json!("non_num")),
                        "float" => (json!(1.5), json!("non_float")),
                        "bool" | "boolean" => (json!(true), json!("non_bool")),
                        "object" => (json!({}), json!("non_obj")),
                        _ => continue,
                    };
                    push_param_override_scenario(
                        scenarios,
                        seen_fps,
                        boundary_inputs,
                        &param.name,
                        matching,
                        format!("{}_guard_{}_{}_match", target_prefix, param.name, kind),
                        &["type_guard", "branch_coverage"],
                        default_factory,
                        return_type,
                        max_scenarios,
                    );
                    push_param_override_scenario(
                        scenarios,
                        seen_fps,
                        boundary_inputs,
                        &param.name,
                        contrasting,
                        format!("{}_guard_{}_{}_mismatch", target_prefix, param.name, kind),
                        &["type_guard", "branch_coverage"],
                        default_factory,
                        return_type,
                        max_scenarios,
                    );
                } else if let Some(cls) = c.strip_prefix("instanceof:") {
                    let matched = if !profile.supports_date_immutable && cls.eq_ignore_ascii_case("Date") {
                        json!({ "$type": "Date", "value": "2025-01-15T12:00:00Z" })
                    } else if cls.eq_ignore_ascii_case("DateTime") || cls.eq_ignore_ascii_case("DateTimeImmutable") || cls.eq_ignore_ascii_case("DateTimeInterface") {
                        json!({ "$type": "DateTimeImmutable", "value": "2025-01-15T12:00:00Z" })
                    } else {
                        synthesize_value_for_type(cls, &param.name, index, source_file, false, profile, 0, max_depth)
                    };
                    push_param_override_scenario(
                        scenarios,
                        seen_fps,
                        boundary_inputs,
                        &param.name,
                        matched,
                        format!("{}_inst_{}_{}_match", target_prefix, param.name, sanitize_tag(cls)),
                        &["instanceof_guard", "branch_coverage"],
                        default_factory,
                        return_type,
                        max_scenarios,
                    );
                    push_param_override_scenario(
                        scenarios,
                        seen_fps,
                        boundary_inputs,
                        &param.name,
                        json!("non_instance"),
                        format!("{}_inst_{}_{}_mismatch", target_prefix, param.name, sanitize_tag(cls)),
                        &["instanceof_guard", "branch_coverage"],
                        default_factory,
                        return_type,
                        max_scenarios,
                    );
                }
            }
        }

        if profile.has_js_special_numbers {
            if resolved_cs.iter().any(|c| c == "check_nan") {
                push_param_override_scenario(
                    scenarios,
                    seen_fps,
                    boundary_inputs,
                    &param.name,
                    json!({ "$type": "Number", "value": "NaN" }),
                    format!("{}_nan_{}", target_prefix, param.name),
                    &["nan_guard", "branch_coverage"],
                    default_factory,
                    return_type,
                    max_scenarios,
                );
            }
            let has_date_arm = split_top_level_union(t).iter().any(|arm| {
                let al = arm.trim().to_ascii_lowercase();
                al == "date" || al.starts_with("datearg") || al == "datetime"
            });
            if has_date_arm {
                push_param_override_scenario(
                    scenarios,
                    seen_fps,
                    boundary_inputs,
                    &param.name,
                    json!({ "$type": "Date", "value": "NaN" }),
                    format!("{}_invalid_date_{}", target_prefix, param.name),
                    &["invalid_date", "branch_coverage"],
                    default_factory,
                    return_type,
                    max_scenarios,
                );
            }
        }
    }
}

fn synthesize_value_for_param(
    param: &ParameterDefinition,
    index: &ProjectIndex,
    source_file: &str,
    alt: bool,
    profile: &LanguageProfile,
    depth: usize,
    max_depth: usize,
) -> Value {
    let mut visited = HashSet::new();
    synthesize_value_for_param_inner(param, index, source_file, alt, profile, depth, max_depth, &mut visited)
}

fn synthesize_value_for_param_inner(
    param: &ParameterDefinition,
    index: &ProjectIndex,
    source_file: &str,
    alt: bool,
    profile: &LanguageProfile,
    depth: usize,
    max_depth: usize,
    visited: &mut HashSet<String>,
) -> Value {
    if !alt {
        if let Some(ref def) = param.default_value {
            return def.clone();
        }
    }

    let resolved_constraints = index.resolve_dynamic_constraints_for_file(source_file, &param.constraints, 0);
    let is_variadic = resolved_constraints.iter().any(|c| c == "variadic");
    let t = param.param_type.trim();
    let t_lower = t.to_lowercase();
    let n_lower = param.name.to_lowercase();

    // Variadic union params (e.g. `Route|Group ...$routes` or `string ...$hosts`)
    if is_variadic && alt {
        if t.contains('|') {
            let items: Vec<Value> = t
                .split('|')
                .filter(|part| {
                    let pl = part.trim().to_lowercase();
                    pl != "null" && pl != "undefined"
                })
                .take(2)
                .map(|part| synthesize_value_for_type_inner(part.trim(), &param.name, index, source_file, true, profile, depth + 1, max_depth, visited))
                .collect();
            if !items.is_empty() {
                return Value::Array(items);
            }
        }
        let elem = synthesize_value_for_type_inner(t, &param.name, index, source_file, true, profile, depth + 1, max_depth, visited);
        return json!([elem]);
    }

    // Stage 5: Typed callback return synthesis (`cb_return:<ret_ty>`)
    if !is_collection_type(t) {
        if let Some(ret_ty) = resolved_constraints.iter().find_map(|c| c.strip_prefix("cb_return:")) {
            let unwrapped = unwrap_promise_type(ret_ty.trim());
            let ret_val = synthesize_value_for_type_inner(
                unwrapped,
                &param.name,
                index,
                source_file,
                alt,
                profile,
                depth + 1,
                max_depth,
                visited,
            );
            return json!({ "$type": "Callback", "returns": ret_val });
        }
    }

    // Object property constraints when param is an interface/object/any (skip if param name clearly indicates a primitive)
    let has_prim_name_hint = n_lower.contains("alphabet")
        || n_lower.contains("size")
        || n_lower.contains("bytes")
        || n_lower.contains("length")
        || n_lower.contains("count")
        || n_lower.contains("limit")
        || n_lower.contains("port")
        || n_lower.contains("name")
        || n_lower.contains("path")
        || n_lower.contains("url")
        || n_lower.contains("key")
        || n_lower.contains("pattern")
        || n_lower.contains("prefix")
        || n_lower.contains("host");
    if alt
        && (t_lower != "any" || !has_prim_name_hint)
        && has_prop_constraint(&resolved_constraints)
    {
        return synthesize_object_from_prop_constraints(&resolved_constraints);
    }

    // Check parameter constraints for exact string length (`length == N` / `len == N`)
    if t_lower.contains("string") || t_lower == "mixed" || t_lower == "any" || t_lower == "unknown" {
        for c in &resolved_constraints {
            if let Some(num_str) = c.strip_prefix("length == ").or_else(|| c.strip_prefix("len == ")) {
                if let Ok(len) = num_str.trim().parse::<usize>() {
                    if len == 2 && !alt {
                        return json!("DE");
                    } else if len > 0 && len <= 1024 && (!alt || depth > 0) {
                        return json!("0".repeat(len));
                    }
                }
            }
        }
        // Valid domain samples parsed from regex guards or lookup tables (`valid:...`), or structural samples (`struct_sample:...`)
        if !alt || depth > 0 {
            if let Some(valid_sample) = resolved_constraints.iter().find_map(|c| c.strip_prefix("valid:")) {
                return json!(valid_sample);
            }
            if let Some(struct_sample) = resolved_constraints.iter().find_map(|c| c.strip_prefix("struct_sample:")) {
                return json!(struct_sample);
            }
        }
        if depth > 0 {
            if let Some(eq_sample) = resolved_constraints.iter().find_map(|c| c.strip_prefix("eq:")) {
                return json!(eq_sample);
            }
        }
    }
    if !alt && (t_lower.contains("float") || t_lower.contains("double")) && resolved_constraints.iter().any(|c| c.contains(">= 0")) {
        return json!(0.0);
    }
    if alt && (t_lower.contains("float") || t_lower.contains("double")) && resolved_constraints.iter().any(|c| c == "> 0") {
        return json!(2.0);
    }
    if !alt && (t_lower.contains("int") || t_lower.contains("number")) && resolved_constraints.iter().any(|c| c.contains(">= 0")) && !n_lower.contains("port") {
        return json!(0);
    }
    if alt && (t_lower.contains("int") || t_lower.contains("number")) && resolved_constraints.iter().any(|c| c == "> 0") && !n_lower.contains("port") {
        return json!(2);
    }

    // Fallback for untyped parameters (`any`/`unknown`/`mixed`) guarded by runtime checks
    if matches!(t_lower.as_str(), "any" | "unknown" | "mixed") {
        for c in &resolved_constraints {
            if let Some(kind) = c.strip_prefix("type_guard:") {
                match kind {
                    "number" | "int" | "float" => return if alt { json!(0) } else { json!(1) },
                    "string" => {
                        return synthesize_value_for_type_inner("string", &param.name, index, source_file, alt, profile, depth, max_depth, visited);
                    }
                    "boolean" | "bool" => return json!(!alt),
                    "array" => return if alt { json!([]) } else { json!(["test"]) },
                    _ => {}
                }
            } else if let Some(cls) = c.strip_prefix("instanceof:") {
                if !profile.supports_date_immutable && cls.eq_ignore_ascii_case("Date") {
                    return json!({ "$type": "Date", "value": "2025-01-15T12:00:00Z" });
                }
                return synthesize_value_for_type_inner(cls, &param.name, index, source_file, alt, profile, depth, max_depth, visited);
            }
        }
    }

    synthesize_value_for_type_inner(t, &param.name, index, source_file, alt, profile, depth, max_depth, visited)
}

fn synthesize_value_for_type(
    raw_type: &str,
    param_name: &str,
    index: &ProjectIndex,
    source_file: &str,
    alt: bool,
    profile: &LanguageProfile,
    depth: usize,
    max_depth: usize,
) -> Value {
    let mut visited = HashSet::new();
    synthesize_value_for_type_inner(raw_type, param_name, index, source_file, alt, profile, depth, max_depth, &mut visited)
}

fn synthesize_value_for_type_inner(
    raw_type: &str,
    param_name: &str,
    index: &ProjectIndex,
    source_file: &str,
    alt: bool,
    profile: &LanguageProfile,
    depth: usize,
    max_depth: usize,
    visited: &mut HashSet<String>,
) -> Value {
    let t = raw_type.trim();
    let tl = t.to_lowercase();
    let nl = param_name.to_lowercase();

    // Always resolve primitives regardless of recursion depth
    if tl.contains("float") || tl.contains("double") {
        return if alt { json!(0.0) } else { json!(1.0) };
    }
    if tl == "int" || tl == "number" || tl == "integer" {
        if nl.contains("port") {
            return json!(0);
        }
        return if alt { json!(0) } else { json!(1) };
    }
    if tl == "string" {
        if nl.contains("alphabet") {
            return if alt { json!("abcde") } else { json!("abcdef0123456789") };
        }
        if nl.contains("uri") || nl.contains("url") {
            return if alt { json!("http://localhost:8080/test") } else { json!("https://example.com") };
        }
        if nl.contains("host") {
            return if alt { json!("example.com/") } else { json!("example.com") };
        }
        if nl.contains("pattern") || nl.contains("path") || nl.contains("prefix") {
            return if alt { json!("/users/{id}") } else { json!("/test") };
        }
        return if alt { json!("") } else { json!("test") };
    }
    if tl == "bool" || tl == "boolean" {
        return json!(!alt);
    }

    if tl == "null" || tl == "undefined" || tl == "void" || tl == "mixed" {
        return json!(null);
    }

    // Inline literal unions (`'asc' | 'desc'`, `200 | 404`) and indexed aliases/enums
    let lit_union = extract_inline_literal_union(t);
    if !lit_union.is_empty() {
        let pick_idx = if alt && lit_union.len() > 1 { 1 } else { 0 };
        return lit_union[pick_idx].clone();
    }
    if let Some(alias_vals) = index.resolve_literal_alias(t) {
        if !alias_vals.is_empty() {
            let pick_idx = if alt && alias_vals.len() > 1 { 1 } else { 0 };
            return alias_vals[pick_idx].clone();
        }
    }
    if let Some((fqcn, cases)) = index.resolve_enum(t) {
        if !cases.is_empty() {
            let pick_idx = if alt && cases.len() > 1 { 1 } else { 0 };
            let chosen = &cases[pick_idx];
            if chosen.is_php_enum {
                return json!({
                    "$type": fqcn,
                    "$props": { "name": chosen.case_name }
                });
            } else if let Some(ref val) = chosen.value {
                return val.clone();
            }
        }
    }
    if let Some(arms) = index.resolve_discriminated_union(t) {
        if !arms.is_empty() {
            let pick_idx = if alt && arms.len() > 1 { 1 } else { 0 };
            return Value::Object(arms[pick_idx].clone());
        }
    }

    if depth >= max_depth {
        return json!(null);
    }

    // Nullable: nominal keeps simple scalar or null if mixed; alt synthesizes non-null inner type
    if t.starts_with('?') {
        let inner = &t[1..];
        if !alt && (inner.contains('\\') || index.resolve_class(inner).is_some()) {
            return json!(null);
        }
        return synthesize_value_for_type_inner(inner, param_name, index, source_file, alt, profile, depth, max_depth, visited);
    }

    // Union of array element types (e.g. `Group[]|Route[]`, `array[]|callable[]|string[]`)
    if t.contains("[]") && t.contains('|') {
        if !alt {
            return json!([]);
        }
        let mut items = Vec::new();
        for part in t.split('|').take(2) {
            let p = part.trim().trim_end_matches("[]").trim();
            if !p.is_empty() && p != "null" {
                items.push(synthesize_value_for_type_inner(p, param_name, index, source_file, true, profile, depth + 1, max_depth, visited));
            }
        }
        return Value::Array(items);
    }

    // Map<K, V>
    if tl.starts_with("map<") {
        if !alt {
            return json!({ "$type": "Map", "entries": [] });
        }
        return json!({ "$type": "Map", "entries": [["test", {}]] });
    }

    // Set<T>
    if tl.starts_with("set<") {
        if !alt {
            return json!({ "$type": "Set", "values": [] });
        }
        return json!({ "$type": "Set", "values": ["test"] });
    }

    // Typed associative arrays / Records
    if tl.starts_with("array<string,") || tl.starts_with("record<") {
        if !alt {
            return json!({});
        }
        return json!({ "id": "1" });
    }

    // Typed array / list<T> / Array<T>
    if tl.ends_with("[]")
        || tl.starts_with("array<")
        || tl.starts_with("list<")
        || tl.starts_with("readonlyarray<")
        || (tl.starts_with("readonly ") && tl.ends_with("[]"))
    {
        if !alt {
            return json!([]);
        }
        let elem_type = if tl.ends_with("[]") {
            t.trim_start_matches("readonly ").trim().trim_end_matches("[]").trim()
        } else if let Some(inner) = t.split('<').nth(1).and_then(|s| s.strip_suffix('>')) {
            inner.trim()
        } else {
            "string"
        };
        let elem = synthesize_value_for_type_inner(elem_type, param_name, index, source_file, true, profile, depth + 1, max_depth, visited);
        return json!([elem]);
    }

    if tl == "array" || tl == "iterable" {
        if !alt {
            return json!([]);
        }
        if nl.contains("method") {
            return json!(["GET"]);
        }
        return json!(["test"]);
    }

    // Callbacks / closures / functions (checked AFTER array/collection types so `callable[]` stays an array)
    if tl.contains("callable")
        || tl.contains("closure")
        || tl.contains("function")
        || tl.contains("=>")
        || (tl == "any" && (nl == "getrandom" || nl.contains("randombytes") || nl.contains("getbytes") || nl == "callback" || nl == "cb" || nl == "fn" || nl == "handler" || nl == "predicate" || nl == "next"))
    {
        if nl == "getrandom" || ((nl.contains("random") || nl.contains("bytes")) && (nl.contains("get") || nl.contains("byte"))) {
            let ret_val = if profile.is_js_like() {
                json!({
                    "$type": "Uint8Array",
                    "data": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32]
                })
            } else {
                json!([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16])
            };
            return json!({
                "$type": "Callback",
                "returns": ret_val
            });
        } else if let Some(ret_ty) = extract_arrow_return_type(t) {
            let unwrapped = unwrap_promise_type(ret_ty);
            let ret_val = synthesize_value_for_type_inner(
                unwrapped,
                param_name,
                index,
                source_file,
                alt,
                profile,
                depth + 1,
                max_depth,
                visited,
            );
            return json!({ "$type": "Callback", "returns": ret_val });
        } else if nl == "predicate" {
            return json!({ "$type": "Callback", "returns": !alt });
        }
        return json!({ "$type": "Callback", "returns": null });
    }

    // Union type without array suffix (e.g. `Route|Group`, `string|null`, `string|BackedEnum`, `BigNumber|int|string`)
    if t.contains('|') {
        let candidates: Vec<&str> = t
            .split('|')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null") && !s.eq_ignore_ascii_case("undefined"))
            .collect();
        let is_primitive = |c: &str| -> bool {
            let cl = c.to_lowercase();
            matches!(
                cl.as_str(),
                "int" | "integer" | "number" | "float" | "double" | "string" | "bool" | "boolean" | "array"
            )
        };
        let is_known_or_primitive = |c: &str| -> bool { is_primitive(c) || index.resolve_class(c).is_some() };
        if let Some(chosen) = if alt && candidates.len() > 1 {
            candidates
                .iter()
                .skip(1)
                .copied()
                .find(|c| is_known_or_primitive(c))
                .or_else(|| candidates.get(1).copied())
        } else {
            candidates
                .iter()
                .copied()
                .find(|c| is_known_or_primitive(c))
                .or_else(|| candidates.first().copied())
        } {
            return synthesize_value_for_type_inner(chosen, param_name, index, source_file, alt, profile, depth, max_depth, visited);
        }
    }

    // Known concrete class in ProjectIndex
    if let Some(cls) = index.resolve_class(t) {
        if visited.contains(&cls.name) {
            return json!(null);
        }
        if cls.private_constructor && cls.static_factories.is_empty() {
            return json!({ "$type": "AutoMock", "class": cls.name });
        }
        visited.insert(cls.name.clone());
        let mut dto = if let Some(factory) = choose_best_static_factory(&cls.static_factories, &cls.short_name) {
            let fargs: Vec<Value> = factory
                .parameters
                .iter()
                .map(|p| synthesize_value_for_param_inner(p, index, source_file, false, profile, depth + 1, max_depth, visited))
                .collect();
            json!({
                "$type": cls.name,
                "$factory": factory.name,
                "$ctor": fargs
            })
        } else {
            let cargs: Vec<Value> = cls
                .constructor_params
                .iter()
                .map(|p| synthesize_value_for_param_inner(p, index, source_file, false, profile, depth + 1, max_depth, visited))
                .collect();
            json!({
                "$type": cls.name,
                "$ctor": cargs
            })
        };
        visited.remove(&cls.name);
        if alt && depth + 1 < max_depth && !cls.mutators.is_empty() {
            let mut setup_calls = Vec::new();
            for (m_name, m_params) in cls.mutators.iter().take(3) {
                let args: Vec<Value> = m_params
                    .iter()
                    .map(|p| synthesize_value_for_param_inner(p, index, source_file, false, profile, depth + 1, max_depth, visited))
                    .collect();
                setup_calls.push(json!({ "method": m_name, "args": args }));
            }
            if !setup_calls.is_empty() {
                dto["$setup_calls"] = Value::Array(setup_calls);
            }
        }
        if profile.emit_dto_source_file && !cls.source_file.is_empty() {
            dto["$source_file"] = json!(cls.source_file);
        }
        return dto;
    }

    // Known interface in ProjectIndex
    if alt {
        if let Some(impl_cls) = index.resolve_implementer(t) {
            if !visited.contains(&impl_cls.name) {
                return synthesize_value_for_type_inner(&impl_cls.name, param_name, index, source_file, false, profile, depth + 1, max_depth, visited);
            }
        }
    }
    if index.interface_methods.contains_key(t.trim_start_matches('\\')) || t.ends_with("Interface") {
        return json!({ "$type": "AutoMock", "class": t.trim_start_matches('\\') });
    }

    if tl == "any" {
        if nl.contains("alphabet") {
            return if alt { json!("abcde") } else { json!("abcdef0123456789") };
        }
        if nl.contains("size") || nl.contains("bytes") || nl.contains("length") || nl.contains("count") || nl.contains("limit") {
            return if alt { json!(0) } else { json!(16) };
        }
        if nl.contains("port") {
            return json!(0);
        }
        if nl.contains("uri") || nl.contains("url") {
            return if alt { json!("http://localhost:8080/test") } else { json!("https://example.com") };
        }
        if nl.contains("name") || nl.contains("path") || nl.contains("key") || nl.contains("pattern") || nl.contains("prefix") || nl.contains("host") {
            return json!("test");
        }
        return json!({});
    }

    // Unindexed non-primitive PHP/TS class/interface name or inline structural object with methods -> AutoMock
    if t.contains('\\')
        || t.chars().next().map(|c| c.is_uppercase()).unwrap_or(false)
        || (t.starts_with('{') && t.contains('('))
    {
        return json!({ "$type": "AutoMock", "class": t.trim_start_matches('\\') });
    }

    json!({})
}

fn infer_metadata_value(key: &str, profile: &LanguageProfile) -> Value {
    let k = key.to_lowercase();
    if k.contains("path") || k.contains("host") || k.contains("prefix") {
        json!("/test")
    } else if k.contains("method") || k.contains("code") || k.contains("httpcode") {
        json!(0)
    } else if k.contains("version") {
        json!("1")
    } else if k.contains("watermark") || k.contains("global") || k.contains("passthrough") || k.contains("sse") {
        json!(true)
    } else if k.contains("headers") {
        json!([])
    } else if profile.is_js_like()
        && (k.contains("guards")
            || k.contains("pipes")
            || k.contains("interceptors")
            || k.contains("filters")
            || k.contains("paramtypes")
            || k.contains("controllers")
            || k.contains("providers")
            || k.contains("imports")
            || k.contains("exports"))
    {
        json!([])
    } else {
        json!({ "key": key })
    }
}

fn sanitize_tag(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect()
}

fn is_higher_order_target(target: &TargetDefinition) -> bool {
    if !target.signature.returned_callable_params.is_empty() {
        return true;
    }
    if let Some(ref rt) = target.signature.return_type {
        let r = rt.to_lowercase();
        if r.contains("=>")
            || r.contains("function")
            || r.contains("callable")
            || r.contains("closure")
            || r.contains("decorator")
            || r.contains("middleware")
            || r.contains("handler")
        {
            return true;
        }
    }
    let id_lower = target.id.to_lowercase();
    (id_lower.starts_with("custom")
        && target
            .signature
            .parameters
            .iter()
            .any(|p| p.name.to_lowercase().contains("alphabet") || p.name.to_lowercase().contains("random")))
        || id_lower.ends_with("decorator")
        || id_lower.ends_with("interceptor")
        || id_lower.ends_with("factory")
}

fn short_name_of(name: &str) -> &str {
    name.rsplit('\\')
        .next()
        .unwrap_or(name)
        .rsplit('.')
        .next()
        .unwrap_or(name)
}

fn unwrap_promise_type(raw: &str) -> &str {
    let mut t = raw.trim();
    loop {
        let tl = t.to_lowercase();
        if tl.starts_with("promise<") && t.ends_with('>') {
            t = t[8..t.len() - 1].trim();
        } else {
            break;
        }
    }
    t
}

fn unwrap_return_type(raw: &str) -> Option<&str> {
    let t = unwrap_promise_type(raw).trim_start_matches('?').trim();
    if t.is_empty() {
        return None;
    }
    let primary = if t.contains('|') {
        t.split('|')
            .map(|s| s.trim())
            .find(|s| {
                let sl = s.to_lowercase();
                !sl.is_empty() && sl != "null" && sl != "undefined" && sl != "void" && sl != "never"
            })?
    } else {
        t
    };
    let unwrapped = unwrap_promise_type(primary).trim_start_matches('?').trim();
    let ul = unwrapped.to_lowercase();
    if ul.is_empty() || matches!(ul.as_str(), "null" | "undefined" | "void" | "never") {
        None
    } else {
        Some(unwrapped)
    }
}

fn extract_arrow_return_type(raw: &str) -> Option<&str> {
    let mut t = raw.trim();
    while t.starts_with('(') && t.ends_with(')') {
        let inner = &t[1..t.len() - 1];
        let mut depth = 0i32;
        let mut wraps_all = true;
        for (idx, ch) in inner.char_indices() {
            match ch {
                '(' | '<' | '{' | '[' => depth += 1,
                ')' | '>' | '}' | ']' => {
                    depth -= 1;
                    if depth < 0 && idx < inner.len() - 1 {
                        wraps_all = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if wraps_all && depth == 0 {
            t = inner.trim();
        } else {
            break;
        }
    }

    let bytes = t.as_bytes();
    let mut depth = 0i32;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        let b = bytes[i];
        match b {
            b'(' | b'<' | b'{' | b'[' => depth += 1,
            b')' | b'>' | b'}' | b']' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            b'=' if bytes[i + 1] == b'>' && depth == 0 => {
                let ret = t[i + 2..].trim();
                return if ret.is_empty() { None } else { Some(ret) };
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn is_fluent_builder_method(method: &str) -> bool {
    let ml = method.to_lowercase();
    ml.starts_with("with")
        || ml.starts_with("add")
        || ml.starts_with("set")
        || is_mutator_method(method)
}

fn collect_receiver_names(owner_cls: &str, implements: &[String], index: &ProjectIndex) -> Vec<String> {
    let mut names = Vec::new();
    let mut push_name = |n: &str| {
        let clean = n.trim().trim_start_matches('\\');
        if !clean.is_empty() && !names.iter().any(|x| x == clean) {
            names.push(clean.to_string());
        }
        let short = short_name_of(clean);
        if !short.is_empty() && !names.iter().any(|x| x == short) {
            names.push(short.to_string());
        }
    };
    push_name(owner_cls);
    for imp in implements {
        push_name(imp);
    }
    let mut cur = Some(owner_cls.trim_start_matches('\\').to_string());
    let mut hops = 0usize;
    while let Some(cname) = cur {
        if hops >= 5 {
            break;
        }
        let next = index
            .class_extends
            .get(&cname)
            .or_else(|| index.class_extends.get(short_name_of(&cname)))
            .cloned();
        if let Some(ref sup) = next {
            push_name(sup);
        }
        cur = next;
        hops += 1;
    }
    names
}

fn param_matches_receiver(param_type: &str, receiver_names: &[String]) -> bool {
    if receiver_names.is_empty() {
        return false;
    }
    for raw_arm in param_type.split('|') {
        let arm = raw_arm
            .trim()
            .trim_start_matches('?')
            .trim_start_matches('\\')
            .split('<')
            .next()
            .unwrap_or("")
            .trim();
        if arm.is_empty() {
            continue;
        }
        let al = arm.to_lowercase();
        if matches!(
            al.as_str(),
            "null" | "undefined" | "void" | "mixed" | "any" | "unknown" | "int" | "integer"
                | "number" | "float" | "double" | "string" | "bool" | "boolean" | "array" | "object"
        ) {
            continue;
        }
        if matches!(al.as_str(), "self" | "static" | "this" | "$this") {
            return true;
        }
        let arm_short = short_name_of(arm);
        if receiver_names.iter().any(|rn| rn == arm || short_name_of(rn) == arm_short) {
            return true;
        }
    }
    false
}

fn is_invariant_peer_param(p: &ParameterDefinition) -> bool {
    let nl = p.name.to_lowercase();
    if nl.contains("currency")
        || nl.contains("unit")
        || nl.contains("timezone")
        || nl.contains("tz")
        || nl.contains("locale")
        || nl.contains("zone")
        || nl.contains("context")
        || nl.contains("scale")
        || nl.contains("rounding")
        || nl.contains("precision")
        || nl.contains("format")
    {
        return true;
    }
    let tl = p.param_type.to_lowercase();
    !tl.contains("int")
        && !tl.contains("float")
        && !tl.contains("double")
        && !tl.contains("number")
        && !tl.contains("string")
        && !tl.contains("bool")
}

fn bump_contrasting_scalar(v: &Value) -> Option<Value> {
    match v {
        Value::Bool(b) => Some(json!(!b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(json!(if i <= 0 { 2 } else { i + 1 }))
            } else {
                n.as_f64()
                    .map(|f| json!(if f <= 0.0 { 2.0 } else { f + 1.0 }))
            }
        }
        Value::String(s) => {
            if s.parse::<i64>().is_ok() {
                Some(json!("2"))
            } else if s == "alt" {
                Some(json!("other"))
            } else {
                Some(json!("alt"))
            }
        }
        _ => None,
    }
}

fn build_receiver_peer_dto(
    target: &TargetDefinition,
    owner_cls: &str,
    concrete_class: Option<&str>,
    concrete_source_file: Option<&str>,
    default_factory: Option<&SetupCall>,
    default_ctor_overrides: &BTreeMap<String, Value>,
    index: &ProjectIndex,
    source_file: &str,
    alt: bool,
    profile: &LanguageProfile,
    max_depth: usize,
) -> Option<Value> {
    let type_name = concrete_class.unwrap_or(owner_cls);
    let cls_entry = index.resolve_class(type_name).or_else(|| index.resolve_class(owner_cls));

    let mut dto = if let Some(df) = default_factory {
        let f_sig = target
            .signature
            .static_factories
            .iter()
            .find(|f| f.name == df.method)
            .or_else(|| {
                cls_entry.and_then(|ce| ce.static_factories.iter().find(|f| f.name == df.method))
            });
        let args = if !alt || f_sig.is_none() {
            df.args.clone()
        } else {
            let fs = f_sig.unwrap();
            fs.parameters
                .iter()
                .enumerate()
                .map(|(i, fp)| {
                    let nom = df.args.get(i).cloned().unwrap_or_else(|| {
                        synthesize_value_for_param(fp, index, source_file, false, profile, 1, max_depth)
                    });
                    if is_invariant_peer_param(fp) {
                        nom
                    } else {
                        let mut v = synthesize_value_for_param(fp, index, source_file, true, profile, 1, max_depth);
                        if v == nom {
                            if let Some(bumped) = bump_contrasting_scalar(&nom) {
                                v = bumped;
                            }
                        }
                        v
                    }
                })
                .collect()
        };
        json!({
            "$type": type_name,
            "$factory": df.method,
            "$ctor": args
        })
    } else {
        let is_priv = if concrete_class.is_some() {
            cls_entry.map(|e| e.private_constructor).unwrap_or(target.signature.private_constructor)
        } else {
            target.signature.private_constructor
        };
        if is_priv {
            return None;
        }
        let mut ctor_params: Vec<ParameterDefinition> = if !target.signature.constructor_args.is_empty() {
            target.signature.constructor_args.clone()
        } else if let Some(ce) = cls_entry {
            ce.constructor_params.clone()
        } else {
            Vec::new()
        };
        if let Some(ce) = cls_entry {
            for cp in &ce.constructor_params {
                if !ctor_params.iter().any(|tp| tp.name == cp.name) && default_ctor_overrides.contains_key(&cp.name) {
                    ctor_params.push(cp.clone());
                }
            }
        }
        let cargs: Vec<Value> = ctor_params
            .iter()
            .map(|cp| {
                let nom = default_ctor_overrides.get(&cp.name).cloned().unwrap_or_else(|| {
                    synthesize_value_for_param(cp, index, source_file, false, profile, 1, max_depth)
                });
                if !alt || is_invariant_peer_param(cp) {
                    nom
                } else {
                    let mut v = synthesize_value_for_param(cp, index, source_file, true, profile, 1, max_depth);
                    if v == nom {
                        if let Some(bumped) = bump_contrasting_scalar(&nom) {
                            v = bumped;
                        }
                    }
                    v
                }
            })
            .collect();
        json!({
            "$type": type_name,
            "$ctor": cargs
        })
    };

    if profile.emit_dto_source_file {
        if let Some(csf) = concrete_source_file {
            dto["$source_file"] = json!(csf);
        } else if let Some(ce) = cls_entry {
            if !ce.source_file.is_empty() && ce.source_file != source_file {
                dto["$source_file"] = json!(ce.source_file);
            }
        }
    }
    Some(dto)
}

fn is_callback_param(param: &ParameterDefinition, resolved_cs: &[String]) -> bool {
    if is_collection_type(&param.param_type) {
        return false;
    }
    if resolved_cs.iter().any(|c| c.starts_with("cb_return:")) {
        return true;
    }
    let pt = param.param_type.trim();
    let ptl = pt.to_lowercase();
    pt.contains("=>") || ptl.contains("callable") || ptl.contains("closure")
}

fn synthesize_returned_callable_arg(
    p: &ParameterDefinition,
    index: &ProjectIndex,
    source_file: &str,
    alt: bool,
    profile: &LanguageProfile,
    max_depth: usize,
) -> Value {
    let pn = p.name.to_lowercase();
    let pt = p.param_type.trim();
    let ptl = pt.to_lowercase();

    let is_next_like = matches!(pn.as_str(), "next" | "done" | "cb" | "callback")
        && (ptl.is_empty()
            || ptl == "any"
            || ptl == "unknown"
            || ptl == "next"
            || ptl.contains("function")
            || ptl.contains("callable")
            || ptl.contains("closure")
            || pt.contains("=>"));
    if is_next_like {
        return json!({ "$type": "Callback", "returns": null });
    }

    let resolved_cs = index.resolve_dynamic_constraints_for_file(source_file, &p.constraints, 0);
    let has_props = resolved_cs
        .iter()
        .any(|c| c.starts_with("prop:") || c.starts_with("prop_bool:") || c.starts_with("prop_arr:"));
    if has_props {
        let is_class_or_method_obj = (pt.starts_with('{') && pt.contains('('))
            || index.interface_methods.contains_key(pt.trim_start_matches('\\'))
            || pt.ends_with("Interface")
            || index.resolve_class(pt).is_some();
        if is_class_or_method_obj {
            return json!({ "$type": "AutoMock", "class": pt.trim_start_matches('\\') });
        }
        return synthesize_object_from_prop_constraints(&resolved_cs);
    }

    if alt
        && (ptl.is_empty() || matches!(ptl.as_str(), "any" | "unknown" | "number" | "int" | "integer"))
        && (pn.contains("size") || pn.contains("length") || pn.contains("bytes") || pn.contains("count"))
    {
        return json!(10);
    }

    synthesize_value_for_param(p, index, source_file, alt, profile, 0, max_depth)
}

fn synthesize_mock_return_for_target(effect_target: &str) -> Value {
    let method = effect_target
        .rsplit(|c| c == '.' || c == ':')
        .next()
        .unwrap_or("")
        .to_lowercase();
    if method.starts_with("is") || method.starts_with("has") || method.starts_with("can") {
        json!(true)
    } else if method.ends_with('s') || method.contains("list") || method.contains("all") || method.contains("items") {
        json!(["mock_item"])
    } else if method.contains("count") || method.contains("size") || method.contains("length") {
        json!(1)
    } else if method.starts_with("get") || method.starts_with("find") {
        json!("mocked")
    } else {
        json!({})
    }
}

fn split_class_method(target_id: &str) -> Option<(&str, &str)> {
    if let Some(idx) = target_id.rfind("::") {
        Some((&target_id[..idx], &target_id[idx + 2..]))
    } else if let Some(idx) = target_id.rfind('.') {
        Some((&target_id[..idx], &target_id[idx + 1..]))
    } else {
        None
    }
}

fn is_mutator_method(method: &str) -> bool {
    let m = method.to_lowercase();
    m.starts_with("add")
        || m.starts_with("set")
        || m.starts_with("register")
        || m.starts_with("push")
        || m.starts_with("insert")
        || m.starts_with("enable")
        || m.starts_with("useglobal")
        || m == "name"
        || m == "host"
        || m == "hosts"
        || m == "defaults"
        || m == "prefix"
        || m == "nameprefix"
        || m == "middleware"
        || m == "prependmiddleware"
        || m == "routes"
        || m == "withcors"
        || m == "action"
}

fn is_reader_method(method: &str, profile: &LanguageProfile) -> bool {
    let m = method.to_lowercase();
    if m.starts_with("get")
        || m.starts_with("has")
        || m.starts_with("find")
        || m.starts_with("is")
        || m == "all"
        || m == "getdata"
        || m == "toarray"
        || m == "tobuffer"
        || m == "tostring"
    {
        return true;
    }
    if profile.is_php() {
        matches!(m.as_str(), "__tostring" | "__debuginfo")
    } else {
        matches!(m.as_str(), "__str__" | "__repr__" | "__len__" | "to_dict" | "to_json")
    }
}

fn generate_negative_sample(
    param_type: &str,
    constraint: &str,
    profile: &LanguageProfile,
) -> Option<(Value, String)> {
    let t = param_type.to_lowercase();
    let invalid_arg_exc = profile.invalid_arg_exception_type.to_string();
    let range_exc = profile.range_exception_type.to_string();
    if constraint.contains(">= 0") {
        if t.contains("float") || t.contains("double") {
            return Some((json!(-0.01), invalid_arg_exc));
        } else if t.contains("int") {
            return Some((json!(-1), invalid_arg_exc));
        } else if t.contains("number") {
            return Some((json!(-1), range_exc));
        }
    } else if constraint.contains("> 0") {
        if t.contains("float") || t.contains("double") {
            return Some((json!(0.0), invalid_arg_exc));
        } else if t.contains("int") {
            return Some((json!(0), invalid_arg_exc));
        } else if t.contains("number") {
            return Some((json!(0), range_exc));
        }
    } else if constraint == "non-empty-string" {
        return Some((json!(""), invalid_arg_exc));
    } else if let Ok(re) = Regex::new(r"length\s*==\s*(\d+)") {
        if let Some(caps) = re.captures(constraint) {
            let len: usize = caps[1].parse().unwrap_or(2);
            let sample = "A".repeat(len.saturating_sub(1));
            return Some((json!(sample), invalid_arg_exc));
        }
    }
    None
}

fn default_return_for_type(t: &str) -> Value {
    if t.contains("bool") {
        json!(true)
    } else if t.contains("int") {
        json!(0)
    } else if t.contains("float") {
        json!(0.0)
    } else if t.contains("string") {
        json!("")
    } else {
        json!(null)
    }
}

fn extract_inline_literal_union(raw_type: &str) -> Vec<Value> {
    if !raw_type.contains('|') {
        return Vec::new();
    }
    let mut vals = Vec::new();
    for raw_part in raw_type.split('|') {
        let p = raw_part.trim();
        if p.is_empty() || p.eq_ignore_ascii_case("null") || p.eq_ignore_ascii_case("undefined") {
            continue;
        }
        if (p.starts_with('\'') && p.ends_with('\'') && p.len() >= 2)
            || (p.starts_with('"') && p.ends_with('"') && p.len() >= 2)
        {
            vals.push(json!(&p[1..p.len() - 1]));
        } else if let Ok(n) = p.parse::<i64>() {
            vals.push(json!(n));
        } else {
            return Vec::new();
        }
    }
    if vals.len() >= 2 {
        vals
    } else {
        Vec::new()
    }
}

fn enumerate_param_variants(raw_type: &str, index: &ProjectIndex) -> Vec<(String, Value)> {
    let t = raw_type.trim();
    let inline = extract_inline_literal_union(t);
    if inline.len() >= 2 {
        return inline
            .into_iter()
            .take(4)
            .map(|v| {
                let tag = match &v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                (tag, v)
            })
            .collect();
    }
    if let Some(alias_vals) = index.resolve_literal_alias(t) {
        if alias_vals.len() >= 2 {
            return alias_vals
                .iter()
                .take(4)
                .map(|v| {
                    let tag = match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    (tag, v.clone())
                })
                .collect();
        }
    }
    if let Some((fqcn, cases)) = index.resolve_enum(t) {
        if cases.len() >= 2 {
            return cases
                .iter()
                .take(4)
                .map(|c| {
                    let val = if c.is_php_enum {
                        json!({ "$type": fqcn, "$props": { "name": c.case_name } })
                    } else if let Some(ref v) = c.value {
                        v.clone()
                    } else {
                        json!(c.case_name)
                    };
                    (c.case_name.clone(), val)
                })
                .collect();
        }
    }
    if let Some(arms) = index.resolve_discriminated_union(t) {
        if arms.len() >= 2 {
            return arms
                .iter()
                .take(4)
                .enumerate()
                .map(|(i, arm)| {
                    let tag = ["kind", "type", "tag", "status", "_tag", "variant"]
                        .iter()
                        .find_map(|k| arm.get(*k))
                        .and_then(|v| match v {
                            Value::String(s) => Some(s.clone()),
                            Value::Number(n) => Some(n.to_string()),
                            _ => None,
                        })
                        .unwrap_or_else(|| format!("arm_{}", i));
                    (tag, Value::Object(arm.clone()))
                })
                .collect();
        }
    }
    Vec::new()
}

fn is_string_name_hint(name: &str) -> bool {
    let nl = name.to_lowercase();
    nl.contains("alphabet")
        || nl.contains("code")
        || nl.contains("token")
        || nl.contains("key")
        || nl.contains("name")
        || nl.contains("path")
        || nl.contains("url")
        || nl.contains("pattern")
        || nl.contains("prefix")
        || nl.contains("host")
        || nl.contains("str")
        || nl.contains("text")
}

fn is_collection_type(raw_type: &str) -> bool {
    let tl = raw_type.trim().to_lowercase();
    tl.ends_with("[]")
        || tl.starts_with("array<")
        || tl.starts_with("list<")
        || tl.starts_with("readonlyarray<")
        || tl == "array"
        || tl == "iterable"
        || tl.starts_with("set<")
        || tl.starts_with("map<")
}

fn empty_collection_for_type(raw_type: &str) -> Value {
    let tl = raw_type.trim().to_lowercase();
    if tl.starts_with("set<") {
        json!({ "$type": "Set", "values": [] })
    } else if tl.starts_with("map<") {
        json!({ "$type": "Map", "entries": [] })
    } else {
        json!([])
    }
}

fn multi_element_collection_for_type(
    raw_type: &str,
    param_name: &str,
    count: usize,
    index: &ProjectIndex,
    source_file: &str,
    profile: &LanguageProfile,
    max_depth: usize,
) -> Value {
    let t = raw_type.trim();
    let tl = t.to_lowercase();
    if tl.starts_with("set<") {
        let mut vals = vec![json!("a")];
        if count >= 2 {
            vals.push(json!("b"));
        }
        if count >= 3 {
            vals.push(json!("c"));
        }
        return json!({ "$type": "Set", "values": vals });
    }
    if tl.starts_with("map<") {
        let mut entries = vec![json!(["k1", {}])];
        if count >= 2 {
            entries.push(json!(["k2", {}]));
        }
        return json!({ "$type": "Map", "entries": entries });
    }
    let elem_type = if tl.ends_with("[]") {
        t.trim_start_matches("readonly ").trim().trim_end_matches("[]").trim()
    } else if let Some(inner) = t.split('<').nth(1).and_then(|s| s.strip_suffix('>')) {
        inner.trim()
    } else {
        "string"
    };
    let e0 = synthesize_value_for_type(elem_type, param_name, index, source_file, false, profile, 1, max_depth);
    let e1 = synthesize_value_for_type(elem_type, param_name, index, source_file, true, profile, 1, max_depth);
    let mut items = vec![e0.clone()];
    if count >= 2 {
        items.push(if e1 != e0 { e1 } else if e0.is_number() { json!(2) } else if e0.is_string() { json!("alt") } else { e0.clone() });
    }
    if count >= 3 {
        items.push(if e0.is_number() { json!(3) } else if e0.is_string() { json!("third") } else { e0 });
    }
    Value::Array(items)
}

fn solve_relational_cases(rel_expr: &str, params: &[ParameterDefinition]) -> Vec<(&'static str, Vec<(String, Value)>)> {
    let mut op_found: Option<(&str, usize, usize)> = None;
    for op in ["<=", ">=", "==", "!=", "<", ">"] {
        if let Some(idx) = rel_expr.find(op) {
            op_found = Some((op, idx, op.len()));
            break;
        }
    }
    let Some((op, idx, op_len)) = op_found else {
        return Vec::new();
    };
    let lhs = rel_expr[..idx].trim();
    let rhs = rel_expr[idx + op_len..].trim();
    if !params.iter().any(|p| p.name == lhs) || !params.iter().any(|p| p.name == rhs) {
        return Vec::new();
    }
    let lhs_ty = params.iter().find(|p| p.name == lhs).map(|p| p.param_type.as_str()).unwrap_or("int");
    let tl = lhs_ty.to_lowercase();

    let (small, large, equal): (Value, Value, Value) = if tl.contains("date") {
        let a = json!({ "$type": lhs_ty, "value": "2024-01-01T00:00:00.000Z" });
        let b = json!({ "$type": lhs_ty, "value": "2024-02-01T00:00:00.000Z" });
        (a.clone(), b, a)
    } else if tl.contains("float") || tl.contains("double") {
        (json!(1.0), json!(5.0), json!(3.0))
    } else if tl.contains("int") || tl.contains("number") {
        (json!(1), json!(5), json!(3))
    } else if tl == "string" {
        (json!("aaa"), json!("zzz"), json!("mmm"))
    } else {
        (json!(1), json!(5), json!(3))
    };

    match op {
        "<" | "<=" => vec![
            ("true", vec![(lhs.to_string(), small.clone()), (rhs.to_string(), large.clone())]),
            ("false", vec![(lhs.to_string(), large), (rhs.to_string(), small)]),
            ("eq", vec![(lhs.to_string(), equal.clone()), (rhs.to_string(), equal)]),
        ],
        ">" | ">=" => vec![
            ("true", vec![(lhs.to_string(), large.clone()), (rhs.to_string(), small.clone())]),
            ("false", vec![(lhs.to_string(), small), (rhs.to_string(), large)]),
            ("eq", vec![(lhs.to_string(), equal.clone()), (rhs.to_string(), equal)]),
        ],
        "==" => vec![
            ("true", vec![(lhs.to_string(), equal.clone()), (rhs.to_string(), equal)]),
            ("false", vec![(lhs.to_string(), small), (rhs.to_string(), large)]),
        ],
        "!=" => vec![
            ("true", vec![(lhs.to_string(), small), (rhs.to_string(), large)]),
            ("false", vec![(lhs.to_string(), equal.clone()), (rhs.to_string(), equal)]),
        ],
        _ => Vec::new(),
    }
}

fn plan_prop_setup_chain(
    target_method: &str,
    needed_props: &[String],
    available: &[ClassPropMethodEntry],
    max_steps: usize,
) -> Vec<ClassPropMethodEntry> {
    fn dfs(
        target_method: &str,
        needed_props: &[String],
        available: &[ClassPropMethodEntry],
        max_steps: usize,
        visited: &mut HashSet<String>,
        satisfied: &mut HashSet<String>,
        out: &mut Vec<ClassPropMethodEntry>,
    ) {
        for prop in needed_props {
            if out.len() >= max_steps || satisfied.contains(prop) {
                continue;
            }
            // Prefer writer methods with fewer unsatisfied preconditions so direct roots come cleanly
            let mut candidates: Vec<&ClassPropMethodEntry> = available
                .iter()
                .filter(|pm| {
                    pm.method != target_method
                        && !visited.contains(&pm.method)
                        && pm.writes_props.contains(prop)
                })
                .collect();
            candidates.sort_by_key(|pm| {
                let unsat = pm
                    .reads_props
                    .iter()
                    .filter(|rp| !pm.writes_props.contains(rp) && !satisfied.contains(*rp))
                    .count();
                let is_zero_lifecycle = pm.parameters.is_empty()
                    && matches!(
                        pm.method.to_lowercase().as_str(),
                        "start"
                            | "init"
                            | "initialize"
                            | "open"
                            | "connect"
                            | "compile"
                            | "begin"
                            | "boot"
                            | "enable"
                            | "register"
                    );
                (unsat, if is_zero_lifecycle { 0usize } else { 1usize }, pm.parameters.len())
            });
            if let Some(writer) = candidates.into_iter().next() {
                visited.insert(writer.method.clone());
                let prereqs: Vec<String> = writer
                    .reads_props
                    .iter()
                    .filter(|rp| !writer.writes_props.contains(rp) && !satisfied.contains(*rp))
                    .cloned()
                    .collect();
                if !prereqs.is_empty() {
                    dfs(target_method, &prereqs, available, max_steps, visited, satisfied, out);
                }
                if out.len() < max_steps {
                    for wp in &writer.writes_props {
                        satisfied.insert(wp.clone());
                    }
                    out.push(writer.clone());
                }
            }
        }
    }

    let mut visited = HashSet::new();
    let mut satisfied = HashSet::new();
    let mut out = Vec::new();
    dfs(
        target_method,
        needed_props,
        available,
        max_steps,
        &mut visited,
        &mut satisfied,
        &mut out,
    );
    out
}

#[derive(Debug, Clone)]
enum BoolAst {
    Atom(usize),
    Not(Box<BoolAst>),
    And(Vec<BoolAst>),
    Or(Vec<BoolAst>),
}

impl BoolAst {
    fn eval(&self, mask: usize) -> bool {
        match self {
            BoolAst::Atom(idx) => (mask & (1 << idx)) != 0,
            BoolAst::Not(inner) => !inner.eval(mask),
            BoolAst::And(items) => items.iter().all(|c| c.eval(mask)),
            BoolAst::Or(items) => items.iter().any(|c| c.eval(mask)),
        }
    }
}

fn parse_bool_expr(expr: &str) -> Option<(BoolAst, Vec<String>)> {
    struct Parser<'a> {
        src: &'a str,
        pos: usize,
        atoms: Vec<String>,
    }

    impl<'a> Parser<'a> {
        fn skip_ws(&mut self) {
            while self.pos < self.src.len() {
                let b = self.src.as_bytes()[self.pos];
                if b.is_ascii_whitespace() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        fn starts_with(&self, pat: &str) -> bool {
            self.src[self.pos..].starts_with(pat)
        }
        fn parse_or(&mut self) -> Option<BoolAst> {
            let mut items = vec![self.parse_and()?];
            loop {
                self.skip_ws();
                if self.starts_with("||") {
                    self.pos += 2;
                    items.push(self.parse_and()?);
                } else {
                    break;
                }
            }
            Some(if items.len() == 1 { items.pop().unwrap() } else { BoolAst::Or(items) })
        }
        fn parse_and(&mut self) -> Option<BoolAst> {
            let mut items = vec![self.parse_unary()?];
            loop {
                self.skip_ws();
                if self.starts_with("&&") {
                    self.pos += 2;
                    items.push(self.parse_unary()?);
                } else {
                    break;
                }
            }
            Some(if items.len() == 1 { items.pop().unwrap() } else { BoolAst::And(items) })
        }
        fn parse_unary(&mut self) -> Option<BoolAst> {
            self.skip_ws();
            if self.pos >= self.src.len() {
                return None;
            }
            if self.starts_with("!") {
                // Distinguish `!(expr)` from unary `!flag`
                let after = self.src[self.pos + 1..].trim_start();
                if after.starts_with('(') {
                    self.pos += 1;
                    return Some(BoolAst::Not(Box::new(self.parse_unary()?)));
                }
            }
            if self.starts_with("(") {
                self.pos += 1;
                let inner = self.parse_or()?;
                self.skip_ws();
                if self.starts_with(")") {
                    self.pos += 1;
                }
                return Some(inner);
            }
            let start = self.pos;
            let mut paren_depth: usize = 0;
            let mut quote: Option<char> = None;
            let mut escaped = false;
            while let Some(ch) = self.src[self.pos..].chars().next() {
                if let Some(q) = quote {
                    self.pos += ch.len_utf8();
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == q {
                        quote = None;
                    }
                    continue;
                }
                if ch == '\'' || ch == '"' {
                    quote = Some(ch);
                    self.pos += ch.len_utf8();
                    continue;
                }
                if ch == '(' {
                    paren_depth += 1;
                    self.pos += ch.len_utf8();
                    continue;
                }
                if ch == ')' {
                    if paren_depth == 0 {
                        break;
                    }
                    paren_depth -= 1;
                    self.pos += ch.len_utf8();
                    continue;
                }
                if paren_depth == 0 && (self.starts_with("&&") || self.starts_with("||")) {
                    break;
                }
                self.pos += ch.len_utf8();
            }
            let raw = self.src[start..self.pos].trim();
            if raw.is_empty() {
                return None;
            }
            let idx = if let Some(pos) = self.atoms.iter().position(|a| a == raw) {
                pos
            } else {
                if self.atoms.len() >= 4 {
                    return None;
                }
                self.atoms.push(raw.to_string());
                self.atoms.len() - 1
            };
            Some(BoolAst::Atom(idx))
        }
    }

    let mut parser = Parser {
        src: expr.trim(),
        pos: 0,
        atoms: Vec::new(),
    };
    let ast = parser.parse_or()?;
    if parser.atoms.len() < 2 {
        return None;
    }
    Some((ast, parser.atoms))
}

fn solve_compound_mcdc(comp_expr: &str, params: &[ParameterDefinition]) -> Vec<Vec<(String, Value)>> {
    // Fast-path plain 2-clause expressions so canonical ordering (T/T, T/F, F/T or T/F, F/T, F/F) is preserved
    if !comp_expr.contains('(') {
        if let Some((a, b)) = comp_expr.split_once("&&") {
            if !a.contains("||") && !b.contains("||") && !b.contains("&&") {
                if let (Some((p1, sat1, unsat1)), Some((p2, sat2, unsat2))) =
                    (solve_atomic_predicate(a, params), solve_atomic_predicate(b, params))
                {
                    if p1 != p2 {
                        return vec![
                            vec![(p1.clone(), sat1.clone()), (p2.clone(), sat2)],
                            vec![(p1.clone(), sat1), (p2.clone(), unsat2)],
                            vec![(p1, unsat1)],
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(idx, mut v)| {
                            if idx == 2 {
                                // Keep second param satisfied as in original test expectation (end: 5 vs 0)
                                if let Some((_, s2, _)) = solve_atomic_predicate(b, params) {
                                    v.push((p2.clone(), s2));
                                }
                            }
                            v
                        })
                        .collect();
                    }
                }
            }
        } else if let Some((a, b)) = comp_expr.split_once("||") {
            if !b.contains("||") {
                if let (Some((p1, sat1, unsat1)), Some((p2, sat2, unsat2))) =
                    (solve_atomic_predicate(a, params), solve_atomic_predicate(b, params))
                {
                    if p1 != p2 {
                        return vec![
                            vec![(p1.clone(), sat1), (p2.clone(), unsat2.clone())],
                            vec![(p1.clone(), unsat1.clone()), (p2.clone(), sat2)],
                            vec![(p1, unsat1), (p2, unsat2)],
                        ];
                    }
                }
            }
        }
    }

    let Some((ast, atoms)) = parse_bool_expr(comp_expr) else {
        return Vec::new();
    };
    let mut atom_solutions = Vec::with_capacity(atoms.len());
    for a in &atoms {
        let Some(sol) = solve_atomic_predicate(a, params) else {
            return Vec::new();
        };
        atom_solutions.push(sol);
    }

    let n = atoms.len();
    let total = 1usize << n;
    let mut chosen_masks: Vec<usize> = Vec::new();
    for i in 0..n {
        // Scan masks from all-1s down so true-branch cases come first
        let mut found_pair: Option<(usize, usize)> = None;
        for m1 in (0..total).rev() {
            if (m1 & (1 << i)) == 0 {
                continue;
            }
            let m2 = m1 ^ (1 << i);
            if ast.eval(m1) != ast.eval(m2) {
                found_pair = Some((m1, m2));
                break;
            }
        }
        if let Some((m1, m2)) = found_pair {
            if !chosen_masks.contains(&m1) {
                chosen_masks.push(m1);
            }
            if !chosen_masks.contains(&m2) {
                chosen_masks.push(m2);
            }
        }
    }
    chosen_masks.truncate(5);

    let mut out = Vec::new();
    for mask in chosen_masks {
        if let Some(assigns) = assign_from_mask(mask, &atom_solutions) {
            out.push(assigns);
        }
    }
    out
}

fn assign_from_mask(mask: usize, atom_solutions: &[(String, Value, Value)]) -> Option<Vec<(String, Value)>> {
    let mut by_param: BTreeMap<String, Value> = BTreeMap::new();
    for (idx, (pname, sat, unsat)) in atom_solutions.iter().enumerate() {
        let val = if (mask & (1 << idx)) != 0 { sat } else { unsat };
        if let Some(prev) = by_param.get(pname) {
            if prev != val {
                return None;
            }
        } else {
            by_param.insert(pname.clone(), val.clone());
        }
    }
    Some(by_param.into_iter().collect())
}

fn solve_linear_arith_cases(expr: &str, params: &[ParameterDefinition]) -> Vec<(&'static str, Vec<(String, Value)>)> {
    let clean: String = expr.chars().filter(|c| !c.is_whitespace()).collect();
    let mut op_found: Option<(&str, usize)> = None;
    for op in ["<=", ">=", "==", "!=", "<", ">"] {
        if let Some(idx) = clean.find(op) {
            op_found = Some((op, idx));
            break;
        }
    }
    let Some((op, idx)) = op_found else {
        return Vec::new();
    };
    let lhs = &clean[..idx];
    let rhs = &clean[idx + op.len()..];

    let is_float = |name: &str| -> bool {
        params
            .iter()
            .find(|p| p.name == name)
            .map(|p| {
                let l = p.param_type.to_lowercase();
                l.contains("float") || l.contains("double")
            })
            .unwrap_or(false)
    };
    let num_val = |name: &str, v: i64| -> Value {
        if is_float(name) { json!(v as f64) } else { json!(v) }
    };

    // Parse `(k*)?p1 (+|-) p2` on LHS
    let sum_re = Regex::new(r"^(?:(\d+)\*)?\$?([A-Za-z_][A-Za-z0-9_]*)([+-])\$?([A-Za-z_][A-Za-z0-9_]*)$").unwrap();
    let scale_re = Regex::new(r"^(\d+)\*\$?([A-Za-z_][A-Za-z0-9_]*)$").unwrap();
    let clean_rhs = rhs.trim_start_matches('$');

    if let Some(cap) = sum_re.captures(lhs) {
        let k: i64 = cap.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(1).max(1);
        let p1 = &cap[2];
        let sign: i64 = if &cap[3] == "+" { 1 } else { -1 };
        let p2 = &cap[4];
        if !params.iter().any(|p| p.name == p1) || !params.iter().any(|p| p.name == p2) {
            return Vec::new();
        }

        if let Ok(rhs_n) = clean_rhs.parse::<i64>() {
            // k * p1 + sign * p2 vs rhs_n
            let v1 = 2i64;
            let eq_v2 = (rhs_n - k * v1) * sign;
            let gt_v2 = eq_v2 + sign * 2;
            let lt_v2 = eq_v2 - sign * 2;
            let eq_case = vec![(p1.to_string(), num_val(p1, v1)), (p2.to_string(), num_val(p2, eq_v2))];
            let gt_case = vec![(p1.to_string(), num_val(p1, v1)), (p2.to_string(), num_val(p2, gt_v2))];
            let lt_case = vec![(p1.to_string(), num_val(p1, v1)), (p2.to_string(), num_val(p2, lt_v2))];
            return match op {
                ">" | ">=" => vec![("true", gt_case), ("false", lt_case), ("boundary", eq_case)],
                "<" | "<=" => vec![("true", lt_case), ("false", gt_case), ("boundary", eq_case)],
                "==" => vec![("true", eq_case), ("false", gt_case)],
                "!=" => vec![("true", gt_case), ("false", eq_case)],
                _ => Vec::new(),
            };
        } else if params.iter().any(|p| p.name == clean_rhs) && clean_rhs != p1 && clean_rhs != p2 {
            // k * p1 + sign * p2 vs p3
            let p3 = clean_rhs;
            let v1 = 3i64;
            let v2 = 2i64;
            let eq_v3 = k * v1 + sign * v2;
            let eq_case = vec![
                (p1.to_string(), num_val(p1, v1)),
                (p2.to_string(), num_val(p2, v2)),
                (p3.to_string(), num_val(p3, eq_v3)),
            ];
            let gt_case = vec![
                (p1.to_string(), num_val(p1, v1)),
                (p2.to_string(), num_val(p2, v2)),
                (p3.to_string(), num_val(p3, eq_v3 - 2)),
            ];
            let lt_case = vec![
                (p1.to_string(), num_val(p1, v1)),
                (p2.to_string(), num_val(p2, v2)),
                (p3.to_string(), num_val(p3, eq_v3 + 2)),
            ];
            return match op {
                ">" | ">=" => vec![("true", gt_case), ("false", lt_case), ("boundary", eq_case)],
                "<" | "<=" => vec![("true", lt_case), ("false", gt_case), ("boundary", eq_case)],
                "==" => vec![("true", eq_case), ("false", gt_case)],
                "!=" => vec![("true", gt_case), ("false", eq_case)],
                _ => Vec::new(),
            };
        }
    } else if let Some(cap) = scale_re.captures(lhs) {
        let k: i64 = cap[1].parse().unwrap_or(1).max(1);
        let p1 = &cap[2];
        if params.iter().any(|p| p.name == p1) && params.iter().any(|p| p.name == clean_rhs) && clean_rhs != p1 {
            let p2 = clean_rhs;
            let v1 = 3i64;
            let eq_v2 = k * v1;
            let eq_case = vec![(p1.to_string(), num_val(p1, v1)), (p2.to_string(), num_val(p2, eq_v2))];
            let gt_case = vec![(p1.to_string(), num_val(p1, v1)), (p2.to_string(), num_val(p2, eq_v2 - 2))];
            let lt_case = vec![(p1.to_string(), num_val(p1, v1)), (p2.to_string(), num_val(p2, eq_v2 + 2))];
            return match op {
                ">" | ">=" => vec![("true", gt_case), ("false", lt_case), ("boundary", eq_case)],
                "<" | "<=" => vec![("true", lt_case), ("false", gt_case), ("boundary", eq_case)],
                "==" => vec![("true", eq_case), ("false", gt_case)],
                "!=" => vec![("true", gt_case), ("false", eq_case)],
                _ => Vec::new(),
            };
        }
    }

    Vec::new()
}

/// Public multi-parameter condition solver (compound boolean, relational, linear arithmetic)
/// used by `--coverage-guided` when targeting multi-parameter conditions & `else` branches.
pub fn solve_condition_for_params(
    raw_cond: &str,
    params: &[ParameterDefinition],
    want_true: bool,
) -> Option<Vec<(String, Value)>> {
    let mut normalized = raw_cond
        .replace('$', "")
        .replace("===", "==")
        .replace("!==", "!=")
        .replace(" is not None", " != null")
        .replace(" is None", " == null")
        .replace(" != nil", " != null")
        .replace(" == nil", " == null");
    for (pat, rep) in [
        (r"\band\b", "&&"),
        (r"\bor\b", "||"),
        (r"\bTrue\b", "true"),
        (r"\bFalse\b", "false"),
        (r"(^|[(\s])not\s+", "${1}!"),
    ] {
        if let Ok(re) = Regex::new(pat) {
            normalized = re.replace_all(&normalized, rep).into_owned();
        }
    }
    let cond = normalized.trim();
    if cond.is_empty() {
        return None;
    }

    // 1. Compound boolean expression (`&&` / `||`)
    if cond.contains("&&") || cond.contains("||") {
        if let Some((ast, atoms)) = parse_bool_expr(cond) {
            let mut atom_solutions = Vec::with_capacity(atoms.len());
            for a in &atoms {
                atom_solutions.push(solve_atomic_predicate(a, params)?);
            }
            let total = 1usize << atoms.len();
            for mask in (0..total).rev() {
                if ast.eval(mask) == want_true {
                    if let Some(assigns) = assign_from_mask(mask, &atom_solutions) {
                        return Some(assigns);
                    }
                }
            }
        }
    }

    // 2. Linear arithmetic (`a + b > c`, `a + b > 10`)
    if cond.contains('+') || cond.contains('-') || cond.contains('*') {
        let arith_cases = solve_linear_arith_cases(cond, params);
        let desired_tag = if want_true { "true" } else { "false" };
        if let Some((_, assigns)) = arith_cases.iter().find(|(tag, _)| *tag == desired_tag) {
            return Some(assigns.clone());
        }
    }

    // 3. Relational `p1 <op> p2`
    let rel_clean = cond.trim_matches(|c| c == '(' || c == ')').trim();
    let rel_cases = solve_relational_cases(rel_clean, params);
    if !rel_cases.is_empty() {
        let desired_tag = if want_true { "true" } else { "false" };
        if let Some((_, assigns)) = rel_cases.iter().find(|(tag, _)| *tag == desired_tag) {
            return Some(assigns.clone());
        }
    }

    // 4. Single atomic predicate
    if let Some((pname, sat, unsat)) = solve_atomic_predicate(rel_clean, params) {
        if params.iter().any(|p| p.name == pname) {
            return Some(vec![(pname, if want_true { sat } else { unsat })]);
        }
    }

    None
}

fn solve_atomic_predicate(pred: &str, params: &[ParameterDefinition]) -> Option<(String, Value, Value)> {
    let t = pred.trim();
    for op in ["<=", ">=", "==", "!=", "<", ">"] {
        if let Some(idx) = t.find(op) {
            let pname = t[..idx].trim().to_string();
            let raw_val = t[idx + op.len()..].trim();
            let is_float = params
                .iter()
                .find(|p| p.name == pname)
                .map(|p| {
                    let l = p.param_type.to_lowercase();
                    l.contains("float") || l.contains("double")
                })
                .unwrap_or(false);
            if let Ok(n) = raw_val.parse::<i64>() {
                let (sat, unsat) = match op {
                    ">" => (if is_float { json!(n as f64 + 1.0) } else { json!(n + 1) }, json!(n)),
                    ">=" => (if is_float { json!(n as f64) } else { json!(n) }, json!(n - 1)),
                    "<" => (if is_float { json!(n as f64 - 1.0) } else { json!(n - 1) }, json!(n)),
                    "<=" => (if is_float { json!(n as f64) } else { json!(n) }, json!(n + 1)),
                    "==" => (json!(n), json!(n + 1)),
                    "!=" => (json!(n + 1), json!(n)),
                    _ => return None,
                };
                return Some((pname, sat, unsat));
            }
            if raw_val == "true" || raw_val == "false" {
                let b = raw_val == "true";
                return if op == "!=" {
                    Some((pname, json!(!b), json!(b)))
                } else {
                    Some((pname, json!(b), json!(!b)))
                };
            }
            if raw_val == "null" {
                return if op == "!=" {
                    Some((pname, json!("test"), Value::Null))
                } else {
                    Some((pname, Value::Null, json!("test")))
                };
            }
            let lit = raw_val.trim_matches('\'').trim_matches('"');
            return if op == "!=" {
                Some((pname, json!("__other__"), json!(lit)))
            } else {
                Some((pname, json!(lit), json!("__other__")))
            };
        }
    }
    if let Some(pname) = t.strip_prefix('!') {
        Some((pname.trim().to_string(), json!(false), json!(true)))
    } else if !t.is_empty() {
        Some((t.to_string(), json!(true), json!(false)))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{ParameterDefinition, SignatureDefinition, SourceMetadata, TargetKind};

    fn make_target(id: &str, params: Vec<ParameterDefinition>) -> TargetDefinition {
        TargetDefinition {
            id: id.to_string(),
            kind: TargetKind::Method,
            signature: SignatureDefinition {
                constructor_args: Vec::new(),
                parameters: params,
                return_type: Some("bool".to_string()),
                static_factories: Vec::new(),
                implements: Vec::new(),
                private_constructor: false,
                is_abstract: false,
                returned_callable_params: Vec::new(),
            },
            detected_side_effects: Vec::new(),
            metadata_keys: Vec::new(),
            relational_constraints: Vec::new(),
            sequential_mock_targets: Vec::new(),
            has_catch_block: false,
            emitted_events: Vec::new(),
            reads_props: Vec::new(),
            writes_props: Vec::new(),
            mock_call_hints: Vec::new(),
            line_range: None,
            required_env_vars: Vec::new(),
            required_constants: Vec::new(),
            process_isolation: false,
            scenarios: Vec::new(),
        }
    }

    #[test]
    fn test_solver_relational_compound_loop_cmp_and_regex_counterexample() {
        let solver = SymbolicSolver::new(SolverConfig::default());
        let mut target = make_target(
            "RangeService.validate",
            vec![
                ParameterDefinition {
                    name: "start".to_string(),
                    param_type: "number".to_string(),
                    constraints: vec!["cmp:>:0".to_string(), "cmp:<:100".to_string()],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "end".to_string(),
                    param_type: "number".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "code".to_string(),
                    param_type: "string".to_string(),
                    constraints: vec!["regex:/^[A-Z]{3}$/".to_string(), "valid:AAA".to_string()],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "items".to_string(),
                    param_type: "string[]".to_string(),
                    constraints: vec!["loop_iter".to_string()],
                    default_value: None,
                },
            ],
        );
        target.relational_constraints = vec![
            "rel:start<end".to_string(),
            "compound:start > 0&&end > 0".to_string(),
        ];

        let scenarios = solver.solve_target_with_index(&target, "src/range.ts", &ProjectIndex::default());
        assert!(scenarios.iter().any(|s| s.name.contains("_rel_start_end_true") && s.inputs["start"] == 1 && s.inputs["end"] == 5));
        assert!(scenarios.iter().any(|s| s.name.contains("_rel_start_end_false") && s.inputs["start"] == 5 && s.inputs["end"] == 1));
        assert!(scenarios.iter().any(|s| s.name.contains("_mcdc_") && s.inputs["start"] == 1 && s.inputs["end"] == 0));
        assert!(scenarios.iter().any(|s| s.name.contains("_range_start_mid") && s.inputs["start"] == 50));
        assert!(scenarios.iter().any(|s| s.name.contains("_invalid_regex") && s.inputs["code"] == "!!!INVALID!!!" && s.expected.outcome == OutcomeKind::Return));
        assert!(scenarios.iter().any(|s| s.inputs["items"] == json!([])));
        assert!(scenarios.iter().any(|s| s.name.ends_with("_loop_multi") && s.inputs["items"].as_array().map(|a| a.len() == 2).unwrap_or(false)));
    }

    #[test]
    fn test_solver_enums_ctor_sequential_mocks_seams_and_events() {
        let mut idx = ProjectIndex::new();
        idx.index_source_metadata_with_dir(
            None,
            "src/types.ts",
            "export enum Role { Admin = 'admin', User = 'user' }\nexport type Dir = 'asc' | 'desc';\n",
            false,
        );

        let mut target = make_target(
            "JobRunner.run",
            vec![
                ParameterDefinition {
                    name: "role".to_string(),
                    param_type: "Role".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "dir".to_string(),
                    param_type: "Dir".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
            ],
        );
        target.signature.constructor_args = vec![
            ParameterDefinition {
                name: "repo".to_string(),
                param_type: "JobRepo".to_string(),
                constraints: vec![],
                default_value: None,
            },
            ParameterDefinition {
                name: "mode".to_string(),
                param_type: "string".to_string(),
                constraints: vec!["eq:strict".to_string()],
                default_value: None,
            },
        ];
        target.detected_side_effects = vec![
            DetectedSideEffect {
                effect_type: "service_call".to_string(),
                target: "repo.next".to_string(),
                mockable: true,
            },
            DetectedSideEffect {
                effect_type: "clock_read".to_string(),
                target: "clock.now".to_string(),
                mockable: true,
            },
        ];
        target.sequential_mock_targets = vec!["repo.next".to_string()];
        target.has_catch_block = true;
        target.emitted_events = vec!["job.finished".to_string()];

        let mut doc = ScenarioDocument {
            schema: None,
            schema_version: "1.0".to_string(),
            source: SourceMetadata {
                file: "src/runner.ts".to_string(),
                content_hash: "sha256:test".to_string(),
                analyzer: "test".to_string(),
                dependencies: BTreeMap::new(),
            },
            fixtures: BTreeMap::new(),
            targets: vec![target],
        };

        let solver = SymbolicSolver::new(SolverConfig::default());
        solver.solve_document_with_index(&mut doc, &idx);
        let scs = &doc.targets[0].scenarios;

        assert!(scs.iter().any(|s| s.inputs["role"] == "admin"));
        assert!(scs.iter().any(|s| s.name.contains("_enum_role_User") && s.inputs["role"] == "user"));
        assert!(scs.iter().any(|s| s.name.contains("_enum_dir_desc") && s.inputs["dir"] == "desc"));
        assert!(scs.iter().any(|s| s.name.contains("_ctor_mode_strict") && s.constructor_overrides.get("mode") == Some(&json!("strict"))));
        assert!(scs.iter().any(|s| s.name.ends_with("_mock_seq_next") && matches!(&s.mocks[0], MockReferenceOrInline::Inline(f) if f.returns.len() >= 2)));
        assert!(scs.iter().any(|s| s.name.ends_with("_mock_throws_next") && matches!(&s.mocks[0], MockReferenceOrInline::Inline(f) if f.returns[0].exception.is_some())));
        assert!(scs.iter().any(|s| s.name.ends_with("_with_seams") && s.seams.clock_iso.is_some()));
        assert!(scs.iter().any(|s| s.name.ends_with("_emits_events") && !s.expected.expected_events.is_empty()));
    }

    #[test]
    fn test_solver_property_flow_chains_nullable_mock_and_ts_negative_guard() {
        let mut open_t = make_target("Channel.open", vec![]);
        open_t.writes_props = vec!["connected".to_string()];

        let mut send_t = make_target(
            "Channel.send",
            vec![ParameterDefinition {
                name: "retries".to_string(),
                param_type: "number".to_string(),
                constraints: vec!["> 0".to_string()],
                default_value: None,
            }],
        );
        send_t.reads_props = vec!["connected".to_string()];
        send_t.signature.constructor_args = vec![ParameterDefinition {
            name: "store".to_string(),
            param_type: "TokenStore".to_string(),
            constraints: vec![],
            default_value: None,
        }];
        send_t.detected_side_effects = vec![DetectedSideEffect {
            effect_type: "service_call".to_string(),
            target: "store.getToken".to_string(),
            mockable: true,
        }];

        let mut idx = ProjectIndex::new();
        idx.index_source_metadata_with_dir(
            None,
            "src/store.ts",
            "export interface TokenStore { getToken(): string | null; }\n",
            false,
        );

        let mut doc = ScenarioDocument {
            schema: None,
            schema_version: "1.0".to_string(),
            source: SourceMetadata {
                file: "src/channel.ts".to_string(),
                content_hash: "sha256:ch".to_string(),
                analyzer: "test".to_string(),
                dependencies: BTreeMap::new(),
            },
            fixtures: BTreeMap::new(),
            targets: vec![open_t, send_t],
        };

        let solver = SymbolicSolver::new(SolverConfig::default());
        solver.solve_document_with_index(&mut doc, &idx);

        let send_scs = &doc.targets[1].scenarios;
        assert!(
            send_scs.iter().any(|s| {
                s.name == "Channel_send_after_open"
                    && s.tags.contains(&"stateful_prop_chain".to_string())
                    && s.setup_calls.iter().any(|c| c.method == "open")
            }),
            "Expected Channel_send_after_open stateful_prop_chain scenario"
        );
        assert!(
            send_scs.iter().any(|s| {
                s.name == "Channel_send_mock_null"
                    && matches!(s.mocks.first(), Some(MockReferenceOrInline::Inline(f)) if f.returns[0].return_value == Some(Value::Null))
            }),
            "Expected Channel_send_mock_null scenario for nullable interface method"
        );
        assert!(
            send_scs.iter().any(|s| {
                s.name.contains("_guard_retries_")
                    && s.expected.outcome == OutcomeKind::Exception
                    && s.expected.exception_type.as_deref() == Some("RangeError")
            }),
            "Expected RangeError negative guard scenario for TS number > 0"
        );
    }

    #[test]
    fn test_solver_multi_clause_mcdc_linear_arith_discriminated_union_and_mock_hints() {
        use crate::ir::MockCallHint;

        let mut idx = ProjectIndex::new();
        idx.index_source_metadata_with_dir(
            None,
            "src/shapes.ts",
            r#"
            export type Shape =
              | { kind: 'circle'; radius: number }
              | { kind: 'rect'; width: number; height: number };
            export interface Logger { log(msg: string): void; }
            export interface Repo { find(id: string): string; fill(buf: any): boolean; }
            "#,
            false,
        );
        // Inherited parent class prop writer
        idx.index_source_metadata_with_dir(
            None,
            "src/Flow.ts",
            "export class AuthChannel extends BaseChannel {}\n",
            false,
        );
        let mut base_doc = ScenarioDocument {
            schema: None,
            schema_version: "1.0".to_string(),
            source: SourceMetadata {
                file: "src/base.ts".to_string(),
                content_hash: "sha256:b".to_string(),
                analyzer: "test".to_string(),
                dependencies: BTreeMap::new(),
            },
            fixtures: BTreeMap::new(),
            targets: vec![{
                let mut t = make_target("BaseChannel.open", vec![]);
                t.writes_props = vec!["connected".to_string()];
                t
            }],
        };
        idx.index_document(&base_doc);
        let _ = &mut base_doc;

        // Multi-step AuthChannel: open (inherited, writes connected) -> auth (reads connected, writes authed) -> send (reads authed)
        let mut auth_t = make_target("AuthChannel.auth", vec![]);
        auth_t.reads_props = vec!["connected".to_string()];
        auth_t.writes_props = vec!["authed".to_string()];

        let mut send_t = make_target(
            "AuthChannel.send",
            vec![
                ParameterDefinition { name: "a".to_string(), param_type: "number".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "b".to_string(), param_type: "number".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "c".to_string(), param_type: "number".to_string(), constraints: vec![], default_value: None },
                ParameterDefinition { name: "shape".to_string(), param_type: "Shape".to_string(), constraints: vec![], default_value: None },
            ],
        );
        send_t.reads_props = vec!["authed".to_string()];
        send_t.relational_constraints = vec![
            "compound:(a > 0 && b > 0) || c > 10".to_string(),
            "arith:a + b > c".to_string(),
        ];
        send_t.signature.constructor_args = vec![
            ParameterDefinition { name: "repo".to_string(), param_type: "Repo".to_string(), constraints: vec![], default_value: None },
            ParameterDefinition { name: "logger".to_string(), param_type: "Logger".to_string(), constraints: vec![], default_value: None },
        ];
        send_t.detected_side_effects = vec![
            DetectedSideEffect { effect_type: "service_call".to_string(), target: "repo.find".to_string(), mockable: true },
            DetectedSideEffect { effect_type: "service_call".to_string(), target: "repo.fill".to_string(), mockable: true },
            DetectedSideEffect { effect_type: "service_call".to_string(), target: "logger.log".to_string(), mockable: true },
            DetectedSideEffect { effect_type: "fs_read".to_string(), target: "fs.read:config.json".to_string(), mockable: true },
        ];
        send_t.mock_call_hints = vec![
            MockCallHint { target: "repo.find".to_string(), literal_args: vec![json!("A")], unconditional: false, mutate_arg_index: None, mutate_prop: None },
            MockCallHint { target: "repo.find".to_string(), literal_args: vec![json!("B")], unconditional: false, mutate_arg_index: None, mutate_prop: None },
            MockCallHint { target: "repo.fill".to_string(), literal_args: vec![], unconditional: false, mutate_arg_index: Some(0), mutate_prop: Some("loaded".to_string()) },
            MockCallHint { target: "logger.log".to_string(), literal_args: vec![], unconditional: true, mutate_arg_index: None, mutate_prop: None },
        ];

        let mut doc = ScenarioDocument {
            schema: None,
            schema_version: "1.0".to_string(),
            source: SourceMetadata {
                file: "src/auth.ts".to_string(),
                content_hash: "sha256:a".to_string(),
                analyzer: "test".to_string(),
                dependencies: BTreeMap::new(),
            },
            fixtures: BTreeMap::new(),
            targets: vec![auth_t, send_t],
        };

        let solver = SymbolicSolver::new(SolverConfig::default());
        solver.solve_document_with_index(&mut doc, &idx);
        let scs = &doc.targets[1].scenarios;

        // Multi-clause MC/DC (c > 10 arm covered + joint false arm)
        assert!(scs.iter().any(|s| s.tags.contains(&"mcdc".to_string()) && s.inputs["c"].as_i64().unwrap_or(0) > 10));
        // Linear arithmetic `a + b > c`
        assert!(scs.iter().any(|s| s.tags.contains(&"linear_arith".to_string()) && s.name.ends_with("_true")));
        assert!(scs.iter().any(|s| s.tags.contains(&"linear_arith".to_string()) && s.name.ends_with("_boundary")));
        // Discriminated union variants
        assert!(scs.iter().any(|s| s.inputs["shape"]["kind"] == "circle"));
        assert!(scs.iter().any(|s| s.inputs["shape"]["kind"] == "rect"));
        // 2-step ordered state-machine chain including inherited `open` then `auth`
        let chain_sc = scs.iter().find(|s| s.tags.contains(&"stateful_prop_chain".to_string())).unwrap();
        let chain_methods: Vec<&str> = chain_sc.setup_calls.iter().map(|c| c.method.as_str()).collect();
        assert_eq!(chain_methods, vec!["open", "auth"]);
        // when_args multi-fixture specialization
        assert!(scs.iter().any(|s| s.name.contains("_mock_when_args_find")));
        // expect_calls synthesis
        assert!(scs.iter().any(|s| {
            s.name.contains("_mock_expect_calls_log")
                && s.mocks.iter().any(|m| matches!(m, MockReferenceOrInline::Inline(f) if f.target == "logger.log" && f.expect_calls == Some(1)))
        }));
        // mutate_args synthesis
        assert!(scs.iter().any(|s| {
            s.name.contains("_mock_mutate_fill")
                && s.mocks.iter().any(|m| matches!(m, MockReferenceOrInline::Inline(f) if f.target == "repo.fill" && !f.mutate_args.is_empty()))
        }));
        // fs_read literal filename seam
        assert!(scs.iter().any(|s| s.seams.fs_files.contains_key("config.json")));

        // Public condition solver helper (true and negated for else)
        let neg_joint = solve_condition_for_params("a > 0 && b > 0", &doc.targets[1].signature.parameters, false).unwrap();
        assert!(neg_joint.iter().any(|(k, v)| (k == "a" || k == "b") && v == 0));
    }

    #[test]
    fn test_stage1_post_calls_and_fingerprinting() {
        use crate::ir::FactorySignature;
        use crate::project_index::ClassIndexEntry;

        let mut idx = ProjectIndex::new();
        idx.classes.insert(
            "SchemaBuilder".to_string(),
            ClassIndexEntry {
                name: "SchemaBuilder".to_string(),
                short_name: "SchemaBuilder".to_string(),
                source_file: "src/schema.ts".to_string(),
                implements: vec![],
                private_constructor: false,
                is_abstract: false,
                constructor_params: vec![],
                static_factories: vec![FactorySignature {
                    name: "create".to_string(),
                    parameters: vec![],
                }],
                mutators: vec![],
                consumer_methods: vec![
                    (
                        "safeParse".to_string(),
                        vec![ParameterDefinition {
                            name: "input".to_string(),
                            param_type: "string".to_string(),
                            constraints: vec![],
                            default_value: None,
                        }],
                    ),
                    ("build".to_string(), vec![]),
                ],
                method_return_types: BTreeMap::new(),
                prop_methods: vec![],
            },
        );
        idx.short_name_map
            .insert("SchemaBuilder".to_string(), "SchemaBuilder".to_string());

        let solver = SymbolicSolver::new(SolverConfig::default());

        // 1. Standalone function returning Promise<SchemaBuilder | null> -> chains post_calls
        let mut fn_target = make_target("makeSchema", vec![]);
        fn_target.kind = TargetKind::Function;
        fn_target.signature.return_type = Some("Promise<SchemaBuilder | null>".to_string());
        let fn_scs = solver.solve_target_with_index(&fn_target, "src/schema.ts", &idx);
        assert!(
            fn_scs.iter().any(|s| {
                s.name == "makeSchema_post_safeParse"
                    && s.tags.contains(&"post_call_chain".to_string())
                    && s.post_calls == vec![SetupCall { method: "safeParse".to_string(), args: vec![json!("test")] }]
            }),
            "Expected makeSchema_post_safeParse scenario"
        );
        assert!(fn_scs.iter().any(|s| s.name == "makeSchema_post_build"));

        // 2. Fluent builder method on same class (`withStrict`) -> chains post_calls
        let mut fluent_target = make_target("SchemaBuilder.withStrict", vec![]);
        fluent_target.signature.return_type = Some("SchemaBuilder".to_string());
        let fluent_scs = solver.solve_target_with_index(&fluent_target, "src/schema.ts", &idx);
        assert!(fluent_scs.iter().any(|s| s.name == "SchemaBuilder_withStrict_post_safeParse"));

        // 3. Static factory on same class (`create`) -> chains post_calls
        let mut factory_target = make_target("SchemaBuilder.create", vec![]);
        factory_target.signature.return_type = Some("SchemaBuilder".to_string());
        factory_target.signature.static_factories = vec![FactorySignature {
            name: "create".to_string(),
            parameters: vec![],
        }];
        let factory_scs = solver.solve_target_with_index(&factory_target, "src/schema.ts", &idx);
        assert!(factory_scs.iter().any(|s| s.name == "SchemaBuilder_create_post_safeParse"));

        // 4. Non-factory, non-builder method on same class returning SchemaBuilder -> skips post_calls
        let mut plain_target = make_target("SchemaBuilder.getCopy", vec![]);
        plain_target.signature.return_type = Some("SchemaBuilder".to_string());
        let plain_scs = solver.solve_target_with_index(&plain_target, "src/schema.ts", &idx);
        assert!(!plain_scs.iter().any(|s| s.tags.contains(&"post_call_chain".to_string())));

        // 5. Fingerprinting distinguishes post_calls and concrete_class
        let base_sc = fn_scs[0].clone();
        let mut with_post = base_sc.clone();
        with_post.post_calls = vec![SetupCall { method: "build".to_string(), args: vec![] }];
        let mut with_concrete = base_sc.clone();
        with_concrete.concrete_class = Some("ConcreteA".to_string());
        assert_ne!(scenario_fingerprint(&base_sc), scenario_fingerprint(&with_post));
        assert_ne!(scenario_fingerprint(&base_sc), scenario_fingerprint(&with_concrete));
    }

    #[test]
    fn test_stage2_abstract_class_resolution_and_propagation() {
        use crate::ir::FactorySignature;
        use crate::project_index::ClassIndexEntry;

        // Case A: Abstract TS class resolved to cross-file concrete subclass with extra ctor param
        let mut idx = ProjectIndex::new();
        idx.classes.insert(
            "ConcreteHandler".to_string(),
            ClassIndexEntry {
                name: "ConcreteHandler".to_string(),
                short_name: "ConcreteHandler".to_string(),
                source_file: "src/ConcreteHandler.ts".to_string(),
                implements: vec!["BaseHandler".to_string()],
                private_constructor: false,
                is_abstract: false,
                constructor_params: vec![
                    ParameterDefinition {
                        name: "prefix".to_string(),
                        param_type: "string".to_string(),
                        constraints: vec![],
                        default_value: None,
                    },
                    ParameterDefinition {
                        name: "extra".to_string(),
                        param_type: "number".to_string(),
                        constraints: vec![],
                        default_value: None,
                    },
                ],
                static_factories: vec![],
                mutators: vec![],
                consumer_methods: vec![],
                method_return_types: BTreeMap::new(),
                prop_methods: vec![],
            },
        );
        idx.interface_impls
            .insert("BaseHandler".to_string(), vec!["ConcreteHandler".to_string()]);

        let mut init_t = make_target("BaseHandler.init", vec![]);
        init_t.signature.is_abstract = true;
        init_t.writes_props = vec!["ready".to_string()];

        let mut handle_t = make_target(
            "BaseHandler.handle",
            vec![ParameterDefinition {
                name: "path".to_string(),
                param_type: "string".to_string(),
                constraints: vec![],
                default_value: None,
            }],
        );
        handle_t.signature.is_abstract = true;
        handle_t.signature.constructor_args = vec![ParameterDefinition {
            name: "prefix".to_string(),
            param_type: "string".to_string(),
            constraints: vec![],
            default_value: None,
        }];
        handle_t.reads_props = vec!["ready".to_string()];

        let mut doc = ScenarioDocument {
            schema: None,
            schema_version: "1.0".to_string(),
            source: SourceMetadata {
                file: "src/BaseHandler.ts".to_string(),
                content_hash: "sha256:abs".to_string(),
                analyzer: "test".to_string(),
                dependencies: BTreeMap::new(),
            },
            fixtures: BTreeMap::new(),
            targets: vec![init_t, handle_t],
        };

        let solver = SymbolicSolver::new(SolverConfig::default());
        solver.solve_document_with_index(&mut doc, &idx);

        let handle_scs = &doc.targets[1].scenarios;
        assert!(!handle_scs.is_empty());
        for sc in handle_scs {
            assert_eq!(sc.concrete_class.as_deref(), Some("ConcreteHandler"));
            assert_eq!(sc.concrete_source_file.as_deref(), Some("src/ConcreteHandler.ts"));
            if sc.name.contains("_after_init") || sc.name.ends_with("_boundary_nominal") {
                assert_eq!(sc.constructor_overrides.get("extra"), Some(&json!(1)));
            }
        }
        // Also ensure post-pass stateful_prop_chain scenario received concrete_class
        assert!(handle_scs
            .iter()
            .any(|s| s.tags.contains(&"stateful_prop_chain".to_string()) && s.concrete_class.as_deref() == Some("ConcreteHandler")));

        // Case B: Abstract PHP class falling back to concrete subclass static factory
        let mut php_idx = ProjectIndex::new();
        php_idx.classes.insert(
            "App\\Math\\ConcreteNum".to_string(),
            ClassIndexEntry {
                name: "App\\Math\\ConcreteNum".to_string(),
                short_name: "ConcreteNum".to_string(),
                source_file: "src/ConcreteNum.php".to_string(),
                implements: vec!["App\\Math\\AbstractNum".to_string()],
                private_constructor: true,
                is_abstract: false,
                constructor_params: vec![],
                static_factories: vec![FactorySignature {
                    name: "of".to_string(),
                    parameters: vec![ParameterDefinition {
                        name: "val".to_string(),
                        param_type: "int".to_string(),
                        constraints: vec![],
                        default_value: None,
                    }],
                }],
                mutators: vec![],
                consumer_methods: vec![],
                method_return_types: BTreeMap::new(),
                prop_methods: vec![],
            },
        );
        php_idx
            .interface_impls
            .insert("AbstractNum".to_string(), vec!["App\\Math\\ConcreteNum".to_string()]);

        let mut abs_method = make_target("App\\Math\\AbstractNum::isPositive", vec![]);
        abs_method.signature.is_abstract = true;
        let php_scs = solver.solve_target_with_index(&abs_method, "src/AbstractNum.php", &php_idx);
        assert_eq!(php_scs[0].concrete_class.as_deref(), Some("App\\Math\\ConcreteNum"));
        assert_eq!(php_scs[0].concrete_source_file, None);
        assert_eq!(
            php_scs[0].factory,
            Some(SetupCall {
                method: "of".to_string(),
                args: vec![json!(1)]
            })
        );
    }

    #[test]
    fn test_stage3_peer_self_typed_dto_and_lifecycle_priority() {
        use crate::ir::FactorySignature;

        // 1. Peer self-typed DTO with static factory preserving currency invariant
        let mut money_target = make_target(
            "App\\Money\\Money::plus",
            vec![ParameterDefinition {
                name: "other".to_string(),
                param_type: "self".to_string(),
                constraints: vec![],
                default_value: None,
            }],
        );
        money_target.signature.private_constructor = true;
        money_target.signature.static_factories = vec![FactorySignature {
            name: "of".to_string(),
            parameters: vec![
                ParameterDefinition {
                    name: "amount".to_string(),
                    param_type: "int".to_string(),
                    constraints: vec![">= 0".to_string()],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "currency".to_string(),
                    param_type: "string".to_string(),
                    constraints: vec!["valid:USD".to_string()],
                    default_value: None,
                },
            ],
        }];

        let solver = SymbolicSolver::new(SolverConfig::default());
        let scs = solver.solve_target_with_index(&money_target, "src/Money.php", &ProjectIndex::new());

        let nominal = scs.iter().find(|s| s.name.ends_with("_boundary_nominal")).unwrap();
        assert_eq!(nominal.inputs["other"]["$type"], "App\\Money\\Money");
        assert_eq!(nominal.inputs["other"]["$factory"], "of");
        assert_eq!(nominal.inputs["other"]["$ctor"], json!([0, "USD"]));

        let peer_alt = scs.iter().find(|s| s.name.ends_with("_peer_alt_other")).unwrap();
        assert_eq!(peer_alt.inputs["other"]["$type"], "App\\Money\\Money");
        assert_eq!(peer_alt.inputs["other"]["$factory"], "of");
        // Currency invariant preserved ("USD"), amount contrasted (2 != 0)
        assert_eq!(peer_alt.inputs["other"]["$ctor"][1], json!("USD"));
        assert_ne!(peer_alt.inputs["other"]["$ctor"][0], json!(0));

        // 2. Lifecycle prioritization in plan_prop_setup_chain
        let available = vec![
            ClassPropMethodEntry {
                method: "configure".to_string(),
                parameters: vec![ParameterDefinition {
                    name: "mode".to_string(),
                    param_type: "string".to_string(),
                    constraints: vec![],
                    default_value: None,
                }],
                reads_props: vec![],
                writes_props: vec!["ready".to_string()],
            },
            ClassPropMethodEntry {
                method: "open".to_string(),
                parameters: vec![],
                reads_props: vec![],
                writes_props: vec!["ready".to_string()],
            },
        ];
        let chain = plan_prop_setup_chain("send", &["ready".to_string()], &available, 4);
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].method, "open");
    }

    #[test]
    fn test_stage4_stage5_stage6_higher_order_callbacks_and_struct_tokens() {
        let solver = SymbolicSolver::new(SolverConfig::default());

        // Stage 4: Middleware creator with structured returned_callable_params
        let mut mw = make_target(
            "corsMiddleware",
            vec![ParameterDefinition {
                name: "origin".to_string(),
                param_type: "string".to_string(),
                constraints: vec![],
                default_value: Some(json!("*")),
            }],
        );
        mw.kind = TargetKind::Function;
        mw.signature.return_type = Some("MiddlewareHandler".to_string());
        mw.signature.returned_callable_params = vec![
            ParameterDefinition {
                name: "ctx".to_string(),
                param_type: "any".to_string(),
                constraints: vec!["prop:req".to_string(), "prop_bool:isAdmin:true".to_string()],
                default_value: None,
            },
            ParameterDefinition {
                name: "next".to_string(),
                param_type: "Next".to_string(),
                constraints: vec![],
                default_value: None,
            },
        ];
        let mw_scs = solver.solve_target_with_index(&mw, "src/cors.ts", &ProjectIndex::new());
        let inv = mw_scs.iter().find(|s| s.name == "corsMiddleware_invoke_returned").unwrap();
        let ret_args = inv.invoke_returned_args.as_ref().unwrap();
        assert_eq!(ret_args.len(), 2);
        assert_eq!(ret_args[0]["isAdmin"], json!(true));
        assert_eq!(ret_args[1], json!({ "$type": "Callback", "returns": null }));

        // Stage 4: alt_ret_args differs even when outer function has no alt_inputs diff
        let mut curried = make_target("makeChecker", vec![]);
        curried.kind = TargetKind::Function;
        curried.signature.returned_callable_params = vec![ParameterDefinition {
            name: "value".to_string(),
            param_type: "string".to_string(),
            constraints: vec![],
            default_value: None,
        }];
        let curried_scs = solver.solve_target_with_index(&curried, "src/check.ts", &ProjectIndex::new());
        assert!(curried_scs.iter().any(|s| s.name == "makeChecker_invoke_returned" && s.invoke_returned_args == Some(vec![json!("test")])));
        assert!(curried_scs.iter().any(|s| s.name == "makeChecker_invoke_returned_alt" && s.invoke_returned_args == Some(vec![json!("")])));

        // Stage 5: Typed callback synthesis via cb_return: and arrow => Promise<...>
        let mut cb_target = make_target(
            "Filter.apply",
            vec![
                ParameterDefinition {
                    name: "pred".to_string(),
                    param_type: "(item: string) => Promise<boolean>".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "mapper".to_string(),
                    param_type: "callable".to_string(),
                    constraints: vec!["cb_return:int".to_string()],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "nested".to_string(),
                    param_type: "(fn: (a: string) => number) => string".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
            ],
        );
        cb_target.kind = TargetKind::Function;
        let cb_scs = solver.solve_target_with_index(&cb_target, "src/filter.ts", &ProjectIndex::new());
        let cb_nom = cb_scs.iter().find(|s| s.name.ends_with("_boundary_nominal")).unwrap();
        assert_eq!(cb_nom.inputs["pred"], json!({ "$type": "Callback", "returns": true }));
        assert_eq!(cb_nom.inputs["mapper"], json!({ "$type": "Callback", "returns": 1 }));
        assert_eq!(cb_nom.inputs["nested"], json!({ "$type": "Callback", "returns": "test" }));
        assert!(cb_scs.iter().any(|s| s.name == "Filter_apply_cb_alt_pred" && s.inputs["pred"]["returns"] == json!(false)));
        assert!(cb_scs.iter().any(|s| s.name == "Filter_apply_cb_alt_mapper" && s.inputs["mapper"]["returns"] == json!(0)));
        assert!(cb_scs.iter().any(|s| s.name == "Filter_apply_cb_alt_nested" && s.inputs["nested"]["returns"] == json!("")));

        // Stage 6: Structural string token samples (`struct_sample:`)
        let mut tok_target = make_target(
            "parseHeader",
            vec![ParameterDefinition {
                name: "header".to_string(),
                param_type: "string".to_string(),
                constraints: vec![
                    "struct_sample:foo=bar;baz=1".to_string(),
                    "struct_sample:a:b".to_string(),
                ],
                default_value: None,
            }],
        );
        tok_target.kind = TargetKind::Function;
        let tok_scs = solver.solve_target_with_index(&tok_target, "src/parse.ts", &ProjectIndex::new());
        assert_eq!(tok_scs[0].inputs["header"], json!("foo=bar;baz=1"));
        assert!(tok_scs.iter().any(|s| s.name == "parseHeader_struct_header_1" && s.inputs["header"] == json!("a:b") && s.tags.contains(&"struct_token".to_string())));

        // Stage 7: Branch-polarity synthesis (non-literal unions, isolated bools, optionals, options-object empty/populated/bool-flip, guards, NaN/Date, ctor string/array/nullable)
        let mut pol_target = make_target(
            "Formatter.format",
            vec![
                ParameterDefinition {
                    name: "input".to_string(),
                    param_type: "string | number[]".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "strict".to_string(),
                    param_type: "boolean".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "opts".to_string(),
                    param_type: "FormatOptions | undefined".to_string(),
                    constraints: vec!["prop:locale".to_string(), "prop_bool:upper:true".to_string(), "prop_nullish:sep".to_string()],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "when".to_string(),
                    param_type: "Date | number".to_string(),
                    constraints: vec!["check_nan".to_string()],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "extra".to_string(),
                    param_type: "unknown".to_string(),
                    constraints: vec!["type_guard:function".to_string()],
                    default_value: None,
                },
            ],
        );
        pol_target.kind = TargetKind::Method;
        pol_target.signature.constructor_args = vec![
            ParameterDefinition {
                name: "prefix".to_string(),
                param_type: "string".to_string(),
                constraints: vec![],
                default_value: None,
            },
            ParameterDefinition {
                name: "tags".to_string(),
                param_type: "string[]".to_string(),
                constraints: vec![],
                default_value: None,
            },
        ];
        let pol_scs = solver.solve_target_with_index(&pol_target, "src/format.ts", &ProjectIndex::new());
        assert!(pol_scs.iter().any(|s| s.name == "Formatter_format_union_input_2" && s.inputs["input"] == json!([0])));
        assert!(pol_scs.iter().any(|s| s.name == "Formatter_format_bool_strict_false" && s.inputs["strict"] == json!(false)));
        assert!(pol_scs.iter().any(|s| s.name == "Formatter_format_opts_opts_empty" && s.inputs["opts"] == json!({})));
        assert!(pol_scs.iter().any(|s| {
            (s.name == "Formatter_format_with_props" || s.name == "Formatter_format_opts_opts_populated")
                && s.inputs["opts"]["locale"] == json!("test")
                && s.inputs["opts"]["sep"] == json!("test")
        }));
        assert!(pol_scs.iter().any(|s| s.name == "Formatter_format_opts_opts_upper_false" && s.inputs["opts"]["upper"] == json!(false)));
        assert!(pol_scs.iter().any(|s| s.name == "Formatter_format_nan_when" && s.inputs["when"] == json!({ "$type": "Number", "value": "NaN" })));
        assert!(pol_scs.iter().any(|s| s.name == "Formatter_format_invalid_date_when" && s.inputs["when"] == json!({ "$type": "Date", "value": "NaN" })));
        assert!(pol_scs.iter().any(|s| s.name == "Formatter_format_guard_extra_function_match" && s.inputs["extra"]["$type"] == json!("Callback")));
        assert!(pol_scs.iter().any(|s| s.name == "Formatter_format_ctor_prefix_words" && s.constructor_overrides.get("prefix") == Some(&json!("foo bar"))));
        assert!(pol_scs.iter().any(|s| s.name == "Formatter_format_ctor_tags_populated_arr" && s.constructor_overrides.get("tags") == Some(&json!(["test"]))));

        // Untyped default parameter (`inc: any = 0`) must synthesize contrasting scalar (1), never `{}` or `null`
        let mut def_target = make_target(
            "UuidRegistry.get",
            vec![
                ParameterDefinition {
                    name: "str".to_string(),
                    param_type: "string".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "inc".to_string(),
                    param_type: "any".to_string(),
                    constraints: vec![],
                    default_value: Some(json!(0)),
                },
            ],
        );
        def_target.kind = TargetKind::Function;
        let def_scs = solver.solve_target_with_index(&def_target, "src/reg.ts", &ProjectIndex::new());
        assert!(def_scs.iter().any(|s| s.name == "UuidRegistry_get_opt_inc_present" && s.inputs["inc"] == json!(1)));
        assert!(!def_scs.iter().any(|s| s.name == "UuidRegistry_get_opt_inc_null"));

        // Pass 4 preserves $type: "AutoMock" with "props" when baseline input is an AutoMock in JS/TS mode
        let mut sse_target = make_target(
            "RouterResponseController.sse",
            vec![
                ParameterDefinition {
                    name: "response".to_string(),
                    param_type: "TResponse".to_string(),
                    constraints: vec!["prop:statusCode".to_string(), "prop_bool:writableEnded:true".to_string()],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "plainOpts".to_string(),
                    param_type: "SseOptions".to_string(),
                    constraints: vec!["prop:maxPendingDataLength".to_string()],
                    default_value: None,
                },
            ],
        );
        sse_target.kind = TargetKind::Method;
        let sse_scs = solver.solve_target_with_index(&sse_target, "src/sse.ts", &ProjectIndex::new());
        let sse_pop = sse_scs.iter().find(|s| s.name == "RouterResponseController_sse_opts_response_populated").unwrap();
        assert_eq!(sse_pop.inputs["response"]["$type"], json!("AutoMock"));
        assert_eq!(sse_pop.inputs["response"]["class"], json!("TResponse"));
        assert_eq!(sse_pop.inputs["response"]["props"]["writableEnded"], json!(true));
        let sse_empty = sse_scs.iter().find(|s| s.name == "RouterResponseController_sse_opts_response_empty").unwrap();
        assert_eq!(sse_empty.inputs["response"]["$type"], json!("AutoMock"));
        assert_eq!(sse_empty.inputs["response"]["props"]["writableEnded"], json!({ "$type": "Undefined" }));
        let sse_false = sse_scs.iter().find(|s| s.name == "RouterResponseController_sse_opts_response_writableEnded_false").unwrap();
        assert_eq!(sse_false.inputs["response"]["$type"], json!("AutoMock"));
        assert_eq!(sse_false.inputs["response"]["props"]["writableEnded"], json!(false));
        let sse_plain_opts = sse_scs.iter().find(|s| s.name == "RouterResponseController_sse_opts_plainOpts_empty").unwrap();
        assert_eq!(sse_plain_opts.inputs["plainOpts"], json!({}));

        // Strictly non-nullable typed PHP parameters with defaults must NOT emit `null` in Pass 3 or 1d-ctor
        let mut php_non_null = make_target(
            "Symfony\\Component\\HttpFoundation\\Request::create",
            vec![
                ParameterDefinition {
                    name: "str".to_string(),
                    param_type: "string".to_string(),
                    constraints: vec!["nullable_guard".to_string()],
                    default_value: Some(json!("")),
                },
                ParameterDefinition {
                    name: "length".to_string(),
                    param_type: "int".to_string(),
                    constraints: vec![],
                    default_value: Some(json!(16)),
                },
                ParameterDefinition {
                    name: "optLabel".to_string(),
                    param_type: "?string".to_string(),
                    constraints: vec![],
                    default_value: Some(Value::Null),
                },
            ],
        );
        php_non_null.kind = TargetKind::Method;
        php_non_null.signature.constructor_args = vec![
            ParameterDefinition {
                name: "query".to_string(),
                param_type: "array".to_string(),
                constraints: vec!["nullable_guard".to_string()],
                default_value: Some(json!([])),
            },
            ParameterDefinition {
                name: "extra".to_string(),
                param_type: "mixed".to_string(),
                constraints: vec![],
                default_value: Some(Value::Null),
            },
        ];
        let php_scs = solver.solve_target_with_index(&php_non_null, "src/Request.php", &ProjectIndex::new());
        assert!(!php_scs.iter().any(|s| s.name == "Symfony_Component_HttpFoundation_Request_create_opt_str_null"));
        assert!(!php_scs.iter().any(|s| s.name == "Symfony_Component_HttpFoundation_Request_create_opt_length_null"));
        assert!(!php_scs.iter().any(|s| s.name == "Symfony_Component_HttpFoundation_Request_create_ctor_query_null"));
        assert!(php_scs.iter().any(|s| s.name == "Symfony_Component_HttpFoundation_Request_create_opt_optLabel_present"));
        assert!(php_scs.iter().any(|s| s.name == "Symfony_Component_HttpFoundation_Request_create_ctor_extra_present"));
        assert!(php_scs.iter().any(|s| s.name == "Symfony_Component_HttpFoundation_Request_create_ctor_extra_null"));

        // Untyped JS param with type_guard:number must synthesize numeric nominal instead of {},
        // URI param must synthesize https://example.com, and union prefers primitive over unindexed global
        let lux_target = make_target(
            "DateTime.fromMillis",
            vec![
                ParameterDefinition {
                    name: "milliseconds".to_string(),
                    param_type: "any".to_string(),
                    constraints: vec!["type_guard:number".to_string()],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "baseUri".to_string(),
                    param_type: "Request | string | URL".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
            ],
        );
        let lux_scs = solver.solve_target_with_index(&lux_target, "src/datetime.js", &ProjectIndex::new());
        let lux_nom = lux_scs.iter().find(|s| s.name.ends_with("_boundary_nominal")).unwrap();
        assert_eq!(lux_nom.inputs["milliseconds"], json!(1));
        assert_eq!(lux_nom.inputs["baseUri"], json!("https://example.com"));
        let lux_alt = lux_scs.iter().find(|s| s.name.ends_with("_boundary_alt")).unwrap();
        assert_eq!(lux_alt.inputs["milliseconds"], json!(0));
        assert_eq!(lux_alt.inputs["baseUri"], json!("http://localhost:8080/test"));

        // LanguageProfile-gated synthesis for custom non-JS/non-PHP languages (e.g. python)
        let py_prof = LanguageProfile::from_lang_name("python");
        let py_bytes = synthesize_value_for_type("any", "getRandom", &ProjectIndex::new(), "src/rng.py", false, &py_prof, 0, 3);
        assert!(py_bytes["returns"].is_array(), "non-JS getRandom must emit plain array, got: {:?}", py_bytes);
        assert_eq!(generate_negative_sample("number", ">= 0", &py_prof).unwrap().1, "Error");
        assert!(is_reader_method("__str__", &py_prof));
        assert!(!is_reader_method("__tostring", &py_prof));
        assert_eq!(infer_metadata_value("guards", &py_prof), json!({ "key": "guards" }));

        let py_cond_params = vec![
            ParameterDefinition { name: "amount".to_string(), param_type: "int".to_string(), constraints: vec![], default_value: None },
            ParameterDefinition { name: "tag".to_string(), param_type: "string".to_string(), constraints: vec![], default_value: None },
        ];
        let py_assigns = solve_condition_for_params("amount > 10 and tag is not None", &py_cond_params, true).unwrap();
        assert!(py_assigns.iter().any(|(k, v)| k == "amount" && v == &json!(11)));
        assert!(py_assigns.iter().any(|(k, v)| k == "tag" && v == &json!("test")));
    }

    #[test]
    fn test_solver_seeds_bootstrap_env_vars_constants_and_branch_variants() {
        let solver = SymbolicSolver::new(SolverConfig::default());
        let mut idx = ProjectIndex::new();
        idx.env_defaults.insert("FLAG".to_string(), "false".to_string());
        idx.constant_defaults.insert(
            "DB_SETTINGS".to_string(),
            json!({"host": "localhost", "user": "dbuser"}),
        );
        let mut target = make_target("App.check", vec![]);
        target.required_env_vars = vec!["FLAG".to_string(), "FLAG=true".to_string()];
        target.required_constants = vec!["DB_SETTINGS".to_string(), "PORTAL".to_string(), "PORTAL=FA".to_string()];
        let scs = solver.solve_target_with_index(&target, "src/app.ts", &idx);
        let nom = scs.iter().find(|s| s.name.ends_with("_boundary_nominal")).unwrap();
        assert_eq!(nom.seams.env_vars.get("FLAG").map(|s| s.as_str()), Some("false"));
        assert_eq!(
            nom.seams.constants.get("DB_SETTINGS"),
            Some(&json!({"host": "localhost", "user": "dbuser"}))
        );
        let env_var = scs.iter().find(|s| s.name.contains("_seam_env_FLAG_true")).unwrap();
        assert_eq!(env_var.seams.env_vars.get("FLAG").map(|s| s.as_str()), Some("true"));
        let const_var = scs.iter().find(|s| s.name.contains("_seam_const_PORTAL_FA")).unwrap();
        assert_eq!(const_var.seams.constants.get("PORTAL"), Some(&json!("FA")));

        // PHP targets inherit ancestor class_constants + merge project bootstrap constant_defaults
        idx.class_extends.insert("app\\models\\Child".to_string(), "app\\models\\ParentBase".to_string());
        idx.class_constants.insert("app\\models\\ParentBase".to_string(), vec!["DWH_PROJECT_ID".to_string()]);
        idx.constant_defaults.insert("ROOT".to_string(), json!("/tmp/app/"));
        let php_target = make_target("app\\models\\Child::query", vec![]);
        let php_scs = solver.solve_target_with_index(&php_target, "app/models/Child.php", &idx);
        let php_nom = php_scs.iter().find(|s| s.name.ends_with("_boundary_nominal")).unwrap();
        assert_eq!(php_nom.seams.constants.get("ROOT"), Some(&json!("/tmp/app/")));
        assert!(php_nom.seams.constants.contains_key("DWH_PROJECT_ID"), "{:?}", php_nom.seams.constants);
    }

    #[test]
    fn test_solver_smoke_profile_and_configurable_max_scenarios() {
        let mut target = make_target(
            "Billing::charge",
            vec![
                ParameterDefinition {
                    name: "amount".to_string(),
                    param_type: "int".to_string(),
                    constraints: vec!["> 0".to_string()],
                    default_value: None,
                },
                ParameterDefinition {
                    name: "flag".to_string(),
                    param_type: "bool".to_string(),
                    constraints: vec![],
                    default_value: None,
                },
            ],
        );
        target.signature.constructor_args = vec![ParameterDefinition {
            name: "gateway".to_string(),
            param_type: "Gateway".to_string(),
            constraints: vec![],
            default_value: None,
        }];
        target.detected_side_effects = vec![DetectedSideEffect {
            effect_type: "interface_call".to_string(),
            target: "gateway.charge".to_string(),
            mockable: true,
        }];

        let smoke_solver = SymbolicSolver::new(SolverConfig {
            max_scenarios_per_target: 3,
            profile: SolverProfile::Smoke,
            ..Default::default()
        });
        let smoke_scs = smoke_solver.solve_target_with_index(&target, "src/Billing.php", &ProjectIndex::default());
        assert!(smoke_scs.len() <= 3, "Smoke profile should be <= 3 scenarios, got {}", smoke_scs.len());
        assert!(smoke_scs.iter().any(|s| s.name.ends_with("_boundary_nominal")));
        assert!(
            smoke_scs.iter().any(|s| s.tags.iter().any(|t| t == "negative")),
            "Smoke profile should include a negative/guard scenario: {:?}",
            smoke_scs.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
        assert!(
            smoke_scs.iter().any(|s| s.name.ends_with("_with_mocked_dep")),
            "Smoke profile should include a mocked dependency scenario: {:?}",
            smoke_scs.iter().map(|s| &s.name).collect::<Vec<_>>()
        );

        let capped_solver = SymbolicSolver::new(SolverConfig {
            max_scenarios_per_target: 2,
            profile: SolverProfile::Standard,
            ..Default::default()
        });
        let capped_scs = capped_solver.solve_target_with_index(&target, "src/Billing.php", &ProjectIndex::default());
        assert_eq!(capped_scs.len(), 2);
    }

    #[test]
    fn test_http_call_seeds_http_responses_across_scenarios_and_error_variant() {
        let mut target = make_target(
            "httpGet",
            vec![ParameterDefinition {
                name: "url".to_string(),
                param_type: "string".to_string(),
                constraints: vec!["non-empty".to_string()],
                default_value: None,
            }],
        );
        target.kind = TargetKind::Function;
        target.signature.return_type = Some("Promise<any>".to_string());
        target.has_catch_block = true;
        target.detected_side_effects = vec![DetectedSideEffect {
            effect_type: "http_call".to_string(),
            target: "fetch".to_string(),
            mockable: true,
        }];
        let scs = SymbolicSolver::new(SolverConfig::default()).solve_target_with_index(
            &target,
            "src/httpGet.ts",
            &ProjectIndex::default(),
        );
        let nominal = scs.iter().find(|s| s.name == "httpGet_boundary_nominal").unwrap();
        assert!(!nominal.seams.http_responses.is_empty());
        assert_eq!(nominal.seams.http_responses["default"]["status"], json!(200));
        let err_sc = scs.iter().find(|s| s.name == "httpGet_with_seams_http_error").unwrap();
        assert_eq!(err_sc.seams.http_responses["default"]["status"], json!(500));
    }

    fn register_class(
        idx: &mut ProjectIndex,
        name: &str,
        ctor_params: Vec<(&str, &str)>,
        mutators: Vec<(&str, Vec<(&str, &str)>)>,
    ) {
        idx.classes.insert(
            name.to_string(),
            ClassIndexEntry {
                name: name.to_string(),
                short_name: name.to_string(),
                source_file: "src/domain.ts".to_string(),
                constructor_params: ctor_params
                    .into_iter()
                    .map(|(p_name, p_type)| ParameterDefinition {
                        name: p_name.to_string(),
                        param_type: p_type.to_string(),
                        constraints: vec![],
                        default_value: None,
                    })
                    .collect(),
                mutators: mutators
                    .into_iter()
                    .map(|(m_name, params)| {
                        (
                            m_name.to_string(),
                            params
                                .into_iter()
                                .map(|(p_name, p_type)| ParameterDefinition {
                                    name: p_name.to_string(),
                                    param_type: p_type.to_string(),
                                    constraints: vec![],
                                    default_value: None,
                                })
                                .collect(),
                        )
                    })
                    .collect(),
                ..Default::default()
            },
        );
        idx.short_name_map.insert(name.to_string(), name.to_string());
    }

    #[test]
    fn test_solver_cycle_detection_and_sibling_reuse() {
        let mut idx = ProjectIndex::new();
        register_class(&mut idx, "Node", vec![("left", "Node"), ("right", "Node")], vec![]);
        register_class(&mut idx, "Parent", vec![("child", "Child")], vec![]);
        register_class(&mut idx, "Child", vec![("parent", "Parent")], vec![]);
        register_class(&mut idx, "Money", vec![("amount", "int")], vec![]);
        register_class(&mut idx, "Pair", vec![("a", "Money"), ("b", "Money")], vec![]);
        register_class(
            &mut idx,
            "Group",
            vec![("prefix", "string")],
            vec![("addGroup", vec![("group", "Group")])],
        );

        let profile = LanguageProfile::infer("src/domain.ts", "fn");

        let node_val = synthesize_value_for_type("Node", "node", &idx, "src/domain.ts", false, &profile, 0, 12);
        assert_eq!(node_val["$type"], "Node");
        assert_eq!(node_val["$ctor"], json!([null, null]));

        let parent_val = synthesize_value_for_type("Parent", "p", &idx, "src/domain.ts", false, &profile, 0, 12);
        assert_eq!(parent_val["$type"], "Parent");
        assert_eq!(parent_val["$ctor"][0]["$type"], "Child");
        assert_eq!(parent_val["$ctor"][0]["$ctor"], json!([null]));

        let pair_val = synthesize_value_for_type("Pair", "pair", &idx, "src/domain.ts", false, &profile, 0, 4);
        assert_eq!(pair_val["$type"], "Pair");
        assert_eq!(pair_val["$ctor"][0]["$type"], "Money");
        assert_eq!(pair_val["$ctor"][0]["$ctor"], json!([1]));
        assert_eq!(pair_val["$ctor"][1]["$type"], "Money");
        assert_eq!(pair_val["$ctor"][1]["$ctor"], json!([1]));

        let group_val = synthesize_value_for_type("Group", "group", &idx, "src/domain.ts", true, &profile, 0, 4);
        assert_eq!(group_val["$type"], "Group");
        let setup_calls = group_val["$setup_calls"].as_array().expect("expected $setup_calls");
        assert_eq!(setup_calls[0]["method"], "addGroup");
        assert_eq!(setup_calls[0]["args"][0]["$type"], "Group");
        assert_eq!(setup_calls[0]["args"][0]["$ctor"], json!(["/test"]));
    }

    #[test]
    fn test_solver_max_depth_bounds_and_deep_oo_chain() {
        let mut idx = ProjectIndex::new();
        for i in 1..18 {
            let cls = format!("L{}", i);
            let next = format!("L{}", i + 1);
            register_class(&mut idx, &cls, vec![("next", &next)], vec![]);
        }
        register_class(&mut idx, "L18", vec![("val", "int")], vec![]);

        let target = make_target(
            "ChainService.run",
            vec![ParameterDefinition {
                name: "head".to_string(),
                param_type: "L1".to_string(),
                constraints: vec![],
                default_value: None,
            }],
        );

        let depth_of = |v: &Value| -> usize {
            let mut cur = v;
            let mut count = 0;
            while cur.is_object() && cur.get("$type").is_some() {
                count += 1;
                if let Some(next) = cur.get("$ctor").and_then(|c| c.get(0)) {
                    cur = next;
                } else {
                    break;
                }
            }
            count
        };

        // Default config uses max_depth = 4 (L1 -> L2 -> L3 -> L4 -> null)
        let default_solver = SymbolicSolver::new(SolverConfig::default());
        assert_eq!(default_solver.config.max_depth, 4);
        let default_scs = default_solver.solve_target_with_index(&target, "src/domain.ts", &idx);
        let default_nom = default_scs.iter().find(|s| s.name.ends_with("_boundary_nominal")).unwrap();
        assert_eq!(depth_of(&default_nom.inputs["head"]), 4);

        // Raised max_depth = 8 reaches beyond the old clamp of 4
        let deep_solver = SymbolicSolver::new(SolverConfig {
            max_depth: 8,
            ..Default::default()
        });
        let deep_scs = deep_solver.solve_target_with_index(&target, "src/domain.ts", &idx);
        let deep_nom = deep_scs.iter().find(|s| s.name.ends_with("_boundary_nominal")).unwrap();
        assert_eq!(depth_of(&deep_nom.inputs["head"]), 8);

        // max_depth = 0 is floored to 1 so top-level objects still synthesize
        let zero_solver = SymbolicSolver::new(SolverConfig {
            max_depth: 0,
            ..Default::default()
        });
        let zero_scs = zero_solver.solve_target_with_index(&target, "src/domain.ts", &idx);
        let zero_nom = zero_scs.iter().find(|s| s.name.ends_with("_boundary_nominal")).unwrap();
        assert_eq!(depth_of(&zero_nom.inputs["head"]), 1);
        assert_eq!(zero_nom.inputs["head"]["$type"], "L1");
        assert_eq!(zero_nom.inputs["head"]["$ctor"], json!([null]));

        // Excessive max_depth = 100 is clamped to MAX_MAX_DEPTH (16)
        let capped_solver = SymbolicSolver::new(SolverConfig {
            max_depth: 100,
            ..Default::default()
        });
        let capped_scs = capped_solver.solve_target_with_index(&target, "src/domain.ts", &idx);
        let capped_nom = capped_scs.iter().find(|s| s.name.ends_with("_boundary_nominal")).unwrap();
        assert_eq!(depth_of(&capped_nom.inputs["head"]), 16);
    }
}

fn default_env_dummy_for_key(key: &str) -> String {
    let up = key.to_ascii_uppercase();
    if up.contains("URL") || up.contains("HOST") || up.contains("ENDPOINT") {
        "https://example.com".to_string()
    } else if up.ends_with("PORT") {
        "3000".to_string()
    } else if up.contains("ENABLED") || up.contains("DEBUG") {
        "false".to_string()
    } else if up.contains("PATH") || up.contains("DIR") || up.contains("ROOT") {
        "/tmp".to_string()
    } else {
        "clinch".to_string()
    }
}

fn default_const_dummy_for_name(name: &str) -> Value {
    let up = name.to_ascii_uppercase();
    if up.ends_with("DB_SETTINGS") {
        serde_json::json!({
            "host": "localhost",
            "user": "clinch",
            "password": "clinch",
            "dbname": "clinch"
        })
    } else if up == "APP_START" {
        serde_json::json!(1700000000.0)
    } else if up == "VIEW_NAMESPACE" {
        serde_json::json!("app\\views\\")
    } else if up.contains("SETTINGS")
        || up.contains("MODELS")
        || up.contains("CONFIG")
        || up.ends_with("_IPS")
        || up.contains("CATEGORIES")
        || up.contains("LIST")
    {
        serde_json::json!([])
    } else if up.contains("URL") || up.contains("HOST") || up.contains("ENDPOINT") {
        serde_json::json!("https://example.com")
    } else if up.contains("ROOT") || up.contains("PATH") || up.contains("DIR") || up.contains("FOLDER") {
        serde_json::json!("/tmp/")
    } else if up.contains("COLOR") {
        serde_json::json!("#0065ad")
    } else {
        serde_json::json!("clinch")
    }
}
