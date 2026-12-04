---
trigger: model_decision
description: "Apply when editing crates/clinch-php-extractor (Mago PHP AST, constraints, metadata, or analyzer). Don't use for PHP runtime hydrator edits."
---

# PHP Extractor (Mago) Pitfalls

- `mago-analyzer` (`crates/clinch-php-extractor/src/analyzer.rs`) is gated by `CLINCH_PHP_ANALYZER != "0"` and runs **strictly for missing/`mixed` return types** — never overwrite `mixed` parameters (which preserves `type_guard:` and `nullable_guard` contrast generation in `SymbolicSolver`).
- Never insert function parameters into `LexicalScope::shadowed` on same-scope reassignment (e.g. `$urn = match (true) { ... };`) — reserve shadowing for closure/arrow-function boundaries.
- Prioritize `clinch_core::project_index::sample_from_regex(&pat)` before `synthesize_simple_regex_sample` so `/x` extended regexes with `# comments` and `\A` anchors synthesize valid samples cleanly.
- Guard `$param->prop` `prop:` / `prop_nullish:` constraints with `is_php_object_prop_target` (`mixed`/`object`/`stdClass`), while emitting `prop:` on `$param['key']` for `array`/`iterable`/`mixed` and handling `??`/`??=`.
- Guard PHPDoc `@param` overrides of native `array`/`mixed`/`iterable` with `dt.contains("[]") || dt.contains('<') || dt.contains('\\')` so typedef aliases like `@param InputComponentMap` do not turn native arrays into mocks.
- Merge `__construct` body `param_constraints` into `constructor_params`, strip `...` on variadics (tag `"variadic"`), and in `resolve_type_str`, only expand types present in `use_map` (`ProjectIndex::short_name_map` and `ClinchHydrator.php` resolve un-imported short names).
