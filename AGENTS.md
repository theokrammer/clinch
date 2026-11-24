# AGENTS.md — Autotest Project Handbook

**Autotest** is a deterministic, language-agnostic contract testing engine written in Rust (`crates/`) with runtime hydrator/mock adapters (`adapters/hydrators/`) for **PHP** (PHPUnit 10.5 / PHP 8.5) and **TypeScript/JavaScript** (Vitest, Jest, `node --test`).

For step-by-step instructions on adding a new language or adapter, see [LANGUAGE_INTEGRATION.md](LANGUAGE_INTEGRATION.md).

---

## 1. Repository Map

| Path | Purpose |
| --- | --- |
| `crates/autotest-core/src/ir.rs` | Scenario IR v1.0 (`ScenarioDocument`, `TargetDefinition`, `ScenarioDefinition`, `SetupCall`, `FactorySignature`, `MetadataSeed`, `SeamConfig`) |
| `crates/autotest-core/src/language.rs` | Per-language solver profile (`LanguageProfile`, `LangId`, `EnumStyle`) |
| `crates/autotest-core/src/project_index.rs` | Cross-file `ProjectIndex` (classes, enums, literal unions, `implements`, `static_factories`, `mutators`, interface return types, scoped lookup tables, string constants) |
| `crates/autotest-core/src/solver.rs` | `SymbolicSolver`: boundary, interval/cmp, regex/counter-example, enum, loop-unroll, relational/MC-DC, static factory, higher-order, sequential/null/exception mock, metadata-seed, seam, event, stateful property-flow, and producer-chain synthesis |
| `crates/autotest-core/src/merger.rs` | `ScenarioMerger`: preserves `locked: true` scenarios and detects `stale: true` signature/mock drift |
| `crates/autotest-core/src/cache.rs` | AST hashes (`sha256:` / `contract_sha256:`) and Tarjan SCC `DependencyGraph` invalidation |
| `crates/autotest-core/src/scaffolder.rs` | `EntrypointScaffolder`: emits PHPUnit (`#[DataProvider]`), Vitest/Jest (`it.each`), `node --test`, and offline vendored (`tests/_autotest/`) bridges |
| `crates/autotest-proto/src/lib.rs` | JSON-RPC 2.0 protocol types (`ping`, `extract_file`, `IndexedMetadata`) for external extractor workers |
| `crates/autotest-sandbox/` | `SandboxRunner` (Landlock/network isolation + timeouts) and `StagingManager` (`*.autotest.staging.json`) |
| `crates/autotest-php-extractor/src/lib.rs` | Built-in PHP AST extractor (PHP 8.1+ promotion, `match` arms, PHPDoc array types, variadics, private ctors, static factories, relational/MC-DC, seams/events, `reads_props`/`writes_props`) |
| `crates/autotest-ts-precheck/src/lib.rs` | Built-in TS/JS extractor (classes, generics, standalone functions, decorators, `Reflect.getMetadata`, `prop:*` shapes, relational/MC-DC, seams/events, `reads_props`/`writes_props`) |
| `crates/autotest-cli/src/` | CLI binary (`autotest`): `config.rs`, `language_driver.rs` (`LanguageDriver`, `LanguageRegistry`), 2-pass `lib.rs` (`--include`/`--exclude`, `init --vendor` scaffolding `tests/_autotest/`), `external_extractor.rs` (JSON-RPC 2.0 `rpc:`/`external:`), `coverage_feedback.rs` (`--coverage-guided`) |
| `adapters/extractors/` | External JSON-RPC 2.0 workers (`ts-extractor/`, `phpstan-extractor/`) |
| `adapters/hydrators/phpunit-autotest/` | 8-module PHP runtime hydrator (`Loader`, `DtoHydrator`, `MockBinder`, `TargetInvoker`, `OutcomeAsserter`, `RecorderHook`, `SeamController`, `AutotestHydrator`) |
| `adapters/hydrators/jest-autotest/` | 8-module JS/TS runtime hydrator (`@autotest/jest`, including `SeamController`) |
| `schema/scenario.v1.schema.json` | JSON Schema (v1.0) |
| `conformance/` | 32 core conformance specs (`conformance/core/01..32`) + PHP/TS profile fixtures (`conformance/profiles/`) |
| `tests/fixtures/` | Checked-in zero-dependency polyglot fixture projects (`js-esm`, `php-basic`, `ts-advanced`) verified offline by `crates/autotest-cli/tests/fixtures_e2e_test.rs` |
| `.github/workflows/` | Automated CI (`ci.yml`: Rust/polyglot E2E on Linux & macOS, adapter/worker suites, JSON Schema conformance) and 5-target release pipeline (`release.yml`) |
| `.tmp-repos/` | Gitignored local testbench containing PHP (`router`, `brick-money`, `ramsey-uuid`, `league-uri`, `symfony-string`, `symfony-http-foundation`) and JS/TS (`nanoid`, `hono`, `nest`, `class-validator`, `luxon`, `date-fns`, `zod`) repos |

