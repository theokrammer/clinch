# Clinch

**Clinch** is a deterministic, language-agnostic contract testing engine. It combines AST/semantic static analysis, symbolic boundary solving, non-destructive scenario merging, and sandboxed recording to generate, maintain, and export test suites for **TypeScript/JavaScript** and **PHP** projects.

---
## When to Use
- **Established project without unit tests**: Whether for a subfolder or a whole repository, `clinch` generates a deterministic baseline. Benchmarks across 13 open-source repos range from ~28% to >88% branch coverage (and up to 98% line coverage).
- **Add determinism to AI-generated code**: Generate contracts without relying on AI agents to be prompted or configured correctly.

## Key Features

- **Language-Agnostic Scenario Contracts**: Test cases are declarative JSON documents (`*.clinch.json`) conforming to [schema/scenario.v1.schema.json](schema/scenario.v1.schema.json).
- **Compiler-Backed AST & Semantic Extraction**:
  - **TypeScript / JavaScript**: Built-in [`oxc_parser` + `oxc_semantic` (with CFG)](crates/clinch-ts-precheck/src/lib.rs) extractor supporting ESM, CommonJS, TSX/JSX, JSDoc fallback, reachability pruning, compound MC/DC predicates, and transitive side-effect propagation.
  - **PHP**: Built-in [`mago-syntax` + `mago-names` + return-only `mago-analyzer`](crates/clinch-php-extractor/src/lib.rs) extractor supporting modern PHP (8.0+ constructor promotion & `match` expressions, 8.1+ enums, 8.2+ DNF types), Yoda guards, `preg_*` constraints, and return-type inference without clobbering `mixed` parameters.
- **Symbolic Boundary & Contract Solver**: Synthesizes boundary values, numeric intervals/comparisons, regex & counter-example samples, enum & literal-union variants, loop unrolls, relational/MC-DC cases, static factory & producer chains, higher-order returned-callable invocations, mock fixtures, metadata seeds, and runtime I/O seams.
- **Coverage-Guided Feedback Loop**: `--coverage-guided` measures uncovered lines/branches after initial recording and synthesizes targeted follow-up scenarios automatically.
- **Coverage-Guided Minimization, Scopes & Interactive Review**: Minimizes staged contracts via in-process greedy set-cover (PCOV + optional targeted Xdebug `--branch-exact` for PHP intra-line branches; V8 Inspector for JS/TS) with duplicate-exception collapsing, per-folder `[[scopes]]` budgets (`smoke` / `standard` / `exhaustive` / `disabled`), git-diff scoping (`--changed-since`), compact `clinch review` tables, and `clinch approve --interactive`.
- **Bootstrap Seeding & Missing-Module Auto-Stubbing**: Automatically harvests env vars/constants and stubs unavailable runtime dependencies (`ModuleStubber` for JS/TS, fallback autoloader for PHP) when targets run inside isolated repositories.
- **Non-Destructive Scenario Merger**: Preserves curated developer scenarios (`locked: true`), flags contract drift (`stale: true`), and safely merges generated test cases.
- **Isolated Sandbox & Staged Recording**: Executes real targets in an isolated subprocess (redirecting `TMPDIR` to a fresh temp directory, blocking proxy env vars, and enforcing execution timeouts) to stage recorded outcomes in `*.clinch.staging.json` prior to approval.
- **Runner Bridges & Native Test Suite Generation**: Scaffolds thin runner bridges (`clinch sync-tests`) **or** standalone native test files (`clinch export-tests`, `--native`, `--emit-tests`) for **PHPUnit** (10+ & legacy), **Vitest**, **Jest** (TS/JS), and **`node --test`**.

## Future Plans
- **Support for more languages**: Currently I have plans for e.g. Python, Java, Go, and C#, though other languages are possible as well as long as they can be integrated using RPC.
- **Package Registry Distribution**: Publish `@clinch/jest` to npm, `clinch/phpunit` to Packagist, and `clinch-cli` to crates.io alongside pre-built GitHub Release binaries.
- **Configurable Builds**: Including full static analyzers (`mago`, `oxc`) to build the ASTs Clinch requires increases the binary size unnecessarily, especially as more languages are added. Gating target ecosystems behind Cargo feature flags before building allows big size and compile-time reductions by omitting unused analyzers.

