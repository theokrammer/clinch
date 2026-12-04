---
trigger: model_decision
description: "Apply when editing crates/clinch-cli (lib.rs, config.rs, minimizer.rs, coverage_feedback.rs, external_extractor.rs). Don't use for ephemeral test runner configs in test_runner.rs."
---

# CLI Pipeline & Configuration Invariants

- **Pass 1 Indexing**: Scan all in-scope files and call `ProjectIndex::index_source_metadata` on *every* source file (including interface-only and constants-only files) and `ProjectIndex::index_document` on extracted `ScenarioDocument`s before Pass 2 solving (`SymbolicSolver::solve_document_with_index`).
- **Public CLI Wrapper**: Keep `clinch_cli::handle_generate(dir, force, force_all, record, non_interactive)` intact for `crates/clinch-cli/tests/pipeline_test.rs`; delegate to `handle_generate_with_options`.
- **Config Fallback Without `clinch.toml`**: `ClinchConfig::load_from_dir` returns `ClinchConfig::default()` when `clinch.toml` is missing without auto-detecting test frameworks or source roots. Commands meant to work without prior `clinch init` (such as `clinch test`) must run `LanguageDriver::configure_init` in-memory for detected ecosystems.
- **Built-in vs. External Extractors**: `ClinchConfig::default()` uses `builtin:mago` (`fallback_extractor = None`) and `builtin:oxc`; external RPC activates only on `rpc:`/`external:`, whereas any `Some(...)` `fallback_extractor` attempts RPC spawns on `@template`/`@psalm-`/empty targets.
- **Multi-Project Jest Configs (`projects: [...]`)**: `handle_record_execution_with_options` and `coverage_feedback.rs` call `jest_config_has_projects()` to omit `--testMatch` so `dom-tests` and `node-tests` do not run simultaneously and clobber `*.clinch.staging.json`.
