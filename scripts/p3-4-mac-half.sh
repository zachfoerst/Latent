#!/usr/bin/env bash
# P3-4 Mac half of the Spec §2 acceptance walkthrough (steps 1–3 + share scaffolding).
# Physical iPhone steps remain manual — see docs/P3-4_CHECKLIST.md.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

RAW="${1:-}"
if [[ -z "$RAW" ]]; then
  echo "usage: $0 <path-to-raw-or-folder>" >&2
  echo "Runs: build syncd → import → share-all → export smoke → print serve/approve hints." >&2
  exit 2
fi

echo "== build latent-syncd =="
cargo build -p latent-syncd --release
B="$ROOT/target/release/latent-syncd"

echo "== import (no account) =="
"$B" import "$RAW"

echo "== share smart previews =="
"$B" share-all

echo "== Mac identity fingerprint (Keychain on macOS) =="
"$B" identity

TMP="$(mktemp -d "${TMPDIR:-/tmp}/latent-p3-4.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

echo "== list shared assets =="
"$B" assets | tee "$TMP/assets.txt" || true
ASSET="$(awk 'NF{print $1; exit}' "$TMP/assets.txt" || true)"

if [[ -n "${ASSET:-}" ]]; then
  echo "== full-res JPEG export smoke for $ASSET =="
  cargo run -q -p latent-cli -- export "$ASSET" -o "$TMP/out.jpg" || {
    echo "(latent-cli export skipped or failed; use Qt File → Export if needed)" >&2
  }
  ls -la "$TMP"/out.jpg 2>/dev/null || true
else
  echo "No shared asset listed; skip CLI export." >&2
fi

cat <<EOF

== next (manual / device) ==
1. Relaunch the desktop app; confirm catalog/edits persist (Spec step 3).
2. Start the LAN endpoint:
     $B serve
3. On the iPhone: pair, then sync. Approve with:
     $B approve <request-id> <six-digit-code>
4. Follow docs/P3-4_CHECKLIST.md for offline edit, matched-profile, and metrics.

EOF
