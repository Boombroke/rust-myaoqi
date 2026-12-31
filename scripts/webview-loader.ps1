# Resolve the exact GNU loader shipped by the locked dependency, never from PATH.
param([string]$Destination)
$ErrorActionPreference = "Stop"
$manifest = Join-Path (Split-Path -Parent $PSScriptRoot) 'Cargo.toml'
$metadata = & cargo metadata --format-version 1 --manifest-path $manifest --filter-platform x86_64-pc-windows-gnu --offline --locked
if ($LASTEXITCODE -ne 0) { throw "Failed to resolve WebView2 loader" }
$packages = @(($metadata | ConvertFrom-Json).packages | Where-Object { $_.name -eq 'webview2-com-sys' })
if ($packages.Count -ne 1) { throw "Expected a single webview2-com-sys package" }
$folder = Join-Path (Split-Path -Parent $packages[0].manifest_path) 'x64'
$dll = Join-Path $folder 'WebView2Loader.dll'
if (!(Test-Path -LiteralPath $dll -PathType Leaf)) { throw "Missing $dll" }
if ($Destination) {
    Copy-Item -LiteralPath $dll -Destination $Destination -Force
} else {
    $folder
}
