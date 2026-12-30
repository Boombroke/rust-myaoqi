param(
    [Parameter(Mandatory=$true)] [string]$Swf,
    [ValidateSet("debug","release")] [string]$Profile = "release"
)
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
$bin = (Resolve-Path -LiteralPath (Join-Path $repo "target/x86_64-pc-windows-gnu/$Profile/aoqi-client.exe")).Path
$uri = [Uri]::new((Resolve-Path -LiteralPath $Swf).Path).AbsoluteUri
$root = Join-Path $repo ("tools\tmp\profiles-" + [guid]::NewGuid().ToString('N').Substring(0,8))
New-Item -ItemType Directory -Path $root | Out-Null
Write-Output $root
function Start-IsolationCheck([string]$Account, [string]$Tag, [int]$Duration) {
    $image = Join-Path $root "$Tag.png"
    $argsList = @("--root",('"{0}"' -f $root),"--account",$Account,"--swf-url",$uri,"--smoke-seconds",$Duration,"--smoke-screenshot",('"{0}"' -f $image))
    Start-Process -FilePath $bin -ArgumentList $argsList -PassThru -WindowStyle Hidden -RedirectStandardError (Join-Path $root "$Tag.err")
}
$first=Start-IsolationCheck "qa_one" "first" 11
$lock = Join-Path $root "data/profiles/qa_one/client.lock"
for ($i = 0; $i -lt 40 -and !(Test-Path -LiteralPath $lock); $i++) {
    Start-Sleep -Milliseconds 250
}
if ($first.HasExited -or !(Test-Path -LiteralPath $lock)) { throw "First client failed to acquire the profile" }
Start-Sleep -Milliseconds 500
$dup=Start-IsolationCheck "qa_one" "duplicate" 4
$second=Start-IsolationCheck "qa_two" "second" 6
foreach($process in @($first,$dup,$second)) { if(!$process.WaitForExit(30000)){throw "Timeout"}; $process.Refresh(); Write-Output ("Exit "+ $process.ExitCode) }
if ($first.ExitCode -ne 0 -or $dup.ExitCode -ne 1 -or $second.ExitCode -ne 0) { throw "Unexpected exit" }
foreach($file in "first.png","second.png","data/profiles/qa_one/client.lock","data/profiles/qa_two/client.lock"){if(!(Test-Path -LiteralPath (Join-Path $root $file))){throw "Missing $file"}}
if(Test-Path -LiteralPath (Join-Path $root "duplicate.png")){throw "Duplicate accepted"}
if (!(Select-String -LiteralPath (Join-Path $root 'duplicate.err') -Pattern 'lock acquisition failed' -Quiet)) {
    throw "Second client did not fail for the expected reason"
}
"PASS profiles"
