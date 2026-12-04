# protocol

Wire protocol artifacts shared by every Helm client (PLAN.md §4).

- `schemas/helm-protocol.schema.json` — **generated** JSON Schema bundle: every Rust type is a `$defs` entry under its Rust name, and nested types are `$ref`s (so codegen emits one type per Rust type). Source of truth is `daemon/crates/helm-protocol`. Regenerate with:
  ```sh
  cd daemon && cargo run -p helm-protocol --bin export-schema
  ```
  CI fails if these are stale.
- `fixtures/` — golden examples. Every `event.*.json` must round-trip through the Rust, Kotlin and TS types.

## Codegen (Kotlin + TypeScript)

`generated/kotlin/HelmProtocol.kt` (package `dev.helm.protocol`, kotlinx.serialization) and `generated/ts/helm-protocol.ts` (types only) are **generated** from the bundle with quicktype, one `--src <bundle>#/$defs/<Name>` per type; `scripts/gen.sh` fails if the generated type names differ from the `$defs` names. Do not edit them.

Flow when the protocol changes: edit the Rust types → `export-schema` (above) → `gen`:

```sh
npm --prefix protocol ci
npm --prefix protocol run gen
```

Commit the regenerated files. CI (`protocol-codegen`) fails if they are stale.
