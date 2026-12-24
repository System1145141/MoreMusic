#!/usr/bin/env bash
# End-to-end CLI smoke test. No TTY needed: exercises selftest, scanning, EQ export/import
# and reference capture against a throwaway data directory.
set -euo pipefail

cd "$(dirname "$0")/.."
BIN="${BIN:-./target/debug/moremusic.exe}"
[ -x "$BIN" ] || BIN="./target/debug/moremusic"

TMP="$(mktemp -d)"
export MOREMUSIC_HOME="$TMP/home"
trap 'rm -rf "$TMP"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
step() { echo; echo "== $*"; }

step "version + selftest"
"$BIN" --version >/dev/null
"$BIN" --selftest | tee "$TMP/selftest.txt" >/dev/null
grep -q "31" "$TMP/selftest.txt" || fail "selftest did not report 31 bands"

step "generate test media"
mkdir -p "$TMP/media"
ffmpeg -v error -f lavfi -i "sine=frequency=440:duration=14" -ac 2 -ar 44100 "$TMP/media/sine.wav"
ffmpeg -v error -f lavfi -i "sine=frequency=880:duration=6" -ac 2 -ar 48000 "$TMP/media/tone.flac"

step "scan"
"$BIN" --scan "$TMP/media" | tee "$TMP/scan.txt"
grep -q "indexed 2" "$TMP/scan.txt" || fail "expected 2 indexed tracks"

step "eq export / import round-trip"
"$BIN" --export-eq "$TMP/eq1.json"
python - "$TMP/eq1.json" "$TMP/eq2.json" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
gains = doc.get("gains") or []
assert len(gains) == 31, f"expected 31 gains, got {len(gains)}"
doc["gains"][17] = 5.5   # 1000 Hz
doc["qValues"][17] = 2.0
json.dump(doc, open(sys.argv[2], "w", encoding="utf-8"))
print("gains[17] ->", doc["gains"][17])
PY
"$BIN" --import-eq "$TMP/eq2.json"
"$BIN" --export-eq "$TMP/eq3.json"
python - "$TMP/eq3.json" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
assert doc["gains"][17] == 5.5, doc["gains"][17]
assert abs(doc["qValues"][17] - 2.0) < 1e-6, doc["qValues"][17]
print("round-trip ok")
PY

step "list devices"
"$BIN" --list-devices | head -5

step "reference capture"
"$BIN" --capture "$TMP/media/sine.wav" | tee "$TMP/capture.txt"
grep -Eq "^captured [1-9][0-9]* bins" "$TMP/capture.txt" || fail "no reference profile captured"
python - "$MOREMUSIC_HOME/eq.json" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
profile = doc.get("referenceProfile") or doc.get("reference_profile")
assert profile and len(profile["frequencyData"]) > 0, profile
print("reference bins:", len(profile["frequencyData"]), "rate:", profile["sampleRate"])
PY

echo
echo "smoke test ok"
