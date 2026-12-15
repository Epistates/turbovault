#!/usr/bin/env bash
# cargo-audit can exit zero after failing to check registry yanks.
set -euo pipefail
log=$(mktemp)
trap 'rm -f "$log"' EXIT
for lock in Cargo.lock fuzz/Cargo.lock; do
  cargo fetch --locked --manifest-path "$(dirname "$lock")/Cargo.toml"
  cargo audit --deny warnings --file "$lock" 2>&1 | tee "$log"
  if grep -Eiq "(couldn't|could not) (check|update|open|lock|fetch)|failed to (fetch|update|download|open)|no such crate" "$log"; then
    echo "Incomplete registry coverage for $lock" >&2
    exit 1
  fi
done