## Architecture Overview

```text
.
├── schema/
│   └── scenario.v1.schema.json       # JSON Schema definition (v1.0)
├── crates/
│   ├── clinch-core/                # IR, SymbolicSolver, ProjectIndex, ScenarioMerger, DependencyGraph, Scaffolder, TestSuiteGenerator
│   ├── clinch-proto/               # JSON-RPC 2.0 protocol types (`ping`, `extract_file`, `IndexedMetadata`)
│   ├── clinch-sandbox/             # OS sandbox runner & StagingManager lifecycle
│   ├── clinch-ts-precheck/         # Built-in JS/TS extractor (oxc_parser + oxc_semantic + CFG)
│   ├── clinch-php-extractor/       # Built-in PHP extractor (mago-syntax + mago-names + return-only mago-analyzer)
│   └── clinch-cli/                 # Main CLI binary (`clinch`)
├── adapters/
│   ├── extractors/
│   │   ├── ts-extractor/             # External JSON-RPC 2.0 TypeScript Compiler API worker
│   │   └── phpstan-extractor/        # External JSON-RPC 2.0 PHP / PHPStan worker
│   └── hydrators/
│       ├── jest-clinch/            # Runtime hydrator, mock binder, SeamController & ModuleStubber (@clinch/jest)
│       └── phpunit-clinch/         # Runtime hydrator, mock binder, SeamController & missing-class fallback autoloader
├── conformance/
│   ├── core/                         # 32 reference contract specs (conformance/core/01..32)
│   └── profiles/                     # Language-specific profile fixtures (PHP & TS)
├── tests/fixtures/                   # Zero-dependency polyglot E2E fixture projects (js-esm, php-basic, ts-advanced)
└── .github/workflows/                # CI (`ci.yml`) and 5-target release pipeline (`release.yml`)
```

---

## Installation

