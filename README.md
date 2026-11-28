# Autotest

**Autotest** is a deterministic, language-agnostic contract testing engine. It combines AST/semantic static analysis, symbolic boundary solving, non-destructive scenario merging, and OS-sandboxed recording to generate, maintain, and export test suites for **TypeScript/JavaScript** and **PHP** projects.

---

## Key Features

- **Language-Agnostic Scenario Contracts**: Test cases are declarative JSON documents (`*.autotest.json`) conforming to [schema/scenario.v1.schema.json](schema/scenario.v1.schema.json).
- **Compiler-Backed AST & Semantic Extraction**:
  - **TypeScript / JavaScript**: Built-in [`oxc_parser` + `oxc_semantic` (with CFG)](crates/autotest-ts-precheck/src/lib.rs) extractor supporting ESM, CommonJS, TSX/JSX, JSDoc fallback, reachability pruning, compound MC/DC predicates, and transitive side-effect propagation.
  - **PHP**: Built-in [`mago-syntax` + `mago-names` + return-only `mago-analyzer`](crates/autotest-php-extractor/src/lib.rs) extractor supporting PHP 8.1+ constructor promotion, enums, `match` expressions, DNF types, Yoda guards, `match`/`preg_*` constraints, and return-type inference without clobbering `mixed` parameters.
- **Symbolic Boundary & Contract Solver**: Synthesizes boundary values, numeric intervals/comparisons, regex & counter-example samples, enum & literal-union variants, loop unrolls, relational/MC-DC cases, static factory & producer chains, higher-order returned-callable invocations, mock fixtures, metadata seeds, and runtime I/O seams.
- **Coverage-Guided Feedback Loop**: `--coverage-guided` measures uncovered lines/branches after initial recording and synthesizes targeted follow-up scenarios automatically.
- **Coverage-Guided Minimization, Scopes & Interactive Review**: Minimizes staged contracts via in-process greedy set-cover (PCOV + optional targeted Xdebug `--branch-exact` for PHP intra-line branches; V8 Inspector for JS/TS) with duplicate-exception collapsing, per-folder `[[scopes]]` budgets (`smoke` / `standard` / `exhaustive`), git-diff scoping (`--changed-since`), compact `autotest review` tables, and `autotest approve --interactive`.
- **Bootstrap Seeding & Missing-Module Auto-Stubbing**: Automatically harvests env vars/constants and stubs unavailable runtime dependencies (`ModuleStubber` for JS/TS, fallback autoloader for PHP) when targets run inside isolated repositories.
- **Non-Destructive Scenario Merger**: Preserves curated developer scenarios (`locked: true`), flags contract drift (`stale: true`), and safely merges generated test cases.
- **Isolated OS Sandbox & Staged Recording**: Executes real targets in a sandboxed subshell (blocking network, enforcing timeouts, isolating temp storage) to stage recorded outcomes in `*.autotest.staging.json` prior to approval.
- **Runner Bridges & Native Test Suite Generation**: Scaffolds thin runner bridges (`autotest sync-tests`) **or** standalone native test files (`autotest export-tests`, `--native`, `--emit-tests`) for **PHPUnit** (10+ & legacy), **Vitest**, **Jest** (TS/JS), and **`node --test`**.

---

## Architecture Overview

```text
.
├── schema/
│   └── scenario.v1.schema.json       # JSON Schema definition (v1.0)
├── crates/
│   ├── autotest-core/                # IR, SymbolicSolver, ProjectIndex, ScenarioMerger, DependencyGraph, Scaffolder, TestSuiteGenerator
│   ├── autotest-proto/               # JSON-RPC 2.0 protocol types (`ping`, `extract_file`, `IndexedMetadata`)
│   ├── autotest-sandbox/             # OS sandbox runner & StagingManager lifecycle
│   ├── autotest-ts-precheck/         # Built-in JS/TS extractor (oxc_parser + oxc_semantic + CFG)
│   ├── autotest-php-extractor/       # Built-in PHP extractor (mago-syntax + mago-names + return-only mago-analyzer)
│   └── autotest-cli/                 # Main CLI binary (`autotest`)
├── adapters/
│   ├── extractors/
│   │   ├── ts-extractor/             # External JSON-RPC 2.0 TypeScript Compiler API worker
│   │   └── phpstan-extractor/        # External JSON-RPC 2.0 PHP / PHPStan worker
│   └── hydrators/
│       ├── jest-autotest/            # Runtime hydrator, mock binder, SeamController & ModuleStubber (@autotest/jest)
│       └── phpunit-autotest/         # Runtime hydrator, mock binder, SeamController & missing-class fallback autoloader
├── conformance/
│   ├── core/                         # 32 reference contract specs (conformance/core/01..32)
│   └── profiles/                     # Language-specific profile fixtures (PHP & TS)
├── tests/fixtures/                   # Zero-dependency polyglot E2E fixture projects (js-esm, php-basic, ts-advanced)
└── .github/workflows/                # CI (`ci.yml`) and 5-target release pipeline (`release.yml`)
```

