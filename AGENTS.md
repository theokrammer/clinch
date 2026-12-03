# AGENTS.md — Clinch Project Handbook

**Clinch** is a deterministic, language-agnostic contract testing engine written in Rust (`crates/`) with compiler-backed AST/semantic extractors (`oxc_*` for JS/TS, `mago-*` for PHP) and runtime hydrator/mock adapters (`adapters/hydrators/`) for **PHP** (PHPUnit 9.6 / 10+ / 11+ on PHP 8.5) and **TypeScript/JavaScript** (Vitest, Jest, `node --test`).

For step-by-step instructions on adding a new language or adapter, see [LANGUAGE_INTEGRATION.md](LANGUAGE_INTEGRATION.md).

---

## 1. Repository Map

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
| `.tmp-repos/` | Gitignored 19-repo local testbench: 8 PHP (`router`, `brick-money`, `ramsey-uuid`, `league-uri`, `symfony-string`, `symfony-http-foundation`, `data.bnn.de`, `ai-buddy`) and 11 JS/TS (`nanoid`, `class-validator`, `luxon`, `hono`, `date-fns`, `nest`, `zod`, `cue-engine-connector`, `cue-changelog-listener`, `bnn-front`, `bnn-de-templates`) |

---

## 2. Build, Test & Verification Commands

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

---

## 3. Local Testbench (`.tmp-repos/`) & Coverage Baselines

Standard end-to-end regeneration workflow inside any target repo:
```bash
<clinch-repo>/target/release/clinch sync-tests
<clinch-repo>/target/release/clinch generate --force-all --record --coverage-guided
<clinch-repo>/target/release/clinch approve
<clinch-repo>/target/release/clinch verify
<clinch-repo>/target/release/clinch test
```

Run only the generated Clinch suite with terminal coverage output without modifying project runner configs (replaces manual `/tmp/bench_configs/` setups, which are ephemeral across reboots):
```bash
<clinch-repo>/target/release/clinch test --file tests/scenarios/Route.clinch.json --index 0
<clinch-repo>/target/release/clinch test --branch-coverage
<clinch-repo>/target/release/clinch test --native --no-coverage
```

Direct runner invocation when debugging a single file or scenario index:
```bash
CLINCH_FILE=tests/scenarios/Route.clinch.json CLINCH_INDEX=0 vendor/bin/phpunit tests/ClinchBridgeTest.php
CLINCH_FILE=tests/scenarios/index.clinch.json CLINCH_INDEX=10 node --test tests/clinch.bridge.test.mjs
```

### Recommended PHP Coverage Workflow

- **Default dev loop → PCOV**: Use PCOV (`vendor/bin/phpunit --coverage-text ...`, no `--path-coverage`) for fast pass/fail verification, regression checks, and line/method coverage feedback in seconds.
- **Targeted branch work → scoped Xdebug**: When working on branch-sensitive solver/IR/extractor features (compound `&&`/`||` conditions, MC/DC, ternaries, `??` guards) where line coverage can stay flat while branch coverage moves, run Xdebug `--path-coverage` scoped to a single scenario file via `CLINCH_FILE=tests/scenarios/<File>.clinch.json` (or on small sentinels like `router`).
- **Final validation / baseline updates → full Xdebug `--path-coverage`**: Run the full-repo Xdebug pass only before locking in a milestone, updating baselines, or shipping major AST/IR/solver changes.

### Coverage Baselines