Download a pre-built binary for Linux, macOS, or Windows from [GitHub Releases](https://github.com/theokrammer/clinch/releases), or install from source with Cargo:

```bash
cargo install --locked --git https://github.com/theokrammer/clinch clinch-cli
```

To build locally from a cloned checkout:

```bash
cargo build --release
# Binary is at ./target/release/clinch
```

---

## Workflows

```mermaid
flowchart TD
    Init["1. Setup: clinch init\n(creates clinch.toml & vendored hydrators)"]
    Sync["clinch sync-tests\n(scaffolds runner bridge)"]
    GenRec["2. Generate & Record:\nclinch generate --record\n(or --coverage-guided / --changed-since main)"]

    Init --> Sync --> GenRec

    FastApprove["Fast baseline:\nclinch approve"]
    Review["Curated review:\nclinch review\n(inspect *.clinch.staging.json)"]
    EditApprove["clinch approve --interactive\n(drop / restore / lock) or edit *.clinch.json"]

    GenRec -->|"Fast path"| FastApprove
    GenRec -->|"Manual review path"| Review --> EditApprove

    Verify["3. Verify contracts:\nclinch verify\n(CI gate: no pending staging or stale drift)"]
    Test["4. Run & measure coverage:\nclinch test\n(--branch-coverage / --no-coverage)"]

    FastApprove --> Verify
    EditApprove --> Verify
    Verify --> Test

    Export["Optional standalone suites:\nclinch export-tests\n(or sync-tests --native)"]
    NativeTest["clinch test --native\n(or run PHPUnit / Vitest / Jest directly)"]

    Verify -.->|"No bridge needed"| Export --> NativeTest
```

1. **Fast baseline & coverage**: `clinch init` → `clinch sync-tests` → `clinch generate --record` → `clinch approve` → `clinch verify` → `clinch test`
2. **Review, edit & lock**: `clinch generate --record` → `clinch review` → `clinch approve --interactive` (or manually edit `*.clinch.json` / set `locked: true`) → `clinch verify` → `clinch test`
3. **Incremental updates**: Replace step 2 with `clinch generate --changed-since main --with-dependents --record` (or `clinch record` for a non-destructive refresh).
4. **Standalone native suites (optional)**: `clinch export-tests` → `clinch test --native`.

---

## CLI Usage & Commands

### `clinch init`

Detects project ecosystems (PHP and/or TypeScript/JavaScript), autodetects source roots and test frameworks, generates `clinch.toml`, and scaffolds `tests/scenarios`.

| Option | Default | Description |
| --- | --- | --- |
| `--vendor` | *(default mode)* | Uses self-contained offline hydrators scaffolded under `tests/_clinch/{php,js}` (no Composer or npm registry dependency required). Re-running bare `clinch init` preserves an existing `package_manager` setting unless `--vendor` is passed. |
| `--package-manager` | `false` | Sets `hydrator_install = "package_manager"` so bridges import `@clinch/jest` or `clinch/phpunit` instead of vendored files. |

```bash
clinch init
clinch init --package-manager
```

---

### `clinch generate`

Runs the 2-pass extraction + symbolic solving pipeline over configured `source_roots`, merges scenarios non-destructively into `tests/scenarios/`, and optionally records, runs coverage-guided synthesis, or emits native test suites.

| Option | Default | Description |
| --- | --- | --- |
| `--force` | `false` | Overwrite unlocked generated scenarios (`locked: false`). |
| `--force-all` | `false` | Overwrite all scenarios, including `locked: true` developer assertions. |
| `--record` | `false` | Execute scenarios in the isolated sandbox and stage real outcomes into `*.clinch.staging.json`. |
| `--non-interactive` | `false` | Accepted for CI/CD scripting compatibility (currently a no-op; `generate` never prompts interactively). |
| `--include <PATH>` | *(none)* | Restrict generation to matching path prefixes or globs (repeatable). |
| `--exclude <PATH>` | *(none)* | Exclude files matching path prefixes or globs (repeatable). |
| `--coverage-guided` | `false` | Run iterative coverage-guided scenario synthesis after recording (implies `--record`). |
| `--max-iterations <N>` | `2` | Maximum coverage-guided feedback iterations (used with `--coverage-guided`). |
| `--no-minimize` | `false` | Disable coverage-based greedy set-cover minimization during recording. |
| `--branch-exact` | `false` | Run targeted filtered Xdebug branch verification on ambiguous PCOV intra-line branch targets (PHP). |
| `--changed-since <GIT_REF>` | *(none)* | Scope generation and recording to files changed since `<GIT_REF>` (plus dirty working-tree files), keeping full-repo Pass 1 cross-file indexing. |
| `--with-dependents` | `false` | Include transitive SCC dependents when using `--changed-since`. |
| `--emit-tests` | `false` | Emit standalone native test suite files directly from IR scenarios. |
| `--output-dir <DIR>` | `tests/generated` | Output directory for generated native test suites (used with `--emit-tests`). |

```bash
clinch generate
clinch generate --include "src/Domain/*" --exclude "**/*Legacy*"
clinch generate --changed-since main --with-dependents --record
clinch generate --force-all --record --branch-exact
clinch generate --force-all --record --coverage-guided --max-iterations 2
clinch generate --emit-tests --output-dir tests/generated
```

---

### `clinch record`

Shortcut for non-destructive `clinch generate --record`: refreshes extraction and non-destructively merges IR before recording execution outcomes into `*.clinch.staging.json`.

| Option | Default | Description |
| --- | --- | --- |
| `--non-interactive` | `false` | Accepted for CI/CD scripting compatibility (currently a no-op; `record` never prompts interactively). |
| `--coverage-guided` | `false` | Run iterative coverage-guided scenario synthesis after recording. |
| `--max-iterations <N>` | `2` | Maximum coverage-guided feedback iterations. |
| `--no-minimize` | `false` | Disable coverage-based greedy set-cover minimization during recording. |
| `--branch-exact` | `false` | Run targeted filtered Xdebug branch verification on ambiguous PCOV intra-line branch targets (PHP). |

```bash
clinch record
clinch record --non-interactive --coverage-guided --max-iterations 3
```

---

### `clinch sync-tests`

Scaffolds or updates native test runner bridge files at each language's configured `bridge_file` path (using `tests/_clinch/` when `hydrator_install = "vendor"`), for example:
- `tests/clinch.bridge.test.ts` / `tests/clinch.bridge.test.js` (Vitest / Jest) or `tests/clinch.bridge.test.mjs` (`node --test`)
- `tests/ClinchBridgeTest.php` (PHPUnit)

| Option | Default | Description |
| --- | --- | --- |
| `--native` | `false` | Also generate standalone native test suite files directly from IR scenarios. |
| `--output-dir <DIR>` | `tests/generated` | Output directory for generated native test suites (used with `--native`). |

```bash
clinch sync-tests
clinch sync-tests --native --output-dir tests/generated
```

---

### `clinch export-tests`

Generates standalone, human-readable native test suite files (names, inputs, stubs/mocks, and assertions derived directly from `*.clinch.json` IR scenarios) with no dependency on the bridge runner.

| Option | Default | Description |
| --- | --- | --- |
| `--output-dir <DIR>` | `tests/generated` | Output directory for generated test suite files. |
| `--framework <FRAMEWORK>` | *(auto-detected)* | Override target framework: `phpunit`, `phpunit-legacy`, `vitest`, `jest`, `jest-ts`, `jest-js`, `node`. |
| `--include <PATH>` | *(none)* | Restrict export to matching path prefixes or globs (repeatable). |

```bash
clinch export-tests
clinch export-tests --framework vitest --output-dir tests/generated --include "src/auth/*"
```

---

### `clinch verify`

Verifies scenario integrity across `project.scenario_dir` (and `conformance/` if present) in CI/CD pipelines. Exits with a non-zero status code if pending `.clinch.staging.json` files or unresolved `stale: true` assertions exist. Takes no options.

```bash
clinch verify
```

---

### `clinch review`

Displays a compact, read-only per-target summary table of pending `*.clinch.staging.json` scenarios (status, inputs → expected outcome, marginal `+L/+B` coverage, and tags).

| Option | Default | Description |
| --- | --- | --- |
| `--file <PATH>` | *(all staged files)* | Optional path to a specific `.clinch.staging.json` or `.clinch.json` file to review. |

```bash
clinch review
clinch review --file tests/scenarios/OrderService.clinch.json
```

---

### `clinch approve`

Merges verified staged recordings (`*.clinch.staging.json`) back into primary `*.clinch.json` files (`mode: "recorded"`), drops pruned redundant scenarios alongside unused fixtures, and removes processed staging files.

| Option | Default | Description |
| --- | --- | --- |
| `--file <PATH>` | *(all staged files)* | Optional path to a specific `.clinch.staging.json` or `.clinch.json` file to approve. |
| `-i`, `--interactive` | `false` | Interactive staging-file review (`a`pprove/`s`kip the file, `d`rop/`r`estore/`l`ock/`i`nspect scenarios by row ID, `q`uit). |

```bash
clinch approve
clinch approve --interactive
clinch approve --file tests/scenarios/OrderService.clinch.json
```

---

### `clinch test`

Runs only the Clinch-generated test suite (bridge or exported native suites) via the project's detected or configured test runner with ephemeral coverage configuration and terminal coverage output, leaving project runner configs untouched. Works with or without a `clinch.toml` file.

| Option | Default | Description |
| --- | --- | --- |
| `--no-coverage` | `false` | Disable code coverage collection. |
| `--native` | `false` | Run exported standalone native test suites instead of the bridge test. |
| `--native-dir <DIR>` | `tests/generated` | Directory containing exported native test suites (used with `--native`). |
| `--lang <LANG>` | *(auto-detected)* | Restrict execution to a specific language (`php`, `typescript`). |
| `--php-driver <DRIVER>` | `auto` | PHP coverage driver: `auto` (`pcov` then `xdebug`), `pcov`, or `xdebug`. |
| `--branch-coverage` | `false` | Enable PHP branch/path coverage (uses Xdebug `--path-coverage`). |
| `--file <PATH>` | *(all files)* | Run only scenarios from a specific scenario file (sets `CLINCH_FILE`). |
| `--index <N>` | *(all indices)* | Run only a specific 0-based scenario index within `--file` (sets `CLINCH_INDEX`). |

```bash
clinch test
clinch test --branch-coverage
clinch test --file tests/scenarios/Route.clinch.json --index 0
clinch test --native --no-coverage
```

---

### `clinch doctor`

Inspects the workspace toolchain, configuration, bridges, vendored hydrators, and coverage drivers, printing `[OK]`, `[WARN]`, and `[ERROR]` diagnostics with concrete `Fix:` commands (auto-detecting `pnpm` / `yarn` / `npm` and `composer`). Works with or without a `clinch.toml` file, and exits non-zero if any `[ERROR]`-level check fails (warnings exit `0`). Lightweight pre-flight checks also run automatically before `clinch test` and `clinch record`.

Checks performed:
- **Project**: `clinch.toml` presence, `scenario_dir` counts (scenario files, targets, and skipped scenarios), configured bridge files, and vendored hydrators under `tests/_clinch/` (`autoload.php` for PHP; `index.js` + `index.d.ts` for JS/TS).
- **PHP**: `php` CLI binary, `vendor/bin/phpunit` (or global `phpunit` + major version), `pcov` / `xdebug` coverage extensions, and detection of `process_isolation: true` (`exit`/`die`) targets.
- **TypeScript / JavaScript**: `node` binary, local runner (`vitest`, `jest`, or built-in `node`), unlinked `node_modules/.pnpm` installs, Vitest coverage plugin presence & major-version parity (`vitest` vs `@vitest/coverage-v8` / `@vitest/coverage-istanbul`), `ts-jest` presence when referenced in Jest configs, and `tests/_clinch/js/index.d.ts` presence for strict `tsconfig.json` projects without `allowJs: true`.

| Option | Default | Description |
| --- | --- | --- |
| `--json` | `false` | Output a machine-readable JSON report (`{ "checks": [{ "scope", "check", "status", "message", "fix"? }] }`). |

```bash
clinch doctor
clinch doctor --json
```

---

### Runtime Environment Variables

| Variable | Description |
| --- | --- |
| `CLINCH_PHP_ANALYZER=0` | Disables return-type inference via `mago-analyzer` during PHP extraction (enabled by default). |
| `CLINCH_FILE=<PATH>` | Filters bridge runners (PHPUnit, Vitest, Jest, `node --test`) and standalone runners to a single `*.clinch.json` scenario file. |
| `CLINCH_FILES=<PATH>` | Path to a newline-delimited manifest of scenario files to run (takes precedence over `CLINCH_FILE`). |
| `CLINCH_INDEX=<N>` | Filters bridge execution to a single 0-based scenario index (for targeted debugging). |
| `CLINCH_RECORD=1` | Enables staging/recording mode (`*.clinch.staging.json`) when invoking a bridge runner directly outside `clinch record`. |
| `CLINCH_JS_HYDRATOR=<PATH>` | Fallback hydrator entrypoint path used by the `node --test` bridge if resolving `tests/_clinch/js` or `@clinch/jest` fails. |
| `CLINCH_NO_MODULE_STUBS=1` | Disables automatic missing-module stubbing (`ModuleStubber`) in the JS/TS runtime hydrator. |
| `CLINCH_EXTRACTORS_DIR=<PATH>` | Search directory for external JSON-RPC extractor workers (`rpc:<name>`). |

---

## Configuration (`clinch.toml`)

```toml
[project]
scenario_dir = "tests/scenarios"
hydrator_install = "vendor" # or "package_manager"
deduplicate_fixtures = true
canonical_sort = true

[solver]
max_depth = 4
max_loop_unroll = 2
# profile = "standard"             # smoke | standard | exhaustive | disabled
# max_scenarios_per_target = 28

[minimization]
enabled = true
php_driver = "pcov"                # pcov | hybrid | none
inline_branch_tiebreak_cap = 3

[sandbox]
mode = "os_native"
timeout_ms = 10000                 # floored at 600000 during `record` / 180000 during `--coverage-guided`
block_network = true               # blocks network access via proxy env vars
allow_temp_fs_only = true          # redirects TMPDIR/TEMP/TMP to an isolated temp directory

[languages.php]
source_roots = ["src"]
extractor = "builtin:mago"         # or "rpc:..." / "external:..."
test_framework = "phpunit"
bridge_file = "tests/ClinchBridgeTest.php"
# Optional overrides:
# include_paths = []
# exclude_paths = []
# extensions = []
# record_command = "..."
# coverage_command = "..."
# coverage_format = "clover"       # clover | lcov | istanbul | json

[languages.typescript]
source_roots = ["src"]
tsconfig = "tsconfig.json"
extractor = "builtin:oxc"          # or "rpc:..." / "external:..."
test_framework = "vitest"          # vitest | jest | node
bridge_file = "tests/clinch.bridge.test.ts"

# Optional per-directory solver & minimization overrides (last-match-wins):
# [[scopes]]
# paths = ["src/Domain/**"]
# profile = "exhaustive"           # smoke | standard | exhaustive | disabled
# max_scenarios = 40
# minimize = true                  # required to keep minimization enabled with "exhaustive" (defaults to false)
# php_driver = "hybrid"
#
# [[scopes]]
# paths = ["src/DTO/**"]
# profile = "smoke"
```

### `[solver]` Parameters

`max_depth` and `max_loop_unroll` apply globally across targets (they are not overridden per `[[scopes]]`).

| Parameter | Default | Effective Range | Summary |
| --- | --- | --- | --- |
| `max_depth` | `4` | `1`–`16` *(clamped)* | Caps recursive synthesis depth for nested objects, collections, and callbacks (with cycle detection). |
| `max_loop_unroll` | `2` | `0`–`3` *(clamped)* | Controls empty and multi-element collection scenarios for loop coverage. |

#### `max_depth`

Limits how many levels deep the symbolic solver recurses when constructing nested composite inputs.

- **What counts as a nesting level**:
  - Constructor or static-factory arguments of a concrete class (`$ctor` / `$factory`)
  - Mutator setup call arguments (`$setup_calls`) on alternative DTOs (only emitted when `depth + 1 < max_depth`)
  - Concrete implementers resolved for an interface
  - Element types inside typed arrays/collections (`T[]`, `Array<T>`, `list<T>`, `ReadonlyArray<T>`, union arrays) and variadic parameters
  - Return values synthesized for typed callbacks/closures
- **Cycle detection & depth fallback**: Active-path cycle detection stops self-referential and mutually recursive classes immediately (returning `null`, or `AutoMock` for cyclic interface implementers) without blocking sibling reuse of the same class. Once `max_depth` is reached on non-cyclic graphs, further composite synthesis falls back to `null`, while primitives (`int`/`number`, `float`, `string`, `bool`, `null`/`void`/`mixed`), literal unions, enums, and discriminated unions are always resolved regardless of depth.
- **Clamping & tuning**: Values are clamped to `1`–`16` (`0` still allows top-level object synthesis, and `16` acts as a safety ceiling). Keep `4` for most object-oriented codebases; raise it (e.g. `6`–`8`) for deeply layered domain models or wrapper chains, or lower it (`1`–`3`) for flatter fixtures.

#### `max_loop_unroll`

Controls whether and how many elements the solver generates for loop-coverage scenarios (`*_loop_empty` and `*_loop_multi`, tagged `["loop_unroll", "branch_coverage"]`).

- **When it applies**: Triggers on the first parameter of a target that either has a collection type (`T[]`, `Array<T>`, `list<T>`, `ReadonlyArray<T>`, `array`, `iterable`, `Set<T>`, `Map<K, V>`) or was tagged with a `loop_iter` constraint by the extractor (e.g. iterated via `foreach`, `for...of`, `< param.length`, or `.forEach`/`.map`/`.filter`/`.reduce`, excluding strings). Skipped under `profile = "smoke"`.
- **Values & behavior**:
  - `0` or `1`: Disables loop-unroll scenario generation.
  - `2` *(default)*: Emits an empty collection scenario (`0` elements) and a 2-element collection scenario (`[]` + 2 distinct elements where possible) to cover zero-iteration and multi-iteration paths.
  - `3` *(or higher, clamped to `3`)*: Emits an empty collection scenario and a 3-element collection scenario (note: `Map<K, V>` currently caps at 2 entries).
- **Tuning**: Keep `2` for most codebases; set `3` if loops have distinct behavior on a third iteration (e.g., first/middle/last logic), or `0`/`1` to reduce generated scenario count on collection-heavy APIs.

---

## Benchmarks

Verified across 13 open-source PHP and JS/TS repositories comparing unminimized generation (`--no-minimize`) against minimized contract suites (PHP: `--branch-exact` hybrid PCOV + targeted Xdebug; JS/TS: default V8 Inspector minimization). PHP coverage is measured with Xdebug `--path-coverage` (`Lines`, `Branches`, `Paths`); JS/TS coverage is measured with V8 or Istanbul (`Lines`, `Branches`, `Funcs`).

| Project | Lang / Coverage | Scenarios (Kept / Total) | Lines *(Δ)* | Branches *(Δ)* | Paths / Funcs |
| --- | --- | --- | --- | --- | --- |
| `router` | PHP · Xdebug | `192 / 444` (`-56.8%`) | `70.93%` (`0.00%`) | `83.68%` (`-0.42%`) | `23.14%` Paths |
| `brick-money` | PHP · Xdebug | `609 / 1,313` (`-53.6%`) | `53.57%` (`0.00%`) | `59.38%` (`0.00%`) | `5.67%` Paths |
| `ramsey-uuid` | PHP · Xdebug | `550 / 1,272` (`-56.8%`) | `56.57%` (`-0.29%`) | `61.54%` (`-0.46%`) | `28.26%` Paths |
| `league-uri` | PHP · Xdebug | `1,070 / 2,389` (`-55.2%`) | `40.39%` (`-0.08%`) | `57.18%` (`-0.88%`) | `4.73%` Paths |
| `symfony-string` | PHP · Xdebug | `450 / 802` (`-43.9%`) | `58.84%` (`0.00%`) | `51.52%` (`-0.05%`) | `1.02%` Paths |
| `symfony-http-foundation` | PHP · Xdebug | `1,540 / 3,847` (`-60.0%`) | `54.17%` (`+0.05%`) | `51.38%` (`+0.18%`) | `0.92%` Paths |
| `nanoid` | JS · V8 | `26 / 47` (`-44.7%`) | `98.66%` (`0.00%`) | `88.33%` (`0.00%`) | `100.00%` Funcs |
| `class-validator` | TS · Istanbul | `624 / 1,202` (`-48.1%`) | `91.83%` (`-0.45%`) | `72.15%` (`-1.57%`) | `93.58%` Funcs |
| `luxon` | JS · Istanbul | `675 / 1,090` (`-38.1%`) | `71.21%` (`0.00%`) | `58.78%` (`-0.05%`) | `78.12%` Funcs |
| `hono` | TS · V8 | `740 / 1,382` (`-46.5%`) | `46.09%` (`-0.11%`) | `28.57%` (`-0.20%`) | `55.61%` Funcs |
| `date-fns` | TS · V8 | `1,818 / 3,477` (`-47.7%`) | `36.14%` (`-0.03%`) | `49.73%` (`-0.19%`) | `46.33%` Funcs |
| `nest` | TS · V8 | `3,388 / 7,433` (`-54.4%`) | `51.40%` (`-0.03%`) | `37.04%` (`-0.16%`) | `57.96%` Funcs |
| `zod` | TS · V8 | `1,402 / 2,716` (`-48.4%`) | `66.15%` (`0.00%`) | `77.75%` (`-0.13%`) | `53.70%` Funcs |

---

## Development & Testing

Run all Rust test suites (unit, conformance, CLI pipeline, and offline polyglot E2E fixture tests):
```bash
cargo test --workspace
```

Build the release CLI binary (`./target/release/clinch`):
```bash
cargo build --release
```

Run PHP and JavaScript runtime adapter & JSON-RPC 2.0 worker tests:
```bash
php adapters/hydrators/phpunit-clinch/tests/hydrator_test.php
npm --prefix adapters/hydrators/jest-clinch test
npm --prefix adapters/extractors/ts-extractor test
php adapters/extractors/phpstan-extractor/tests/worker_test.php
```

---

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual-licensed as above, without any additional terms or conditions.
