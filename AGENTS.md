# AGENTS.md — Clinch Project Handbook

**Clinch** is a deterministic, language-agnostic contract testing engine written in Rust (`crates/`) with compiler-backed AST/semantic extractors (`oxc_*` for JS/TS, `mago-*` for PHP). Runtime hydrator and mock adapters (`adapters/hydrators/`) execute contracts across **PHP** (PHPUnit 9.6 / 10+ / 11+ on PHP 8.5) and **TypeScript/JavaScript** (Vitest, Jest, `node --test`).

## Directory Map

- `crates/clinch-core` — Scenario IR v1.0, `ProjectIndex`, `SymbolicSolver`, `ScenarioMerger`, cache/SCC graph, bridge scaffolder, and native test suite generator
- `crates/clinch-cli` — Main `clinch` CLI binary, config, 4-pass pipeline, minimizer, coverage feedback, and ephemeral test runner
- `crates/clinch-php-extractor` — Built-in Mago PHP AST/semantic extractor and return-only `mago-analyzer`
- `crates/clinch-ts-precheck` — Built-in Oxc JS/TS AST/semantic/CFG extractor
- `crates/clinch-proto` — JSON-RPC 2.0 protocol types for external extractor workers
- `crates/clinch-sandbox` — Isolated subprocess runner (`SandboxRunner`) and staging lifecycle (`StagingManager`)
- `adapters/` — External JSON-RPC extractors (`extractors/`) and PHP/JS runtime hydrators (`hydrators/`)
- `schema/` — Scenario IR JSON Schema (`scenario.v1.schema.json`)
- `conformance/` — Core and PHP/TS profile conformance specs validated in CI
- `tests/fixtures/` — Zero-dependency offline polyglot E2E fixture projects
- `.github/workflows/` — CI (`ci.yml`) and 5-target release pipeline (`release.yml`)
- `.tmp-repos/` — Gitignored 19-repo local PHP and JS/TS testbench

## Build, Test & Verification Commands

Run all workspace unit, conformance, and CLI integration tests:
```bash
cargo test --workspace
```

Build the release CLI binary (`./target/release/clinch`):
```bash
cargo build --release
```
> **Important:** `crates/clinch-cli/src/lib.rs` embeds both runtime hydrators at compile time via `include_str!`. **Always run `cargo build --release` after editing `adapters/hydrators/`** so `clinch init`, `clinch sync-tests` (`tests/_clinch/`), `clinch record`, `clinch test`, and standalone runners use the updated hydrator code.

Run runtime adapter test suites:
```bash
php adapters/hydrators/phpunit-clinch/tests/hydrator_test.php
npm --prefix adapters/hydrators/jest-clinch test
npm --prefix adapters/extractors/ts-extractor test
php adapters/extractors/phpstan-extractor/tests/worker_test.php
```

## Global Invariants

- **Release Profile Unwind**: Never set `panic = "abort"` in `[profile.release]` (`Cargo.toml`); `crates/clinch-php-extractor/src/analyzer.rs` relies on `std::panic::catch_unwind` around `mago-analyzer`.
- **Sandbox Execution**: `.git` is read-only inside the default command sandbox; `git add` / `git commit` and `pnpm install` (external store + network) require `BypassSandbox: true`. All `cargo`, `php`, `node`, `jest`, and `vitest` commands run inside the sandbox.

## Reference Docs

- `@docs/architecture.md` — Full module map, 4-pass pipeline, conformance/CI overview
- `@LANGUAGE_INTEGRATION.md` — Step-by-step guide for adding a new language or adapter
- `@README.md` — Benchmark coverage baselines