---

## CLI Usage & Commands

### `autotest init`

Detects project ecosystems (PHP and/or TypeScript/JavaScript), autodetects source roots and test frameworks, generates `autotest.toml`, and scaffolds `tests/scenarios`.

| Option | Default | Description |
| --- | --- | --- |
| `--vendor` | `false` | Sets `hydrator_install = "vendor"` and scaffolds self-contained offline hydrators under `tests/_autotest/{php,js}` (no Composer or npm dependency required). |

```bash
autotest init
autotest init --vendor
```

---

### `autotest generate`

Runs the 2-pass extraction + symbolic solving pipeline over configured `source_roots`, merges scenarios non-destructively into `tests/scenarios/`, and optionally records, runs coverage-guided synthesis, or emits native test suites.

| Option | Default | Description |
| --- | --- | --- |
| `--force` | `false` | Overwrite unlocked generated scenarios (`locked: false`). |
| `--force-all` | `false` | Overwrite all scenarios, including `locked: true` developer assertions. |
| `--record` | `false` | Execute scenarios in the OS sandbox and stage real outcomes into `*.autotest.staging.json`. |
| `--non-interactive` | `false` | Run without interactive prompts (recommended for CI/CD pipelines). |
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
autotest generate
autotest generate --include "src/Domain/*" --exclude "**/*Legacy*"
autotest generate --changed-since main --with-dependents --record
autotest generate --force-all --record --branch-exact
autotest generate --force-all --record --coverage-guided --max-iterations 2
autotest generate --emit-tests --output-dir tests/generated
```

---

### `autotest record`

Records execution outcomes for existing scenario files inside the OS sandbox into `*.autotest.staging.json` (shortcut for running the record/coverage phases without regenerating IR).

| Option | Default | Description |
| --- | --- | --- |
| `--non-interactive` | `false` | Run without interactive prompts (for CI/CD pipelines). |
| `--coverage-guided` | `false` | Run iterative coverage-guided scenario synthesis after recording. |
| `--max-iterations <N>` | `2` | Maximum coverage-guided feedback iterations. |
| `--no-minimize` | `false` | Disable coverage-based greedy set-cover minimization during recording. |
| `--branch-exact` | `false` | Run targeted filtered Xdebug branch verification on ambiguous PCOV intra-line branch targets (PHP). |

```bash
autotest record
autotest record --non-interactive --coverage-guided --max-iterations 3
```

---

### `autotest sync-tests`

Scaffolds or updates native test runner bridge files (using `tests/_autotest/` when `hydrator_install = "vendor"`):
- `tests/autotest.bridge.test.ts` (Vitest / Jest) or `tests/autotest.bridge.test.mjs` (`node --test`)
- `tests/AutotestBridgeTest.php` (PHPUnit)

| Option | Default | Description |
| --- | --- | --- |
| `--native` | `false` | Also generate standalone native test suite files directly from IR scenarios. |
| `--output-dir <DIR>` | `tests/generated` | Output directory for generated native test suites (used with `--native`). |

```bash
autotest sync-tests
autotest sync-tests --native --output-dir tests/generated
```

---

### `autotest export-tests`

Generates standalone, human-readable native test suite files (names, inputs, stubs/mocks, and assertions derived directly from `*.autotest.json` IR scenarios) with no dependency on the bridge runner.

| Option | Default | Description |
| --- | --- | --- |
| `--output-dir <DIR>` | `tests/generated` | Output directory for generated test suite files. |
| `--framework <FRAMEWORK>` | *(auto-detected)* | Override target framework: `phpunit`, `phpunit-legacy`, `vitest`, `jest`, `jest-ts`, `jest-js`, `node`. |
| `--include <PATH>` | *(none)* | Restrict export to matching path prefixes or globs (repeatable). |

```bash
autotest export-tests
autotest export-tests --framework vitest --output-dir tests/generated --include "src/auth/*"
```

---

### `autotest verify`

Verifies scenario integrity in CI/CD pipelines. Exits with a non-zero status code if pending `.autotest.staging.json` files or unresolved `stale: true` assertions exist. Takes no options.

```bash
autotest verify
```

---

### `autotest review`

Displays a compact, read-only per-target summary table of pending `*.autotest.staging.json` scenarios (status, inputs → expected outcome, marginal `+L/+B` coverage, and tags).

| Option | Default | Description |
| --- | --- | --- |
| `--file <PATH>` | *(all staged files)* | Optional path to a specific `.autotest.staging.json` or `.autotest.json` file to review. |

```bash
autotest review
autotest review --file tests/scenarios/OrderService.autotest.json
```

---

### `autotest approve`

Merges verified staged recordings (`*.autotest.staging.json`) back into primary `*.autotest.json` files (`mode: "recorded"`), drops pruned redundant scenarios alongside unused fixtures, and removes processed staging files.

| Option | Default | Description |
| --- | --- | --- |
| `--file <PATH>` | *(all staged files)* | Optional path to a specific `.autotest.staging.json` or `.autotest.json` file to approve. |
| `-i`, `--interactive` | `false` | Interactive per-target review (`a`pprove, `d`rop, `r`estore, `l`ock, `i`nspect, `s`kip, `q`uit). |

```bash
autotest approve
autotest approve --interactive
autotest approve --file tests/scenarios/OrderService.autotest.json
```

---

### Runtime Environment Variables

| Variable | Description |
| --- | --- |
| `AUTOTEST_PHP_ANALYZER=0` | Disables return-type inference via `mago-analyzer` during PHP extraction (enabled by default). |
| `AUTOTEST_FILE=<PATH>` | Filters PHPUnit or `node --test` bridge execution to a single `*.autotest.json` scenario file. |
| `AUTOTEST_INDEX=<N>` | Filters bridge execution to a single 0-based scenario index (for targeted debugging). |
| `AUTOTEST_JS_HYDRATOR=<PATH>` | Overrides the `@autotest/jest` hydrator entrypoint path loaded by bridge runners. |

---

## Configuration (`autotest.toml`)

```toml
[project]
scenario_dir = "tests/scenarios"
hydrator_install = "package_manager" # or "vendor"
deduplicate_fixtures = true
canonical_sort = true

