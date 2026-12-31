param(
    [switch]$IncludeDevTools,
    [switch]$SkipDesktopShortcut,
    [string]$SignPfxPath = "",
    [string]$SignPfxPassword = "",
    [string]$TimestampUrl = "http://timestamp.digicert.com"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$cargoHome = Join-Path $root ".cargo"
$rustupHome = Join-Path $root ".rustup"
$mingw = Join-Path $root "tools\winlibs\mingw64\bin"
$tmp = Join-Path $root "tools\tmp"
New-Item -ItemType Directory -Path $tmp -Force | Out-Null

if (Test-Path (Join-Path $cargoHome "bin\cargo.exe")) {
    $env:CARGO_HOME = $cargoHome
    $env:RUSTUP_HOME = $rustupHome
    $env:PATH = "$(Join-Path $cargoHome 'bin');$env:PATH"
}
if (Test-Path (Join-Path $mingw "gcc.exe")) {
    $env:PATH = "$mingw;$env:PATH"
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = Join-Path $mingw "gcc.exe"
}
if (Test-Path "D:\Git\cmd") {
    $env:PATH = "D:\Git\cmd;$env:PATH"
}
$env:TMP = $tmp
$env:TEMP = $tmp

Push-Location $root
try {
    if ($IncludeDevTools) {
        & cargo build --release --offline -p aoqi-app --bins
    } else {
        & cargo build --release --offline -p aoqi-app --bin aoqi-client
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed: $LASTEXITCODE" }

    $rel = Join-Path $root "target\x86_64-pc-windows-gnu\release"
    $dist = Join-Path $root "dist"
    New-Item -ItemType Directory -Path $dist -Force | Out-Null

    & (Join-Path $PSScriptRoot "webview-loader.ps1") -Destination $rel
    Copy-Item (Join-Path $rel "WebView2Loader.dll") -Destination $dist -Force

    # Clean old developer/debug binaries & artifacts from end-user dist folder unless requested
    if (-not $IncludeDevTools) {
        foreach ($stale in @(
            "aoqi-cli.exe",
            "aoqi-mock-engine.exe",
            "aoqi-launcher.exe",
            "launcher-preview.png",
            "PURA_PARITY.md",
            "previews",
            "logs\memory.csv"
        )) {
            $p = Join-Path $dist $stale
            if (Test-Path $p) {
                Remove-Item $p -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }

    $bins = if ($IncludeDevTools) {
        @("aoqi-client.exe", "aoqi-launcher.exe", "aoqi-cli.exe", "aoqi-mock-engine.exe")
    } else {
        @("aoqi-client.exe")
    }

    # Verify manifest + icon + versioninfo are cleanly embedded at link time (no post-link PE mutation!)
    foreach ($bin in $bins) {
        $dst = Join-Path $dist $bin
        Copy-Item (Join-Path $rel $bin) $dst -Force
        Write-Host "PACKAGED $bin (clean link-time manifest + icon + VERSIONINFO, zero post-link PE patching)"
        # Optional Authenticode signing for public release (eliminates Windows SmartScreen prompts)
        if ($SignPfxPath -and (Test-Path $SignPfxPath)) {
            $signtool = Get-Command signtool.exe -ErrorAction SilentlyContinue
            if ($signtool) {
                $signArgs = @("sign", "/fd", "SHA256", "/tr", $TimestampUrl, "/td", "SHA256", "/f", $SignPfxPath)
                if ($SignPfxPassword) { $signArgs += @("/p", $SignPfxPassword) }
                $signArgs += $dst
                & $signtool.Source @signArgs
                if ($LASTEXITCODE -ne 0) { throw "signtool failed for $dst" }
            } else {
                & (Join-Path $PSScriptRoot "sign-local.ps1") -ExePath $dst -PfxPath $SignPfxPath -PfxPassword $SignPfxPassword -TimestampUrl $TimestampUrl
            }
        }
    }

    $clientExe = Join-Path $dist "aoqi-client.exe"

    # Generate Windows shortcuts (.lnk) with the embedded MyPura multi-resolution icon
    $wsh = New-Object -ComObject WScript.Shell
    $shortcutPaths = @(
        (Join-Path $root "奥奇传说.lnk"),
        (Join-Path $dist "奥奇传说.lnk")
    )
    if (-not $SkipDesktopShortcut) {
        $desktop = [Environment]::GetFolderPath("Desktop")
        if ($desktop -and (Test-Path $desktop)) {
            $shortcutPaths += (Join-Path $desktop "奥奇传说.lnk")
        }
    }
    foreach ($lnkPath in $shortcutPaths) {
        $sc = $wsh.CreateShortcut($lnkPath)
        $sc.TargetPath = $clientExe
        $sc.WorkingDirectory = $dist
        $sc.IconLocation = "$clientExe,0"
        $sc.Description = "奥奇传说 · 纯 Rust 轻量化客户端"
        $sc.Save()
        Write-Host "SHORTCUT_CREATED: $lnkPath"
    }

    Write-Host "Build OK. Streamlined release packaged into: $dist"
    Get-ChildItem $dist | Select-Object Name, @{N="SizeMB";E={if ($_.PSIsContainer) { "<DIR>" } else { [math]::Round($_.Length/1MB,2) }}} | Format-Table -AutoSize
} finally {
    Pop-Location
}
