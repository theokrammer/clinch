# Clinch Architecture Overview

## Repository Map

| Path | Purpose |
| --- | --- |
| `crates/clinch-core/src/ir.rs` | Scenario IR v1.0 (`ScenarioDocument`, `TargetDefinition`, `ScenarioDefinition`, `SetupCall`, `FactorySignature`, `MetadataSeed`, `SeamConfig`) |
| `crates/clinch-core/src/language.rs` | Per-language solver profile (`LanguageProfile`, `LangId`, `EnumStyle`) |
| `crates/clinch-core/src/project_index.rs` | Cross-file `ProjectIndex` (classes, enums, literal unions, `implements`, `static_factories`, `mutators`, interface return types, scoped lookup tables, string constants) |
| `crates/clinch-core/src/solver.rs` | `SymbolicSolver`: boundary, interval/cmp, regex/counter-example, enum, loop-unroll, relational/MC-DC, static factory, higher-order, sequential/null/exception mock, metadata-seed, seam, event, stateful property-flow, and producer-chain synthesis |
| `crates/clinch-core/src/merger.rs` & `mock.rs` | `ScenarioMerger` (`locked: true` preservation, `stale: true` drift) & `FixtureDeduplicator` |
| `crates/clinch-core/src/cache.rs` | AST hashes (`sha256:` / `contract_sha256:`) and Tarjan SCC `DependencyGraph` invalidation |
| `crates/clinch-core/src/scaffolder.rs` | `EntrypointScaffolder`: emits PHPUnit (`#[DataProvider]`), Vitest/Jest (`it.each`), `node --test`, and offline vendored (`tests/_clinch/`) bridges |
| `crates/clinch-core/src/testsuite_generator.rs` | `TestSuiteGenerator`: emits standalone native test suites (PHPUnit, PHPUnit legacy, Vitest, Jest TS/JS, `node --test`) directly from IR scenarios |
| `crates/clinch-proto/src/lib.rs` | JSON-RPC 2.0 protocol types (`ping`, `extract_file`, `IndexedMetadata`) for external extractor workers |
| `crates/clinch-sandbox/` | `SandboxRunner` (tempdir/proxy-env isolation + timeouts; Linux isolation hook currently a warning stub) and `StagingManager` (`*.clinch.staging.json`) |
| `crates/clinch-php-extractor/src/` | Built-in Mago PHP extractor (`lib.rs`, `mago_parse.rs`, `ast_extract.rs`, `constraints.rs`, `metadata.rs`, `analyzer.rs`, `inline_branches.rs`): `mago-syntax` + `mago-names` + return-only `mago-analyzer` |
| `crates/clinch-ts-precheck/src/` | Built-in Oxc JS/TS extractor (`lib.rs`, `oxc_parse.rs`, `ast_extract.rs`, `semantic_constraints.rs`, `metadata.rs`): `oxc_parser` + `oxc_semantic` (with CFG), ESM/CJS/JSDoc, compound MC/DC, RNG/`net.listen` detection, transitive `called_this_methods` |
| `crates/clinch-cli/src/` | CLI binary (`clinch`): `config.rs`, `language_driver.rs` (`LanguageDriver`, `LanguageRegistry`), 2-pass `lib.rs` (`init` vendor default / `--package-manager`, `generate`, `record`, `review`, `approve -i`, `sync-tests --native`, `export-tests`, `test`, `verify`, `[[scopes]]`, `--no-minimize`, `--branch-exact`, `--changed-since`/`--with-dependents`, source-root autodetection, env/const harvesting), `minimizer.rs`, `review.rs`, `test_runner.rs` (zero-config ephemeral PHPUnit/Vitest/Jest/Node coverage runner), `external_extractor.rs` (`rpc:`/`external:`), `coverage_feedback.rs` (`--coverage-guided`) |
| `adapters/extractors/` | External JSON-RPC 2.0 workers (`ts-extractor/`, `phpstan-extractor/`) |
| `adapters/hydrators/phpunit-clinch/` | 8-module PHP runtime hydrator (`Loader`, `DtoHydrator`, `MockBinder`, `TargetInvoker`, `OutcomeAsserter`, `RecorderHook`, `SeamController`, `ClinchHydrator`) + missing-class fallback autoloader |
| `adapters/hydrators/jest-clinch/` | 9-module JS/TS runtime hydrator (`@clinch/jest`: `Loader`, `DtoHydrator`, `MockBinder`, `ModuleStubber`, `TargetInvoker`, `OutcomeAsserter`, `RecorderHook`, `SeamController`, `index`) |
| `schema/scenario.v1.schema.json` | JSON Schema (v1.0) |
| `conformance/` | 32 core conformance specs (`conformance/core/01..32`) + 10 PHP/TS profile fixtures (`conformance/profiles/`, 42 strict Draft 2020-12 schema-validated files in CI) |
| `tests/fixtures/` | Checked-in zero-dependency polyglot fixture projects (`js-esm`, `php-basic`, `ts-advanced`) verified offline by `crates/clinch-cli/tests/fixtures_e2e_test.rs` |
| `.github/workflows/` | Automated CI (`ci.yml`: Rust/polyglot E2E on Linux & macOS, adapter/worker suites, JSON Schema conformance) and 5-target release pipeline (`release.yml`) |
| `.tmp-repos/` | Gitignored 19-repo local testbench (8 PHP, 11 JS/TS); full catalog in `.agents/skills/testbench-coverage/references/testbench-repos.md` |

## Generation Pipeline (`crates/clinch-cli/src/lib.rs`)

- **Pass 1**: Scan all in-scope files, call `ProjectIndex::index_source_metadata` on *every* source file (including interface-only and constants-only files), extract `ScenarioDocument`s, and call `ProjectIndex::index_document`.
- **Pass 2**: Solve each buffered document via `SymbolicSolver::solve_document_with_index`, deduplicate fixtures, merge with existing files, and write `*.clinch.json`.
- **Pass 3 & 4**: Optionally run `handle_record_execution_with_options` (`--record`) + greedy coverage minimization (`minimizer.rs`, disabled via `--no-minimize` / `[minimization] enabled = false`), `coverage_feedback::run_coverage_guided_loop` (`--coverage-guided`, `--max-iterations`), and `TestSuiteGenerator` (`--emit-tests`, `--output-dir`).
