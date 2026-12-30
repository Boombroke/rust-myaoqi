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

    $manifestPath = Join-Path $root "crates\aoqi-app\aoqi.manifest"
    $manifestBytes = if (Test-Path $manifestPath) { [System.IO.File]::ReadAllBytes($manifestPath) } else { $null }
    if ($manifestBytes -and -not ("AoqiPeFinalizer" -as [type])) {
        Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Runtime.InteropServices;

public static class AoqiPeFinalizer {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr BeginUpdateResourceW(string pFileName, bool bDeleteExistingResources);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool UpdateResourceW(IntPtr hUpdate, IntPtr lpType, IntPtr lpName, ushort wLanguage, byte[] lpData, uint cbData);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool EndUpdateResourceW(IntPtr hUpdate, bool fDiscard);
    [DllImport("imagehlp.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern uint MapFileAndCheckSumW(string Filename, out uint HeaderSum, out uint CheckSum);

    public static uint FinalizeExe(string exePath, byte[] manifest) {
        // 1. Replace any crate-injected default manifest (lang 1033) with our single Win11 manifest.
        IntPtr h = BeginUpdateResourceW(exePath, false);
        if (h == IntPtr.Zero) throw new Exception("BeginUpdateResourceW failed for " + exePath);
        try {
            UpdateResourceW(h, (IntPtr)24, (IntPtr)1, 1033, null, 0);
            if (!UpdateResourceW(h, (IntPtr)24, (IntPtr)1, 0, manifest, (uint)manifest.Length)) {
                throw new Exception("UpdateResourceW failed for " + exePath + " err=" + Marshal.GetLastWin32Error());
            }
            if (!EndUpdateResourceW(h, false)) {
                throw new Exception("EndUpdateResourceW failed for " + exePath + " err=" + Marshal.GetLastWin32Error());
            }
        } catch {
            EndUpdateResourceW(h, true);
            throw;
        }

        // 2. Recompute and write back the exact PE OptionalHeader.CheckSum so Windows PE validation is 100% clean.
        uint hdrSum = 0, calcSum = 0;
        uint rc = MapFileAndCheckSumW(exePath, out hdrSum, out calcSum);
        if (rc == 0 && calcSum != 0) {
            using (var fs = new FileStream(exePath, FileMode.Open, FileAccess.ReadWrite, FileShare.None))
            using (var br = new BinaryReader(fs))
            using (var bw = new BinaryWriter(fs)) {
                fs.Seek(0x3C, SeekOrigin.Begin);
                int peOffset = br.ReadInt32();
                fs.Seek(peOffset + 24 + 64, SeekOrigin.Begin);
                bw.Write(calcSum);
            }
        }
        return calcSum;
    }
}
"@
    }

    foreach ($bin in $bins) {
        $dst = Join-Path $dist $bin
        Copy-Item (Join-Path $rel $bin) $dst -Force
        if ($manifestBytes) {
            $sum = [AoqiPeFinalizer]::FinalizeExe($dst, $manifestBytes)
            Write-Host "PE_FINALIZED $bin CheckSum=0x$($sum.ToString('X8'))"
        }
        # Optional Authenticode signing for public release (eliminates Windows SmartScreen prompts)
        if ($SignPfxPath -and (Test-Path $SignPfxPath)) {
            $signtool = Get-Command signtool.exe -ErrorAction SilentlyContinue
            if ($signtool) {
                $signArgs = @("sign", "/fd", "SHA256", "/tr", $TimestampUrl, "/td", "SHA256", "/f", $SignPfxPath)
                if ($SignPfxPassword) { $signArgs += @("/p", $SignPfxPassword) }
                $signArgs += $dst
                & $signtool.Source @signArgs
                if ($LASTEXITCODE -ne 0) { throw "signtool failed for $dst" }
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
