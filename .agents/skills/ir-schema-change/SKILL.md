---
name: ir-schema-change
description: "Checklist for adding or modifying fields in Scenario IR v1.0, JSON Schema, and conformance fixtures. Don't use for non-IR Rust edits."
---

# Scenario IR v1.0 & Schema Change Checklist

Follow these steps in order when adding or modifying Scenario IR fields:

1. Add new fields in `crates/clinch-core/src/ir.rs` with `#[serde(default, skip_serializing_if = ...)]` to preserve backwards compatibility.
2. Update `schema/scenario.v1.schema.json`.
3. When adding struct fields to `ScenarioDefinition`, `SignatureDefinition`, or `TargetDefinition`, update `crates/clinch-core/src/bin/gen_conformance.rs` and `crates/clinch-core/tests/conformance_test.rs`.
4. Run `cargo test --workspace` to verify all 42 Draft 2020-12 conformance fixtures (`conformance/core/01..32` and `conformance/profiles/`).
