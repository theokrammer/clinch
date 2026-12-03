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
| `crates/clinch-core/src/merger.rs` | `ScenarioMerger`: preserves `locked: true` scenarios and detects `stale: true` signature/mock drift |
| `crates/clinch-core/src/cache.rs` | AST hashes (`sha256:` / `contract_sha256:`) and Tarjan SCC `DependencyGraph` invalidation |
| `crates/clinch-core/src/scaffolder.rs` | `EntrypointScaffolder`: emits PHPUnit (`#[DataProvider]`), Vitest/Jest (`it.each`), `node --test`, and offline vendored (`tests/_clinch/`) bridges |
| `crates/clinch-core/src/testsuite_generator.rs` | `TestSuiteGenerator`: emits standalone native test suites (PHPUnit, PHPUnit legacy, Vitest, Jest TS/JS, `node --test`) directly from IR scenarios |
| `crates/clinch-proto/src/lib.rs` | JSON-RPC 2.0 protocol types (`ping`, `extract_file`, `IndexedMetadata`) for external extractor workers |
| `crates/clinch-sandbox/` | `SandboxRunner` (Landlock/network isolation + timeouts) and `StagingManager` (`*.clinch.staging.json`) |
| `crates/clinch-php-extractor/src/` | Built-in Mago PHP extractor (`lib.rs`, `mago_parse.rs`, `ast_extract.rs`, `constraints.rs`, `metadata.rs`, `analyzer.rs`): `mago-syntax` + `mago-names` + return-only `mago-analyzer` |
| `crates/clinch-ts-precheck/src/` | Built-in Oxc JS/TS extractor (`lib.rs`, `oxc_parse.rs`, `ast_extract.rs`, `semantic_constraints.rs`, `metadata.rs`): `oxc_parser` + `oxc_semantic` (with CFG), ESM/CJS/JSDoc, compound MC/DC, RNG/`net.listen` detection, transitive `called_this_methods` |
| `crates/clinch-cli/src/` | CLI binary (`clinch`): `config.rs`, `language_driver.rs` (`LanguageDriver`, `LanguageRegistry`), 2-pass `lib.rs` (`init --vendor`, `generate`, `record`, `sync-tests --native`, `export-tests`, `test`, `verify`, `approve`, source-root autodetection, bootstrap env/const harvesting), `test_runner.rs` (zero-config ephemeral PHPUnit/Vitest/Jest/Node coverage runner), `external_extractor.rs` (`rpc:`/`external:`), `coverage_feedback.rs` (`--coverage-guided`) |
| `adapters/extractors/` | External JSON-RPC 2.0 workers (`ts-extractor/`, `phpstan-extractor/`) |
| `adapters/hydrators/phpunit-clinch/` | 8-module PHP runtime hydrator (`Loader`, `DtoHydrator`, `MockBinder`, `TargetInvoker`, `OutcomeAsserter`, `RecorderHook`, `SeamController`, `ClinchHydrator`) + missing-class fallback autoloader |
| `adapters/hydrators/jest-clinch/` | 9-module JS/TS runtime hydrator (`@clinch/jest`: `Loader`, `DtoHydrator`, `MockBinder`, `ModuleStubber`, `TargetInvoker`, `OutcomeAsserter`, `RecorderHook`, `SeamController`, `index`) |
| `schema/scenario.v1.schema.json` | JSON Schema (v1.0) |
| `conformance/` | 32 core conformance specs (`conformance/core/01..32`) + PHP/TS profile fixtures (`conformance/profiles/`) |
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
> **Important:** `crates/clinch-cli/src/lib.rs` embeds both runtime hydrators at compile time via `include_str!`. **Always run `cargo build --release` after editing `adapters/hydrators/`** so `clinch record` and Vitest/standalone PHP runners use the updated hydrator code.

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
__WORKSPACE_CLINCH_DIR_PLACEHOLDER__/target/release/clinch sync-tests
__WORKSPACE_CLINCH_DIR_PLACEHOLDER__/target/release/clinch generate --force-all --record --coverage-guided
__WORKSPACE_CLINCH_DIR_PLACEHOLDER__/target/release/clinch approve
__WORKSPACE_CLINCH_DIR_PLACEHOLDER__/target/release/clinch verify
__WORKSPACE_CLINCH_DIR_PLACEHOLDER__/target/release/clinch test
```

Run only the generated Clinch suite with terminal coverage output without modifying project runner configs (replaces manual `/tmp/bench_configs/` setups, which are ephemeral across reboots):
```bash
__WORKSPACE_CLINCH_DIR_PLACEHOLDER__/target/release/clinch test --file tests/scenarios/Route.clinch.json --index 0
__WORKSPACE_CLINCH_DIR_PLACEHOLDER__/target/release/clinch test --branch-coverage
__WORKSPACE_CLINCH_DIR_PLACEHOLDER__/target/release/clinch test --native --no-coverage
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