[solver]
max_depth = 8
max_loop_unroll = 2
# profile = "standard"             # smoke | standard | exhaustive
# max_scenarios_per_target = 28

# [minimization]
# enabled = true
# php_driver = "pcov"              # pcov | hybrid | none

[sandbox]
mode = "os_native"
timeout_ms = 10000
block_network = true
allow_temp_fs_only = true

[languages.php]
source_roots = ["src"]
extractor = "builtin:mago"
fallback_extractor = "php:phpstan"
test_framework = "phpunit"
bridge_file = "tests/AutotestBridgeTest.php"
# Optional overrides:
# include_paths = []
# exclude_paths = []
# extensions = []
# record_command = "..."
# coverage_command = "..."
# coverage_format = "clover"

[languages.typescript]
source_roots = ["src"]
tsconfig = "tsconfig.json"
extractor = "node:ts-compiler-api" # or "builtin:oxc" / "rpc:..."
test_framework = "vitest"          # vitest | jest | node
bridge_file = "tests/autotest.bridge.test.ts"

# Optional per-directory solver & minimization overrides (last-match-wins):
# [[scopes]]
# paths = ["src/Domain/**"]
# profile = "exhaustive"
# max_scenarios = 40
# minimize = true
# php_driver = "hybrid"
#
# [[scopes]]
# paths = ["src/DTO/**"]
# profile = "smoke"
```

---

## Benchmarks

Verified across 13 open-source PHP and JS/TS repositories comparing unminimized generation (`--no-minimize`) against minimized contract suites (PHP: `--branch-exact` hybrid PCOV + targeted Xdebug; JS/TS: default V8 Inspector `--minimize`). PHP coverage is measured with Xdebug `--path-coverage` (`Lines`, `Branches`, `Paths`); JS/TS coverage is measured with V8 or Istanbul (`Lines`, `Branches`, `Funcs`).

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

Build the release CLI binary (`./target/release/autotest`):
```bash
cargo build --release
```

Run PHP and JavaScript runtime adapter & JSON-RPC 2.0 worker tests:
```bash
php adapters/hydrators/phpunit-autotest/tests/hydrator_test.php
npm --prefix adapters/hydrators/jest-autotest test
npm --prefix adapters/extractors/ts-extractor test
php adapters/extractors/phpstan-extractor/tests/worker_test.php
```

---

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT) at your option.
