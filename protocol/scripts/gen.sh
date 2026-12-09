#!/usr/bin/env bash
# Regenerates Kotlin and TypeScript types from protocol/schemas/subvisor-protocol.schema.json.
#
# One type per Rust type: export-schema writes ONE bundled schema in which every
# Rust type is a `$defs` entry and nested types are `$ref`s. Each entry is passed
# to quicktype as its own top-level type (`--src <bundle>#/$defs/<Name>`), so
# quicktype names it after the Rust type and shares it wherever it is referenced.
# (The previous one-schema-per-type layout gave each file its own copy of the
# types it used, and quicktype emitted structural duplicates such as
# AgentElement/AgentSummarySchema next to AgentSummary.)
#
# Names: `--acronym-style original` keeps `AgentIdParams`/`agentId` as in Rust.
# quicktype's Kotlin renderer still upper-cases an acronym that starts a type
# name (`RpcRequest` -> `RPCRequest`), so the Kotlin output is post-processed to
# restore the Rust names. Both outputs are then checked: their type names must
# be exactly the `$defs` names, or this script fails.
set -euo pipefail
cd "$(dirname "$0")/.."

HEADER='// GENERATED — do not edit. Source: daemon/crates/subvisor-protocol'
QT=./node_modules/.bin/quicktype
BUNDLE=schemas/subvisor-protocol.schema.json
KT=generated/kotlin/SubvisorProtocol.kt
TS=generated/ts/subvisor-protocol.ts

# Type names, sorted (locale-independent) so output is deterministic.
NAMES=()
while IFS= read -r n; do NAMES+=("$n"); done < <(
  node -e 'for (const k of Object.keys(require(process.argv[1]).$defs)) console.log(k)' "./$BUNDLE" | LC_ALL=C sort
)
SRCS=()
for n in "${NAMES[@]}"; do SRCS+=(--src "$BUNDLE#/\$defs/$n"); done

mkdir -p generated/kotlin generated/ts

prepend() {
  local file=$1 tmp
  tmp=$(mktemp)
  { printf '%s\n\n' "$HEADER"; cat "$file"; } > "$tmp"
  mv "$tmp" "$file"
}

# Fails unless the declared type names in $1 (extracted with the regex $2) are exactly NAMES.
check_names() {
  local file=$1 pattern=$2 expected actual
  expected=$(printf '%s\n' "${NAMES[@]}")
  actual=$(perl -ne "print \"\$1\\n\" if /$pattern/" "$file" | LC_ALL=C sort)
  if [ "$expected" != "$actual" ]; then
    echo "gen.sh: types in $file do not match the schema's \$defs:" >&2
    diff <(echo "$expected") <(echo "$actual") >&2 || true
    exit 1
  fi
}

"$QT" --src-lang schema --lang kotlin --framework kotlinx --package dev.subvisor.protocol \
  --acronym-style original -o "$KT" "${SRCS[@]}"
# RPCRequest -> RpcRequest (and rPCRequest -> rpcRequest in the usage comment).
perl -pi -e 's/\bRPC(?=[A-Z][a-z])/Rpc/g; s/\brPC(?=[A-Z][a-z])/rpc/g' "$KT"
check_names "$KT" '^(?:data|enum) class (\w+)'
prepend "$KT"

"$QT" --src-lang schema --lang typescript --just-types \
  --acronym-style original -o "$TS" "${SRCS[@]}"
check_names "$TS" '^export (?:interface|type|enum) (\w+)'
prepend "$TS"