---

## 2. Build, Test & Verification Commands

Run all workspace unit, conformance, and CLI integration tests:
```bash
cargo test
```

Build the release CLI binary (`./target/release/autotest`):
```bash
cargo build --release
```
> **Important:** `crates/autotest-cli/src/lib.rs` embeds both runtime hydrators at compile time via `include_str!`. **Always run `cargo build --release` after editing `adapters/hydrators/`** so `autotest record` and Vitest/standalone PHP runners use the updated hydrator code.

Run runtime adapter test suites:
```bash
php adapters/hydrators/phpunit-autotest/tests/hydrator_test.php
npm --prefix adapters/hydrators/jest-autotest test
npm --prefix adapters/extractors/ts-extractor test
php adapters/extractors/phpstan-extractor/tests/worker_test.php
```

---

## 3. Local Testbench (`.tmp-repos/`) & Coverage Baselines

Standard end-to-end regeneration workflow inside any target repo:
```bash
/home/theok/src/autotest/target/release/autotest sync-tests
/home/theok/src/autotest/target/release/autotest generate --force-all --record --coverage-guided
/home/theok/src/autotest/target/release/autotest approve
/home/theok/src/autotest/target/release/autotest verify
```

Targeted debugging of a single file or scenario index:
```bash
AUTOTEST_FILE=tests/scenarios/Route.autotest.json AUTOTEST_INDEX=0 vendor/bin/phpunit tests/AutotestBridgeTest.php
AUTOTEST_FILE=tests/scenarios/index.autotest.json AUTOTEST_INDEX=10 node --test tests/autotest.bridge.test.mjs
```

### Recommended PHP Coverage Workflow

- **Default dev loop → PCOV**: Use PCOV (`vendor/bin/phpunit --coverage-text ...`, no `--path-coverage`) for fast pass/fail verification, regression checks, and line/method coverage feedback in seconds.
- **Targeted branch work → scoped Xdebug**: When working on branch-sensitive solver/IR/extractor features (compound `&&`/`||` conditions, MC/DC, ternaries, `??` guards) where line coverage can stay flat while branch coverage moves, run Xdebug `--path-coverage` scoped to a single scenario file via `AUTOTEST_FILE=tests/scenarios/<File>.autotest.json` (or on small sentinels like `router`).
- **Final validation / baseline updates → full Xdebug `--path-coverage`**: Run the full-repo Xdebug pass only before locking in a milestone, updating baselines, or shipping major AST/IR/solver changes.

### Verified Coverage Baselines

