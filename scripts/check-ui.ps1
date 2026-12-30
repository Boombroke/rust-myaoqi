param(
    [ValidateSet("debug","release")] [string]$Profile = "release",
    [string]$SwfUrl,
    [string]$Replay,
    [ValidateSet("dark","light","neon")] [string]$Theme = "dark"
)

# Only __ui__ switches are scheduled. No account, login or game commands.
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$bin = Join-Path $root "target\x86_64-pc-windows-gnu\$Profile\aoqi-client.exe"
if (!(Test-Path -LiteralPath $bin)) { throw "Missing $bin" }
$out = Join-Path $root ("tools\tmp\ui-{0}-{1}" -f $Theme, [guid]::NewGuid().ToString('N').Substring(0,8))
New-Item -Type Directory -Path $out | Out-Null
$tabs = "settings","resources","daily","queue","activity","battle","story","other"
$arguments = @("--root",$out,"--smoke-theme",$Theme,"--smoke-seconds","26","--smoke-screenshot",(Join-Path $out "main.png"))
if ($SwfUrl) { $arguments += @("--swf-url",$SwfUrl) }
if ($Replay) { $arguments += @("--smoke-replay",(Resolve-Path -LiteralPath $Replay).Path) }
$files = @("main.png")
$at = 8
foreach ($tab in $tabs) {
    $file = "tool-$tab.png"
    $files += $file
    $arguments += @("--smoke-xt","__ui__/tab_$tab@$at","--smoke-snap","$(Join-Path $out $file)@$at.6")
    $at += 2
}
Write-Host "QA $out"
& $bin @arguments | Out-Null
if ($LASTEXITCODE -ne 0) { throw "Client exited with $LASTEXITCODE" }
$log = Get-Content -LiteralPath (Join-Path $out "logs\aoqi.log") -Raw -Encoding UTF8
foreach ($tab in $tabs) {
    $expected = if ($tab -eq "settings") { "Accounts" } else { $tab }
    if ($log -notmatch "TOOL_SNAP tab=$expected .*tool-$tab\.png") { throw "Unexpected tab for $tab" }
}
$hashes = foreach ($file in $files) {
    $path = Join-Path $out $file
    $bytes = [IO.File]::ReadAllBytes($path)
    if ($bytes.Length -lt 1024 -or [BitConverter]::ToString($bytes,0,8) -ne "89-50-4E-47-0D-0A-1A-0A") {
        throw "Unexpected capture $path"
    }
    (Get-FileHash -LiteralPath $path).Hash
}
if (($hashes | Sort-Object -Unique).Count -ne $files.Count) { throw "Duplicate captures in $out" }
Write-Output $out