### Verified Coverage Baselines (`main` @ `3728164`, Oxc + Mago)

PHP baselines use **Xdebug `--path-coverage`** (`XDEBUG_MODE=coverage php -d pcov.enabled=0 -d memory_limit=2G ...`). JS/TS baselines use **V8 / Istanbul** coverage. Benchmark helper configs live under `/tmp/bench_configs/`.

| Repo | Setup & Coverage Command | Current Verified Baseline |
| --- | --- | --- |
| `.tmp-repos/router` *(PHP, PHPUnit 10.5 + Xdebug)* | `vendor/bin/phpunit --coverage-text --path-coverage --only-summary-for-coverage-text tests/ClinchBridgeTest.php` | **445/445 passing** (`486` assertions)<br>**71.16% lines** (`306/430`), **84.52% branches** (`202/239`) |
| `.tmp-repos/brick-money` *(PHP, PHPUnit 11 + Xdebug)* | `vendor/bin/phpunit --coverage-text --path-coverage --only-summary-for-coverage-text tests/ClinchBridgeTest.php` | **1,342/1,343 passing** (`1` pre-existing singleton fail, `1,817` assertions)<br>**53.86% lines** (`551/1,023`), **59.79% branches** (`446/746`) |
| `.tmp-repos/ramsey-uuid` *(PHP, PHPUnit 9.6 + Xdebug)* | `vendor/bin/phpunit --coverage-text --path-coverage tests/ClinchBridgeTest.php` | **1,282/1,282 passing** (`1,990` assertions)<br>**57.07% lines** (`803/1,407`), **62.11% branches** (`541/871`) |
| `.tmp-repos/league-uri` *(PHP, PHPUnit 10.5 + Xdebug)* | `vendor/bin/phpunit -c /tmp/bench_configs/phpunit-league-uri.xml --coverage-text --path-coverage --only-summary-for-coverage-text /tmp/bench_configs/ClinchLeagueUriBridgeTest.php` | **2,389/2,389 passing** (`3,428` assertions)<br>**40.47% lines** (`1,871/4,623`), **58.06% branches** (`1,661/2,861`) |
| `.tmp-repos/symfony-string` *(PHP, PHPUnit + Xdebug)* | `vendor/bin/phpunit -c /tmp/bench_configs/phpunit-symfony-string.xml --coverage-text --path-coverage --only-summary-for-coverage-text tests/ClinchBridgeTest.php` | **839/839 passing** (`933` assertions)<br>**58.84% lines** (`869/1,477`), **51.57% branches** (`1,100/2,133`) |
| `.tmp-repos/symfony-http-foundation` *(PHP, PHPUnit + Xdebug)* | `vendor/bin/phpunit -c /tmp/bench_configs/phpunit-symfony-http.xml --coverage-text --path-coverage --only-summary-for-coverage-text tests/ClinchBridgeTest.php` | **4,023/4,023 passing** (`5,380` assertions)<br>**54.63% lines** (`2,128/3,895`), **51.90% branches** (`2,359/4,545`) |
| `.tmp-repos/data.bnn.de` *(PHP app + Xdebug)* | `.tmp-repos/brick-money/vendor/bin/phpunit -c /tmp/bench_configs/phpunit-data-bnn-de.xml --coverage-text --path-coverage --only-summary-for-coverage-text /tmp/bench_configs/ClinchDataBnnBridgeTest.php` | **499/734 passing** (`235` failed, `1,205` assertions)<br>**32.86% lines** (`1,974/6,008`), **37.60% branches** (`1,023/2,721`) |
| `.tmp-repos/ai-buddy` *(PHP app + Xdebug)* | `.tmp-repos/brick-money/vendor/bin/phpunit -c /tmp/bench_configs/phpunit-ai-buddy.xml --coverage-text --path-coverage --only-summary-for-coverage-text /tmp/bench_configs/ClinchAiBuddyBridgeTest.php` | **259/299 passing** (`40` failed, `429` assertions)<br>**15.59% lines** (`812/5,207`), **39.08% branches** (`476/1,218`) |
| `.tmp-repos/nanoid` *(ESM JS, `node --test` + V8)* | `CLINCH_JS_HYDRATOR=... node --test --experimental-test-coverage --test-coverage-exclude="__WORKSPACE_CLINCH_DIR_PLACEHOLDER__/adapters/**" --test-coverage-exclude="tests/**" tests/clinch.bridge.test.mjs` | **48/48 passing** (`0` fail)<br>**98.66% lines** (`295/299`), **88.52% branches** (`54/61`), **100% funcs** |
| `.tmp-repos/class-validator` *(TS, Jest + Istanbul)* | `./node_modules/.bin/jest --coverage tests/clinch.bridge.spec.ts` | **1,251/1,251 passing**<br>**92.34% lines** (`1,448/1,568`), **74.21% branches** (`613/826`) |
| `.tmp-repos/luxon` *(JS, Jest + Istanbul)* | `./node_modules/.bin/jest --coverage test/clinch.bridge.test.js` | **1,174/1,174 passing**<br>**71.66% lines** (`1,601/2,234`), **59.51% branches** (`1,155/1,941`) |
| `.tmp-repos/hono` *(TS, Vitest + V8)* | `./node_modules/.bin/vitest run --config /tmp/bench_configs/vitest.hono.config.mjs --coverage tests/clinch.bridge.spec.ts` | **1,805/1,805 passing**<br>**46.62% lines** (`3,080/6,606`), **29.92% branches** (`1,353/4,522`) |
| `.tmp-repos/date-fns` *(TS, Vitest + V8)* | `./node_modules/.bin/vitest run --config /tmp/bench_configs/vitest.datefns.config.mjs --coverage tests/clinch.bridge.test.ts` | **3,803/3,803 passing**<br>**36.20% lines** (`3,481/9,615`), **50.20% branches** (`1,924/3,832`) (`COV_ALL`) |
| `.tmp-repos/nest` *(TS monorepo, Vitest + V8)* | `./node_modules/.bin/vitest run --config /tmp/bench_configs/vitest.nest.config.mjs --coverage tests/clinch.bridge.test.ts` | **8,427/8,427 passing**<br>**51.26% lines** (`8,802/17,168`), **37.51% branches** (`4,069/10,846`) (`COV_ALL`) |
| `.tmp-repos/zod` *(TS, Vitest + V8 / Node Verify)* | `./node_modules/.bin/vitest run --config /tmp/bench_configs/vitest.zod.config.mjs` + `/tmp/bench_configs/run-zod-node-verify.js` | **2,716/2,716 Vitest** (`2,714/2,716` Node Verify)<br>**66.09% lines**, **78.45% branches** (`COV_ALL`) |
| `.tmp-repos/cue-engine-connector` *(TS app, Node V8)* | `/tmp/bench_configs/run-ts-verify.js` + `summarize-v8-cov.js` | **98/98 passing**<br>**88.30% lines** (`1,118/1,266`), **75.82% branches** (`69/91`) (`COV_ALL`) |
| `.tmp-repos/cue-changelog-listener` *(TS app, Node V8)* | `/tmp/bench_configs/run-ts-verify.js` + `summarize-v8-cov.js` | **51/51 passing**<br>**48.77% lines** (`657/1,347`), **46.66% branches** (`28/60`) (`COV_ALL`) |
| `.tmp-repos/bnn-front` *(TS app, Node V8)* | `/tmp/bench_configs/run-ts-verify.js` + `summarize-v8-cov.js` | **359/535 passing** (`176` module-load errors)<br>**53.79% lines** (`9,133/16,977`), **47.50% branches** (`276/581`) (`COV_ALL`) |
| `.tmp-repos/bnn-de-templates` *(TS app, Node V8)* | `/tmp/bench_configs/run-ts-verify.js` + `summarize-v8-cov.js` | **682/682 passing**<br>**75.28% lines** (`8,245/10,951`), **56.49% branches** (`487/862`) (`COV_ALL`) |