| Repo | Setup & Coverage Command | Current Verified Baseline |
| --- | --- | --- |
| `.tmp-repos/router` *(PHP 8.5, PHPUnit 10.5 + PCOV)* | `vendor/autotest/phpunit` → symlink to `adapters/hydrators/phpunit-autotest`<br>`vendor/bin/phpunit --coverage-text tests/AutotestBridgeTest.php` | **401/401 passing** (531 assertions)<br>**70.47% lines** (303/430), **78.41% methods** (69/88), **36.84% classes** (7/19) |
| `.tmp-repos/brick-money` *(PHP 8.5, PHPUnit + PCOV)* | PSR-4 autoload → `adapters/hydrators/phpunit-autotest/src`<br>`vendor/bin/phpunit --coverage-text tests/AutotestBridgeTest.php` | **1,311/1,311 passing** (1,770 assertions)<br>**53.47% lines** (547/1,023), **71.09% methods** (182/256), **21.43% classes** (9/42) |
| `.tmp-repos/ramsey-uuid` *(PHP 8.5, PHPUnit + PCOV)* | PSR-4 autoload → `adapters/hydrators/phpunit-autotest/src`<br>`vendor/bin/phpunit --coverage-text tests/AutotestBridgeTest.php` | **1,227/1,227 passing** (1,965 assertions)<br>**55.65% lines** (783/1,407), **52.59% methods** (203/386), **30.99% classes** (22/71) |
| `.tmp-repos/league-uri` *(PHP 8.5, PHPUnit + PCOV)* | PSR-4 autoload → `adapters/hydrators/phpunit-autotest/src`<br>`vendor/bin/phpunit -c /tmp/phpunit-league-uri.xml --coverage-text tests/AutotestBridgeTest.php` | **1,886/1,886 passing** (2,515 assertions)<br>**69.78% lines** (2,074/2,972), **66.95% methods** (318/475), **30.00% classes** (9/30) |
| `.tmp-repos/symfony-string` *(PHP 8.5, PHPUnit + PCOV)* | PSR-4 autoload → `adapters/hydrators/phpunit-autotest/src`<br>`vendor/bin/phpunit -c /tmp/phpunit-symfony-string.xml --coverage-text tests/AutotestBridgeTest.php` | **872/872 passing** (962 assertions)<br>**60.12% lines** (888/1,477), **38.46% methods** (65/169), **0.00% classes** (0/10) |
| `.tmp-repos/symfony-http-foundation` *(PHP 8.5, PHPUnit + PCOV)* | PSR-4 autoload → `adapters/hydrators/phpunit-autotest/src`<br>`vendor/bin/phpunit -c /tmp/phpunit-symfony-http.xml --coverage-text tests/AutotestBridgeTest.php` | **3,926/3,926 passing** (5,258 assertions)<br>**52.66% lines** (2,051/3,895), **55.60% methods** (442/795), **13.64% classes** (12/88) |
| `.tmp-repos/nanoid` *(ESM JS, `node --test`)* | Uses embedded JS hydrator via `AUTOTEST_JS_HYDRATOR`<br>`node --test --experimental-test-coverage tests/autotest.bridge.test.mjs` | **44/44 passing**<br>`index.js`: **97.70% lines / 85.71% branches / 100% funcs**<br>`index.browser.js`: **100% lines / 87.50% branches / 100% funcs**<br>`non-secure/index.js`, `url-alphabet/index.js`: **100% lines / 100% funcs** |
| `.tmp-repos/hono` *(TS, Vitest + V8)* | `node_modules/@autotest/jest` → symlink to `adapters/hydrators/jest-autotest`<br>`./node_modules/.bin/vitest run --config /tmp/autotest.vitest.hono.config.mjs --coverage --coverage.provider=v8 --coverage.reporter=text tests/autotest.bridge.spec.ts` | **1,497/1,497 passing**<br>**41.40% lines / 41.14% stmts / 46.57% funcs / 25.57% branches** |
| `.tmp-repos/nest` *(TS monorepo, Vitest + V8)* | Merged `vitest.config.mts` aliasing `@autotest/jest` → `adapters/hydrators/jest-autotest/src/index.js`<br>`./node_modules/.bin/vitest run --config /tmp/autotest.vitest.nest.config.mjs --coverage --coverage.provider=v8 --coverage.reporter=text tests/autotest.bridge.test.ts` | **6,793/6,793 passing**<br>Full monorepo: **44.49% lines / 44.14% stmts / 48.94% funcs / 33.16% branches** |
| `.tmp-repos/class-validator` *(TS, Jest + Istanbul)* | `node_modules/@autotest/jest` → symlink to `adapters/hydrators/jest-autotest`<br>`./node_modules/.bin/jest --coverage tests/autotest.bridge.spec.ts` | **1,236/1,236 passing**<br>**91.45% lines / 90.25% stmts / 91.75% funcs / 70.21% branches** |
| `.tmp-repos/luxon` *(JS, Jest + Istanbul)* | `node_modules/@autotest/jest` → symlink to `adapters/hydrators/jest-autotest`<br>`./node_modules/.bin/jest --coverage test/autotest.bridge.test.js` | **1,255/1,255 passing**<br>**70.90% lines / 70.91% stmts / 77.60% funcs / 58.93% branches** |
| `.tmp-repos/date-fns` *(TS, Vitest + V8)* | Merged Vitest config aliasing `@autotest/jest` → `adapters/hydrators/jest-autotest/src/index.js`<br>`./node_modules/.bin/vitest run --config /tmp/autotest.vitest.datefns.config.mjs --coverage --coverage.provider=v8 --coverage.reporter=text tests/autotest.bridge.test.ts` | **2,768/2,768 passing**<br>**67.44% lines / 65.18% stmts / 87.73% funcs / 46.74% branches** |
| `.tmp-repos/zod` *(TS, Vitest 4.1)* | Merged Vitest config aliasing `@autotest/jest` → `adapters/hydrators/jest-autotest/src/index.js`<br>`./node_modules/.bin/vitest run --config /tmp/autotest.vitest.zod.config.mjs --no-coverage tests/autotest.bridge.test.ts` | **1,490/1,490 passing** (`--no-coverage` due to upstream `vitest@4.1.5` vs `@vitest/coverage-v8@5.1.1`) |

