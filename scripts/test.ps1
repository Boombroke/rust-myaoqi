$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$env:CARGO_HOME = Join-Path $root ".cargo"
$env:RUSTUP_HOME = Join-Path $root ".rustup"
$mingw = Join-Path $root "tools\winlibs\mingw64\bin"
$tmp = Join-Path $root "tools\tmp"
New-Item -ItemType Directory -Path $tmp -Force | Out-Null
$env:PATH = "$(Join-Path $env:CARGO_HOME 'bin');$mingw;D:\Git\cmd;$env:PATH"
$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = Join-Path $mingw "gcc.exe"
$env:TMP = $tmp
$env:TEMP = $tmp

Push-Location $root
try {
    $loader = & (Join-Path $PSScriptRoot "webview-loader.ps1")
    $env:PATH = "$loader;$env:PATH"
    & cargo test --workspace --offline --locked
    if ($LASTEXITCODE -ne 0) { throw "workspace tests failed: $LASTEXITCODE" }
} finally {
    Pop-Location
}