---

## 4. Architectural Invariants

1. **2-Pass Generation Pipeline** (`crates/clinch-cli/src/lib.rs`):
   - **Pass 1**: Scan all in-scope files, call `ProjectIndex::index_source_metadata` on *every* source file (including interface-only and constants-only files), extract `ScenarioDocument`s, and call `ProjectIndex::index_document`.
   - **Pass 2**: Solve each buffered document via `SymbolicSolver::solve_document_with_index`, deduplicate fixtures, merge with existing files, and write `*.clinch.json`.
   - **Pass 3 & 4**: Optionally run `handle_record_execution` (`--record`), `coverage_feedback::run_coverage_guided_loop` (`--coverage-guided`, `--max-iterations`), and `TestSuiteGenerator` (`--emit-tests`, `--output-dir`).
2. **Backwards-Compatible IR**:
   - All new fields in `crates/clinch-core/src/ir.rs` must use `#[serde(default, skip_serializing_if = ...)]`.
   - When adding struct fields to `ScenarioDefinition`, `SignatureDefinition`, or `TargetDefinition`, update `crates/clinch-core/src/bin/gen_conformance.rs` and `crates/clinch-core/tests/conformance_test.rs`.
3. **Public CLI Wrapper**:
   - Keep `clinch_cli::handle_generate(dir, force, force_all, record, non_interactive)` intact for `crates/clinch-cli/tests/pipeline_test.rs`; delegate to `handle_generate_with_options`.
