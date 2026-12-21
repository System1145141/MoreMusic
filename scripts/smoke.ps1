# End-to-end CLI smoke test for Windows PowerShell (mirrors scripts/smoke.sh).
$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot -Parent)
$bin = if (Test-Path "./target/debug/moremusic.exe") { "./target/debug/moremusic.exe" } else { "./target/debug/moremusic" }
$tmp = Join-Path $env:TEMP ("moremusic-smoke-" + [guid]::NewGuid().ToString("N"))
$env:MOREMUSIC_HOME = Join-Path $tmp "home"
New-Item -ItemType Directory -Force -Path (Join-Path $tmp "media") | Out-Null

function Step($name) { Write-Host ""; Write-Host "== $name" -ForegroundColor Cyan }
function Fail($msg) { Write-Host "FAIL: $msg" -ForegroundColor Red; exit 1 }

try {
  Step "version + selftest"
  & $bin --version | Out-Null
  $selftest = & $bin --selftest
  $selftest | Out-Host
  if (-not ($selftest -match "31")) { Fail "selftest did not report 31 bands" }

  Step "generate test media"
  & ffmpeg -v error -f lavfi -i "sine=frequency=440:duration=14" -ac 2 -ar 44100 (Join-Path $tmp "media/sine.wav")
  & ffmpeg -v error -f lavfi -i "sine=frequency=880:duration=6" -ac 2 -ar 48000 (Join-Path $tmp "media/tone.flac")

  Step "scan"
  $scan = & $bin --scan (Join-Path $tmp "media")
  $scan | Out-Host
  if (-not ($scan -match "indexed 2")) { Fail "expected 2 indexed tracks" }

  Step "eq export / import round-trip"
  $eq1 = Join-Path $tmp "eq1.json"
  & $bin --export-eq $eq1
  $doc = Get-Content $eq1 -Raw | ConvertFrom-Json
  if ($doc.gains.Count -ne 31) { Fail "expected 31 gains" }
  $doc.gains[17] = 5.5
  $doc.qValues[17] = 2.0
  $eq2 = Join-Path $tmp "eq2.json"
  $doc | ConvertTo-Json -Depth 8 | Set-Content $eq2 -Encoding utf8
  & $bin --import-eq $eq2
  $eq3 = Join-Path $tmp "eq3.json"
  & $bin --export-eq $eq3
  $back = Get-Content $eq3 -Raw | ConvertFrom-Json
  if ($back.gains[17] -ne 5.5) { Fail "gain did not round-trip" }
  if ([math]::Abs($back.qValues[17] - 2.0) -gt 1e-6) { Fail "Q did not round-trip" }
  Write-Host "round-trip ok" -ForegroundColor Green

  Step "reference capture"
  $capture = & $bin --capture (Join-Path $tmp "media/sine.wav")
  $capture | Out-Host
  if (-not ($capture -match "^captured [1-9][0-9]* bins")) { Fail "no reference profile captured" }

  Step "list devices"
  & $bin --list-devices | Select-Object -First 5 | Out-Host

  Write-Host ""
  Write-Host "smoke test ok" -ForegroundColor Green
}
finally {
  Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
