---
trigger: model_decision
description: "Apply when editing crates/clinch-ts-precheck (Oxc JS/TS extractor) or adapters/hydrators/jest-clinch (JS/TS runtime hydrator). Don't use for PHP code or Jest CLI config wrappers."
---

# JS/TS Extractor (Oxc) & Hydrator Pitfalls

- In `oxc_ast` 0.160, `Statement::ExportDeclaration` holds inline declarations (`export class` / `export function` / `export const`), whereas `Statement::ExportNamedDeclaration` has only `{ node_id, span, specifiers, export_kind }` (no `source` field; re-exports `export { Foo } from '...'` parse separately).
- Isolate nested `ArrowFunctionExpression` and `FunctionExpression` bodies in `semantic_constraints.rs` so inner `throws`, `inferred_return_type`, and non-arrow `this` property accesses do not leak into the enclosing method/function.
- Pass `in_branch_cond` cleanly so `handle_member_call` does not record throwing validation guards (`if (header.includes('bad_token')) throw ...`) into `struct_sample:`, and check `is_stmt_reachable` across second-pass relational/struct walkers.
- `MockBinder._createRecursiveProxy` must return `undefined` for `then`, `catch`, `finally`, `$$typeof`, `asymmetricMatch`, `toJSON`, and inspection symbols so `await mock` never hangs; keep `recursive: false` by default unless `{ recursive: true }` is passed by `ClinchHydrator`.
- `TargetInvoker._awaitWithTimeout(promise, 1500)` (across `setup_calls`, main invoke, `invoke_returned_args`, and `post_calls`) prevents unresolving stub callback promises from hanging Vitest/Jest while letting legitimate async calls complete.
- `SeamController.js` tracks `hadFetch` and runs `delete globalThis.fetch` on restore when `fetch` was absent (e.g. `jsdom`), so un-seamed `fetch()` calls aren't poisoned to `TypeError: fetch is not a function`.
- `RecorderHook._isOpaqueRuntimeObject` treats Generator objects (`util.types.isGeneratorObject`), random-hex mixin class names (`/^[0-9a-f]{12,}$/i`), and objects with nested function properties as opaque `'object'` (type-only). `jest-clinch/src/index.js` wraps `ctorArgs` hydration inside `try/catch`.
- **Verification**: Always run `cargo build --release` after editing `adapters/hydrators/jest-clinch/` (embedded via `include_str!` in `crates/clinch-cli/src/lib.rs`), then run `npm --prefix adapters/hydrators/jest-clinch test`.