Minimized benchmark results across the 13 open-source PHP and JS/TS repos are tracked in [README.md](README.md#benchmarks). Measure local `.tmp-repos/` repos via `<clinch-repo>/target/release/clinch test` (plus `--branch-coverage` for PHP Xdebug `--path-coverage`).

---

## 4. Architectural Invariants

1. **2-Pass Generation Pipeline** (`crates/clinch-cli/src/lib.rs`):
   - **Pass 1**: Scan all in-scope files, call `ProjectIndex::index_source_metadata` on *every* source file (including interface-only and constants-only files), extract `ScenarioDocument`s, and call `ProjectIndex::index_document`.
   - **Pass 2**: Solve each buffered document via `SymbolicSolver::solve_document_with_index`, deduplicate fixtures, merge with existing files, and write `*.clinch.json`.
   - **Pass 3 & 4**: Optionally run `handle_record_execution_with_options` (`--record`) + greedy coverage minimization (`minimizer.rs`, disabled via `--no-minimize` / `[minimization] enabled = false`), `coverage_feedback::run_coverage_guided_loop` (`--coverage-guided`, `--max-iterations`), and `TestSuiteGenerator` (`--emit-tests`, `--output-dir`).
2. **Backwards-Compatible IR**:
   - All new fields in `crates/clinch-core/src/ir.rs` must use `#[serde(default, skip_serializing_if = ...)]`.
   - When adding struct fields to `ScenarioDefinition`, `SignatureDefinition`, or `TargetDefinition`, update `crates/clinch-core/src/bin/gen_conformance.rs` and `crates/clinch-core/tests/conformance_test.rs`.
3. **Public CLI Wrapper**:
   - Keep `clinch_cli::handle_generate(dir, force, force_all, record, non_interactive)` intact for `crates/clinch-cli/tests/pipeline_test.rs`; delegate to `handle_generate_with_options`.
4. **Config Fallback Without `clinch.toml` & Built-in Extractors**:
   - `ClinchConfig::load_from_dir` returns `ClinchConfig::default()` when `clinch.toml` is missing without auto-detecting test frameworks or source roots. Commands meant to work without prior `clinch init` (such as `clinch test`) must run `LanguageDriver::configure_init` in-memory for detected ecosystems.
   - `ClinchConfig::default()` uses `builtin:mago` (`fallback_extractor = None`) and `builtin:oxc`; external RPC activates only on `rpc:`/`external:`, whereas any `Some(...)` `fallback_extractor` attempts RPC spawns on `@template`/`@psalm-`/empty targets.
5. **Release Profile Unwind**:
   - Never set `panic = "abort"` in `[profile.release]` (`Cargo.toml`); `crates/clinch-php-extractor/src/analyzer.rs` relies on `std::panic::catch_unwind` around `mago-analyzer`.

---

## 5. Critical Pitfalls & Environment Notes

- **PHP Record vs. PHPUnit Replay Parity**:
  - Standalone `run.php` uses `MockBinder::createDynamicMockInterface()`, while `vendor/bin/phpunit` uses `$testCase->createMock()`. Both must return `$this` for fluent `self`/`static` methods and validly initialized objects (via static factories or constructors) for final classes like `MatchingResult`.
  - Never pass `newInstanceWithoutConstructor()` for classes with uninitialized `readonly` properties without invoking a constructor or factory.
  - `MockBinder` must handle `BackedEnum` / `UnitEnum` with a real PHP `enum` stub (PHP forbids `class ... implements BackedEnum`).
  - `RecorderHook::detectMockInterface` only treats `ClinchMock_` and `MockObject_` as type-only mocks (do **not** match `@anonymous`, which breaks anonymous-class tests).
  - `RecorderHook` + `OutcomeAsserter` use `ClosureMarker` to compare objects containing `Closure` properties across record and replay.
- **PHP Extractor (Mago)**:
  - `mago-analyzer` (`crates/clinch-php-extractor/src/analyzer.rs`) is gated by `CLINCH_PHP_ANALYZER != "0"` and runs **strictly for missing/`mixed` return types** — never overwrite `mixed` parameters (which preserves `type_guard:` and `nullable_guard` contrast generation in `SymbolicSolver`).
  - Never insert function parameters into `LexicalScope::shadowed` on same-scope reassignment (e.g. `$urn = match (true) { ... };`) — reserve shadowing for closure/arrow-function boundaries.
  - Prioritize `clinch_core::project_index::sample_from_regex(&pat)` before `synthesize_simple_regex_sample` so `/x` extended regexes with `# comments` and `\A` anchors synthesize valid samples cleanly.
  - Guard `$param->prop` `prop:` / `prop_nullish:` constraints with `is_php_object_prop_target` (`mixed`/`object`/`stdClass`), while emitting `prop:` on `$param['key']` for `array`/`iterable`/`mixed` and handling `??`/`??=`.
  - Guard PHPDoc `@param` overrides of native `array`/`mixed`/`iterable` with `dt.contains("[]") || dt.contains('<') || dt.contains('\\')` so typedef aliases like `@param InputComponentMap` do not turn native arrays into mocks.
  - Merge `__construct` body `param_constraints` into `constructor_params`, strip `...` on variadics (tag `"variadic"`), and in `resolve_type_str`, only expand types present in `use_map` (`ProjectIndex::short_name_map` and `ClinchHydrator.php` resolve un-imported short names).
- **JS/TS Extractor (Oxc) & Hydrator**:
  - In `oxc_ast` 0.160, `Statement::ExportDeclaration` holds inline declarations (`export class` / `export function` / `export const`), whereas `Statement::ExportNamedDeclaration` has only `{ node_id, span, specifiers, export_kind }` (no `source` field; re-exports `export { Foo } from '...'` parse separately).
  - Isolate nested `ArrowFunctionExpression` and `FunctionExpression` bodies in `semantic_constraints.rs` so inner `throws`, `inferred_return_type`, and non-arrow `this` property accesses do not leak into the enclosing method/function.
  - Pass `in_branch_cond` cleanly so `handle_member_call` does not record throwing validation guards (`if (header.includes('bad_token')) throw ...`) into `struct_sample:`, and check `is_stmt_reachable` across second-pass relational/struct walkers.
  - `MockBinder._createRecursiveProxy` must return `undefined` for `then`, `catch`, `finally`, `$$typeof`, `asymmetricMatch`, `toJSON`, and inspection symbols so `await mock` never hangs; keep `recursive: false` by default unless `{ recursive: true }` is passed by `ClinchHydrator`.
  - `TargetInvoker._awaitWithTimeout(promise, 1500)` (across `setup_calls`, main invoke, `invoke_returned_args`, and `post_calls`) prevents unresolving stub callback promises from hanging Vitest/Jest while letting legitimate async calls complete.
  - `SeamController.js` tracks `hadFetch` and runs `delete globalThis.fetch` on restore when `fetch` was absent (e.g. `jsdom`), so un-seamed `fetch()` calls aren't poisoned to `TypeError: fetch is not a function`.
  - Multi-project Jest configs (`projects: [...]`): `handle_record_execution_with_options` and `coverage_feedback.rs` call `jest_config_has_projects()` to omit `--testMatch` so `dom-tests` and `node-tests` do not run simultaneously and clobber `*.clinch.staging.json`.
  - `RecorderHook._isOpaqueRuntimeObject` treats Generator objects (`util.types.isGeneratorObject`), random-hex mixin class names (`/^[0-9a-f]{12,}$/i`), and objects with nested function properties as opaque `'object'` (type-only). `jest-clinch/src/index.js` wraps `ctorArgs` hydration inside `try/catch`.
- **Symbolic Solver**:
  - In `synthesize_value_for_type_inner`, resolve primitives (`string`, `int`, `float`, `bool`), literal unions, enums, and discriminated unions *before* checking `depth >= max_depth` (`DEFAULT_MAX_DEPTH = 4`, clamped `1..=16`, with active-path cycle detection allowing sibling reuse; `max_loop_unroll` defaults to `2`, clamped `0..=3`), and check array/collection types (`callable[]`) *before* `Callback`.
  - Propagate default `http_responses` (`status: 200`) across all scenarios of mockable `http_call` targets (plus `_with_seams_http_error` at `500`) to avoid live network calls and cross-realm Jest VM `undici` errors.
- **Test Runner Ephemeral Configs (`crates/clinch-cli/src/test_runner.rs`)**:
  - **PHPUnit `-c <tmp.xml>`**: PHPUnit resolves relative `bootstrap`, `<directory>`, and `<file>` paths relative to the XML file's directory (not CWD), so ephemeral XMLs in `std::env::temp_dir()` must canonicalize/absolutize all paths. PHPUnit `< 10` rejects `<source>` and `requireCoverageMetadata`/`beStrictAboutCoverageMetadata` (emit `<coverage processUncoveredFiles="true">` + `beStrictAboutCoversAnnotation="false"`), whereas PHPUnit `>= 10` uses `<source>` + `beStrictAboutCoverageMetadata="false" requireCoverageMetadata="false"`. Extract existing coverage filters only inside `<source>`, `<coverage>`, or `<filter><whitelist>` so `<groups><exclude>` is never treated as a coverage exclusion.
  - **PHP `vendor/` symlink pitfall**: Symlinking a PHP project's `vendor/` into a temp copy causes Composer's `vendor/composer/autoload_psr4.php` to resolve `__DIR__ . '/../..'` back to the original repo, triggering `Cannot redeclare class` when `ClinchHydrator` loads source files from the copy; use full copies or run in place.
  - **Vitest**: Ephemeral configs in `std::env::temp_dir()` must set both `root: <abs_dir>` in the config and `--root <abs_dir>` on the CLI so relative aliases resolve against the project root; explicitly force `coverage.enabled = false` on `--no-coverage` to override user configs that hardcode `coverage.enabled: true`.
  - **Jest**: Exporting `module.exports = async () => { ... }` from an ephemeral `.cjs` wrapper works in both CJS and `"type": "module"` repos and can load `.js`/`.cjs` (`require`) and `.mjs` (`import(pathToFileURL(...))`), whereas `jest.config.ts`-only projects fall back to `--config <user_cfg>` + CLI overrides (`--runTestsByPath`, `--testMatch`, `--coverageReporters=text`). Multi-project `projects: [...]` configs must be unwrapped (preferring `node`), `testRegex` must be deleted whenever `testMatch` is set, and `rootDir`/`roots` must be reset to the project root so narrow `roots` do not hide the bridge or `tests/generated/`.
- **Sandbox Execution**:
  - `.git` is read-only inside the default command sandbox; `git add` / `git commit` and `pnpm install` (external store + network) require `BypassSandbox: true`. All `cargo`, `php`, `node`, `jest`, and `vitest` commands run inside the sandbox.
