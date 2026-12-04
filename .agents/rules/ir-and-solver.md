---
trigger: model_decision
description: "Apply when editing Scenario IR (ir.rs), JSON Schema, conformance specs/tests, or SymbolicSolver (solver.rs). Don't use for CLI flags or runtime hydrators."
---

# Scenario IR & Symbolic Solver Invariants

## Backwards-Compatible IR

- All new fields in `crates/clinch-core/src/ir.rs` must use `#[serde(default, skip_serializing_if = ...)]`.
- When adding struct fields to `ScenarioDefinition`, `SignatureDefinition`, or `TargetDefinition`, update `crates/clinch-core/src/bin/gen_conformance.rs` and `crates/clinch-core/tests/conformance_test.rs`.

## Symbolic Solver

- In `synthesize_value_for_type_inner`, resolve primitives (`string`, `int`, `float`, `bool`), literal unions, enums, and discriminated unions *before* checking `depth >= max_depth` (`DEFAULT_MAX_DEPTH = 4`, clamped `1..=16`, with active-path cycle detection allowing sibling reuse; `max_loop_unroll` defaults to `2`, clamped `0..=3`), and check array/collection types (`callable[]`) *before* `Callback`.
- Propagate default `http_responses` (`status: 200`) across all scenarios of mockable `http_call` targets (plus `_with_seams_http_error` at `500`) to avoid live network calls and cross-realm Jest VM `undici` errors.
