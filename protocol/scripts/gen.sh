#!/usr/bin/env bash
# Regenerates Kotlin and TypeScript types from protocol/schemas/*.schema.json.
set -euo pipefail
cd "$(dirname "$0")/.."

HEADER='// GENERATED — do not edit. Source: daemon/crates/helm-protocol'
QT=./node_modules/.bin/quicktype

# Sorted, locale-independent input list so output is deterministic.
SCHEMAS=()
while IFS= read -r f; do SCHEMAS+=("$f"); done < <(LC_ALL=C ls schemas/*.schema.json | LC_ALL=C sort)

mkdir -p generated/kotlin generated/ts

prepend() {
  local file=$1 tmp
  tmp=$(mktemp)
  { printf '%s\n\n' "$HEADER"; cat "$file"; } > "$tmp"
  mv "$tmp" "$file"
}

"$QT" --src-lang schema --lang kotlin --framework kotlinx --package dev.helm.protocol \
  -o generated/kotlin/HelmProtocol.kt "${SCHEMAS[@]}"
prepend generated/kotlin/HelmProtocol.kt

"$QT" --src-lang schema --lang typescript --just-types \
  -o generated/ts/helm-protocol.ts "${SCHEMAS[@]}"
prepend generated/ts/helm-protocol.ts
