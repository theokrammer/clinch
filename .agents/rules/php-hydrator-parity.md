---
trigger: model_decision
description: "Apply when editing adapters/hydrators/phpunit-clinch or debugging PHP record vs. PHPUnit replay parity. Don't use for Mago Rust extractor code."
---

# PHP Record vs. PHPUnit Replay Parity

- Standalone `run.php` uses `MockBinder::createDynamicMockInterface()`, while `vendor/bin/phpunit` uses `$testCase->createMock()`. Both must return `$this` for fluent `self`/`static` methods and validly initialized objects (via static factories or constructors) for final classes like `MatchingResult`.
- Never pass `newInstanceWithoutConstructor()` for classes with uninitialized `readonly` properties without invoking a constructor or factory.
- `MockBinder` must handle `BackedEnum` / `UnitEnum` with a real PHP `enum` stub (PHP forbids `class ... implements BackedEnum`).
- `RecorderHook::detectMockInterface` only treats `ClinchMock_` and `MockObject_` as type-only mocks (do **not** match `@anonymous`, which breaks anonymous-class tests).
- `RecorderHook` + `OutcomeAsserter` use `ClosureMarker` to compare objects containing `Closure` properties across record and replay.
- **Verification**: Always run `cargo build --release` after editing `adapters/hydrators/phpunit-clinch/` (embedded via `include_str!` in `crates/clinch-cli/src/lib.rs`), then run `php adapters/hydrators/phpunit-clinch/tests/hydrator_test.php`.
