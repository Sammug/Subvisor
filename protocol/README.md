# protocol

Wire protocol artifacts shared by every Helm client (PLAN.md §4).

- `schemas/` — **generated** JSON Schemas. Source of truth is `daemon/crates/helm-protocol`. Regenerate with:
  ```sh
  cd daemon && cargo run -p helm-protocol --bin export-schema
  ```
  CI fails if these are stale.
- `fixtures/` — golden examples. Every `event.*.json` must round-trip through the Rust, Kotlin and TS types.

## Codegen (Kotlin + TypeScript)

`generated/kotlin/HelmProtocol.kt` (package `dev.helm.protocol`, kotlinx.serialization) and `generated/ts/helm-protocol.ts` (types only) are **generated** from `schemas/` with quicktype. Do not edit them.

Flow when the protocol changes: edit the Rust types → `export-schema` (above) → `gen`:

```sh
npx --yes pnpm@12.23.0 --dir protocol install
npx --yes pnpm@12.23.0 --dir protocol gen
```

(`pnpm --dir protocol gen` also works if pnpm is on your PATH; the version is pinned via `packageManager` in `package.json`.) Commit the regenerated files. CI (`protocol-codegen`) fails if they are stale.
