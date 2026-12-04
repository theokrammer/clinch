---
name: testbench-coverage
description: "Run Clinch E2E regeneration, single-scenario debugging, and PHP/JS coverage benchmarks against .tmp-repos/. Don't use for standard cargo unit tests."
---

# Local Testbench (`.tmp-repos/`) & Coverage Baselines

See `references/testbench-repos.md` for the full 19-repo `.tmp-repos/` catalog.

## Standard End-to-End Regeneration Workflow

Run inside any target repo:

```bash
<clinch-repo>/target/release/clinch sync-tests
<clinch-repo>/target/release/clinch generate --force-all --record --coverage-guided
<clinch-repo>/target/release/clinch approve
<clinch-repo>/target/release/clinch verify
<clinch-repo>/target/release/clinch test
```

## Targeted `clinch test` Coverage Runs

Run only the generated Clinch suite with terminal coverage output without modifying project runner configs (replaces manual `/tmp/bench_configs/` setups, which are ephemeral across reboots):

```bash
<clinch-repo>/target/release/clinch test --file tests/scenarios/Route.clinch.json --index 0
<clinch-repo>/target/release/clinch test --branch-coverage
<clinch-repo>/target/release/clinch test --native --no-coverage
```

## Direct Runner Invocation

When debugging a single file or scenario index directly:

```bash
CLINCH_FILE=tests/scenarios/Route.clinch.json CLINCH_INDEX=0 vendor/bin/phpunit tests/ClinchBridgeTest.php
CLINCH_FILE=tests/scenarios/index.clinch.json CLINCH_INDEX=10 node --test tests/clinch.bridge.test.mjs
```

## Recommended PHP Coverage Workflow

- **Default dev loop → PCOV**: Use PCOV (`vendor/bin/phpunit --coverage-text ...`, no `--path-coverage`) for fast pass/fail verification, regression checks, and line/method coverage feedback in seconds.
- **Targeted branch work → scoped Xdebug**: When working on branch-sensitive solver/IR/extractor features (compound `&&`/`||` conditions, MC/DC, ternaries, `??` guards) where line coverage can stay flat while branch coverage moves, run Xdebug `--path-coverage` scoped to a single scenario file via `CLINCH_FILE=tests/scenarios/<File>.clinch.json` (or on small sentinels like `router`).
- **Final validation / baseline updates → full Xdebug `--path-coverage`**: Run the full-repo Xdebug pass only before locking in a milestone, updating baselines, or shipping major AST/IR/solver changes.

## Coverage Baselines

Minimized benchmark results across the 13 open-source PHP and JS/TS repos are tracked in `@README.md` (`#benchmarks`). Measure local `.tmp-repos/` repos via `<clinch-repo>/target/release/clinch test` (plus `--branch-coverage` for PHP Xdebug `--path-coverage`).
