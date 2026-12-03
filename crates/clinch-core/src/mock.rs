use std::collections::{BTreeMap, HashSet};
use crate::ir::{FixtureDefinition, MockReferenceOrInline, ScenarioDocument};

pub struct FixtureDeduplicator;

impl FixtureDeduplicator {
    /// Extracts duplicated or inline fixtures into document.fixtures and points scenarios to them via $ref
    pub fn deduplicate(doc: &mut ScenarioDocument) {
        let mut key_counter = 1;
        let mut fixture_map: BTreeMap<String, FixtureDefinition> = doc.fixtures.clone();

        for target in &mut doc.targets {
            for scenario in &mut target.scenarios {
                for mock in &mut scenario.mocks {
                    if let MockReferenceOrInline::Inline(inline_fixture) = mock {
                        // Check if an identical fixture already exists in fixture_map
                        let existing_key = fixture_map.iter().find_map(|(k, v)| {
                            if v == inline_fixture {
                                Some(k.clone())
                            } else {
                                None
                            }
                        });

                        let key = match existing_key {
                            Some(k) => k,
                            None => {
                                let sanitized_target = inline_fixture
                                    .target
                                    .replace('.', "_")
                                    .replace("::", "_")
                                    .replace('\\', "_")
                                    .to_lowercase();
                                let mut candidate = format!("mock_{}", sanitized_target);
                                while fixture_map.contains_key(&candidate) {
                                    candidate = format!("mock_{}_{}", sanitized_target, key_counter);
                                    key_counter += 1;
                                }
                                fixture_map.insert(candidate.clone(), inline_fixture.clone());
                                candidate
                            }
                        };

                        *mock = MockReferenceOrInline::Reference {
                            reference: format!("#/fixtures/{}", key),
                        };
                    }
                }
            }
        }

        doc.fixtures = fixture_map;
    }

    /// Removes fixtures in `doc.fixtures` that are not referenced by any remaining scenario mock.
    /// Returns the number of pruned fixtures.
    pub fn prune_unused(doc: &mut ScenarioDocument) -> usize {
        if doc.fixtures.is_empty() {
            return 0;
        }
        let mut used_keys: HashSet<String> = HashSet::new();
        for target in &doc.targets {
            for scenario in &target.scenarios {
                for mock in &scenario.mocks {
                    if let MockReferenceOrInline::Reference { reference } = mock {
                        if let Some(key) = reference.strip_prefix("#/fixtures/") {
                            used_keys.insert(key.to_string());
                        }
                    }
                }
            }
        }
        let before = doc.fixtures.len();
        doc.fixtures.retain(|k, _| used_keys.contains(k));
        before - doc.fixtures.len()
    }

    /// Resolves a $ref pointer to its concrete FixtureDefinition
    pub fn resolve_ref<'a>(doc: &'a ScenarioDocument, ref_str: &str) -> Option<&'a FixtureDefinition> {
        let prefix = "#/fixtures/";
        if let Some(key) = ref_str.strip_prefix(prefix) {
            doc.fixtures.get(key)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{
        ExpectedOutcome, OutcomeKind, ScenarioDefinition, ScenarioMode, SignatureDefinition,
        SourceMetadata, TargetDefinition, TargetKind,
    };

    #[test]
    fn test_prune_unused_removes_dead_fixtures_only() {
        let mut doc = ScenarioDocument {
            source: SourceMetadata {
                file: "src/Service.ts".to_string(),
                ..Default::default()
            },
            fixtures: BTreeMap::from([
                (
                    "mock_live".to_string(),
                    FixtureDefinition {
                        target: "repo.find".to_string(),
                        when_args: vec![],
                        returns: vec![],
                        mutate_args: BTreeMap::new(),
                        expect_calls: None,
                    },
                ),
                (
                    "mock_dead".to_string(),
                    FixtureDefinition {
                        target: "repo.delete".to_string(),
                        when_args: vec![],
                        returns: vec![],
                        mutate_args: BTreeMap::new(),
                        expect_calls: None,
                    },
                ),
            ]),
            targets: vec![TargetDefinition {
                id: "Service.run".to_string(),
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
                line_range: None,
                required_env_vars: vec![],
                required_constants: vec![],
                process_isolation: false,
                scenarios: vec![ScenarioDefinition {
                    name: "kept".to_string(),
                    mode: ScenarioMode::SymbolicContract,
                    locked: false,
                    stale: false,
                    skipped: false,
                    skip_reason: None,
                    tags: vec![],
                    mocks: vec![MockReferenceOrInline::Reference {
                        reference: "#/fixtures/mock_live".to_string(),
                    }],
                    setup_calls: vec![],
                    post_calls: vec![],
                    invoke_returned_args: None,
                    factory: None,
                    concrete_class: None,
                    concrete_source_file: None,
                    constructor_overrides: BTreeMap::new(),
                    metadata_seeds: vec![],
                    seams: Default::default(),
                    inputs: serde_json::json!({}),
                    expected: ExpectedOutcome {
                        outcome: OutcomeKind::Return,
                        expected_type: None,
                        value: None,
                        exception_type: None,
                        message_contains: None,
                        expected_events: vec![],
                    },
                }],
            }],
            ..Default::default()
        };

        let removed = FixtureDeduplicator::prune_unused(&mut doc);
        assert_eq!(removed, 1);
        assert!(doc.fixtures.contains_key("mock_live"));
        assert!(!doc.fixtures.contains_key("mock_dead"));
    }
}