---

## 4. Architectural Invariants

1. **2-Pass Generation Pipeline** (`crates/autotest-cli/src/lib.rs`):
   - **Pass 1**: Scan all in-scope files, call `ProjectIndex::index_source_metadata` on *every* source file (including interface-only and constants-only files), extract `ScenarioDocument`s, and call `ProjectIndex::index_document`.
   - **Pass 2**: Solve each buffered document via `SymbolicSolver::solve_document_with_index`, deduplicate fixtures, merge with existing files, and write `*.autotest.json`.
   - **Pass 3 & 4**: Optionally run `handle_record_execution` (`--record`) and `coverage_feedback::run_coverage_guided_loop` (`--coverage-guided`, `--max-iterations`).
2. **Backwards-Compatible IR**:
   - All new fields in `crates/autotest-core/src/ir.rs` must use `#[serde(default, skip_serializing_if = ...)]`.
   - When adding struct fields to `ScenarioDefinition`, `SignatureDefinition`, or `TargetDefinition`, update `crates/autotest-core/src/bin/gen_conformance.rs` and `crates/autotest-core/tests/conformance_test.rs`.
3. **Public CLI Wrapper**:
   - Keep `autotest_cli::handle_generate(dir, force, force_all, record, non_interactive)` intact for `crates/autotest-cli/tests/pipeline_test.rs`; delegate to `handle_generate_with_options`.

---

## 5. Critical Pitfalls & Environment Notes

- **PHP Record vs. PHPUnit Replay Parity**:
  - Standalone `run.php` uses `MockBinder::createDynamicMockInterface()`, while `vendor/bin/phpunit` uses `$testCase->createMock()`. Both must return `$this` for fluent `self`/`static` methods and validly initialized objects (via static factories or constructors) for final classes like `MatchingResult`.
  - Never pass `newInstanceWithoutConstructor()` for classes with uninitialized `readonly` properties without invoking a constructor or factory.
  - `MockBinder` must handle `BackedEnum` / `UnitEnum` with a real PHP `enum` stub (PHP forbids `class ... implements BackedEnum`).
  - `RecorderHook::detectMockInterface` only treats `AutotestMock_` and `MockObject_` as type-only mocks (do **not** match `@anonymous`, which breaks anonymous-class tests).
  - `RecorderHook` + `OutcomeAsserter` use `ClosureMarker` to compare objects containing `Closure` properties across record and replay.
- **PHP Extractor**:
  - Strip leading `...` on variadics and tag with `"variadic"`.
  - In `resolve_php_type`, only expand types present in `use_map` (do not prefix un-imported short names with the namespace; `ProjectIndex::short_name_map` and `AutotestHydrator.php` resolve them).
- **JS/TS Hydrator**:
  - `MockBinder._createRecursiveProxy` must return `undefined` for `then`, `catch`, `finally`, `$$typeof`, `asymmetricMatch`, `toJSON`, and inspection symbols so `await mock` never hangs; keep `recursive: false` by default unless `{ recursive: true }` is passed by `AutotestHydrator`.
  - `TargetInvoker._awaitWithTimeout(promise, 750)` prevents unresolving stub callback promises (e.g. `IoAdapter.close`) from hanging Vitest for 5s while letting legitimate async setups (e.g. `TestingModuleBuilder.compile`) complete.
  - `RecorderHook._isOpaqueRuntimeObject` treats random-hex mixin class names (`/^[0-9a-f]{12,}$/i`) and objects with nested function properties as opaque `'object'` (type-only).
- **Symbolic Solver & TS Extractor**:
  - In `synthesize_value_for_type`, resolve primitives (`string`, `int`, `float`, `bool`) *before* checking `depth > 3`, and check array/collection types (`callable[]`) *before* `Callback`.
  - In `extract_branch_constraints`, skip method calls (`param.foo(`) when extracting `prop:*` object-shape constraints.
- **Sandbox Execution**:
  - `.git` is read-only inside the default command sandbox; `git add` / `git commit` require `BypassSandbox: true`. All `cargo`, `php`, `node`, and `vitest` commands run inside the sandbox.
