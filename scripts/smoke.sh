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
# Pure Python WAV generation: no ffmpeg dependency (PART-09).
python3 - "$TMP/media/sine.wav" "$TMP/media/tone.wav" <<'PY'
import math, struct, sys, wave

def write_sine(path, hz, seconds, rate):
    frames = rate * seconds
    with wave.open(path, "wb") as handle:
        handle.setnchannels(2)
        handle.setsampwidth(2)
        handle.setframerate(rate)
        chunk = bytearray()
        for i in range(frames):
            sample = int(12000 * math.sin(2.0 * math.pi * hz * i / rate))
            chunk += struct.pack("<hh", sample, sample)
        handle.writeframes(bytes(chunk))

write_sine(sys.argv[1], 440.0, 14, 44100)
write_sine(sys.argv[2], 880.0, 6, 48000)
print("generated", sys.argv[1], sys.argv[2])
PY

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

if [ "${MOREMUSIC_SMOKE_AUDIO:-0}" = "1" ]; then
  step "reference capture"
  "$BIN" --capture "$TMP/media/sine.wav" | tee "$TMP/capture.txt"
  grep -Eq "^captured [1-9][0-9]* bins" "$TMP/capture.txt" || fail "no reference profile captured"
  python3 - "$MOREMUSIC_HOME/eq.json" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
profile = doc.get("referenceProfile") or doc.get("reference_profile")
assert profile and len(profile["frequencyData"]) > 0, profile
print("reference bins:", len(profile["frequencyData"]), "rate:", profile["sampleRate"])
PY
else
  step "reference capture (skipped)"
  echo "SKIP: reference capture needs a real audio output device; rerun with MOREMUSIC_SMOKE_AUDIO=1 to exercise it."
fi

echo
echo "smoke test ok"