4. **Config Fallback Without `clinch.toml`**:
   - `ClinchConfig::load_from_dir` returns `ClinchConfig::default()` when `clinch.toml` is missing without auto-detecting test frameworks or source roots. Commands meant to work without prior `clinch init` (such as `clinch test`) must run `LanguageDriver::configure_init` in-memory for detected ecosystems.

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
  - `TargetInvoker._awaitWithTimeout(promise, 750)` (and `1500` on `setup_calls`) prevents unresolving stub callback promises from hanging Vitest while letting legitimate async setups complete.
  - `RecorderHook._isOpaqueRuntimeObject` treats Generator objects (`util.types.isGeneratorObject`), random-hex mixin class names (`/^[0-9a-f]{12,}$/i`), and objects with nested function properties as opaque `'object'` (type-only). `jest-clinch/src/index.js` wraps `ctorArgs` hydration inside `try/catch`.
- **Symbolic Solver**:
  - In `synthesize_value_for_type`, resolve primitives (`string`, `int`, `float`, `bool`) *before* checking `depth > 3`, and check array/collection types (`callable[]`) *before* `Callback`.
- **Test Runner Ephemeral Configs (`crates/clinch-cli/src/test_runner.rs`)**:
  - **PHPUnit `-c <tmp.xml>`**: PHPUnit resolves relative `bootstrap`, `<directory>`, and `<file>` paths relative to the XML file's directory (not CWD), so ephemeral XMLs in `std::env::temp_dir()` must canonicalize/absolutize all paths. PHPUnit `< 10` rejects `<source>` and `requireCoverageMetadata`/`beStrictAboutCoverageMetadata` (emit `<coverage processUncoveredFiles="true">` + `beStrictAboutCoversAnnotation="false"`), whereas PHPUnit `>= 10` uses `<source>` + `beStrictAboutCoverageMetadata="false" requireCoverageMetadata="false"`. Extract existing coverage filters only inside `<source>`, `<coverage>`, or `<filter><whitelist>` so `<groups><exclude>` is never treated as a coverage exclusion.
  - **PHP `vendor/` symlink pitfall**: Symlinking a PHP project's `vendor/` into a temp copy causes Composer's `vendor/composer/autoload_psr4.php` to resolve `__DIR__ . '/../..'` back to the original repo, triggering `Cannot redeclare class` when `ClinchHydrator` loads source files from the copy; use full copies or run in place.
  - **Vitest**: Ephemeral configs in `std::env::temp_dir()` must set both `root: <abs_dir>` in the config and `--root <abs_dir>` on the CLI so relative aliases resolve against the project root; explicitly force `coverage.enabled = false` on `--no-coverage` to override user configs that hardcode `coverage.enabled: true`.
  - **Jest**: Exporting `module.exports = async () => { ... }` from an ephemeral `.cjs` wrapper works in both CJS and `"type": "module"` repos and can load `.js`/`.cjs` (`require`) and `.mjs` (`import(pathToFileURL(...))`), whereas `jest.config.ts`-only projects fall back to `--config <user_cfg>` + CLI overrides (`--runTestsByPath`, `--testMatch`, `--coverageReporters=text`). Multi-project `projects: [...]` configs must be unwrapped (preferring `node`), `testRegex` must be deleted whenever `testMatch` is set, and `rootDir`/`roots` must be reset to the project root so narrow `roots` do not hide the bridge or `tests/generated/`.
- **Sandbox Execution**:
  - `.git` is read-only inside the default command sandbox; `git add` / `git commit` require `BypassSandbox: true`. All `cargo`, `php`, `node`, and `vitest` commands run inside the sandbox.
