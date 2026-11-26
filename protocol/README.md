# protocol

Wire protocol artifacts shared by every Helm client (PLAN.md §4).

- `schemas/` — **generated** JSON Schemas. Source of truth is `daemon/crates/helm-protocol`. Regenerate with:
  ```sh
  cd daemon && cargo run -p helm-protocol --bin export-schema
  ```
  CI fails if these are stale.
- `fixtures/` — golden examples. Every `event.*.json` must round-trip through the Rust, Kotlin and TS types.
