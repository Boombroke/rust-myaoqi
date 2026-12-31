param(
    [Parameter(Mandatory=$true)] [string]$Log,
    [string]$Output
)
# Whitelist numerical fields. Never export user IDs, URLs, packet bodies, or login details.
# Each record covers a rolling window. Counts overlap and must not be summed.
$ErrorActionPreference = 'Stop'
$columns = 't','focused','stage','connected','login_ui','headless','internal','output','quality','target','interp','n',
    'elapsed_ms','present_fps','output_fps','swf_fps','p95_ms','p99_ms','max_ms',
    'over_50_ms','over_100_ms','engine_work_p95_ms'
$rows = @(foreach ($line in [IO.File]::ReadLines((Resolve-Path -LiteralPath $Log).Path)) {
    if ($line -notmatch '^\d{4}-\d\d-\d\dT[\d:.]+Z \[INFO\] \[frame_pacing\] (.+)$') { continue }
    $parts = $Matches[1].Split(' ')
    $row = [ordered]@{}
    foreach ($part in $parts) {
        if ($part -cmatch '^([a-z0-9_]+)=([0-9]+(?:\.[0-9]+)?s?|\d+x\d+|true|false|Ready|Loading|Closed|Stopped|Failed|low|medium|high|best|none|high8x8|high16x16)$' -and $columns -contains $Matches[1]) {
            $row[$Matches[1]] = $Matches[2]
        }
    }
    if ($row.Contains('stage') -and $row.Contains('present_fps')) {
        [pscustomobject]$row | Select-Object -Property $columns
    }
})
if (!$rows.Count) { throw 'No pacing samples. Run the client with AOQI_FRAME_PACING=1.' }
if ($Output) {
    $rows | Export-Csv -LiteralPath $Output -Encoding UTF8 -NoClobber
}
$rows | Group-Object stage | Select-Object Name,Count
if (!($rows | Where-Object {
    $_.stage -eq 'Ready' -and $_.connected -eq 'true' -and $_.login_ui -eq 'false' -and $_.headless -eq 'false'
})) {
    Write-Warning 'No confirmed connected gameplay windows. Do not use these samples for gameplay acceptance.'
} else {
    Write-Host 'Ready means the SWF is loaded. Only a separately observed battle qualifies for battle measurements.'
}
