<#
.SYNOPSIS
    使用本机或企业代码签名证书为 dist\aoqi-client.exe 签名（消除 Windows SmartScreen 未知发布者提示）。
.DESCRIPTION
    支持两种模式：
    1) 传入正规代码签名证书 PFX（如 Azure Trusted Signing / DigiCert / Sectigo / 企业内网 CA）进行公开发布签名；
    2) 传入 -CreateLocalDevCert 在当前用户的个人证书存储生成自签名代码签名证书并签名（仅限本机自用验证，脚本会提示是否导出 .cer）。
#>
param(
    [string]$ExePath = "",
    [string]$PfxPath = "",
    [string]$PfxPassword = "",
    [string]$CertThumbprint = "",
    [switch]$CreateLocalDevCert,
    [string]$TimestampUrl = "http://timestamp.digicert.com"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if (-not $ExePath) {
    $ExePath = Join-Path $root "dist\aoqi-client.exe"
}
if (-not (Test-Path $ExePath)) {
    throw "未找到目标程序: $ExePath"
}

$cert = $null
if ($PfxPath) {
    if (-not (Test-Path $PfxPath)) { throw "PFX 证书文件不存在: $PfxPath" }
    $secPwd = if ($PfxPassword) { ConvertTo-SecureString $PfxPassword -AsPlainText -Force } else { $null }
    $cert = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2
    if ($secPwd) {
        $cert.Import($PfxPath, $secPwd, [System.Security.Cryptography.X509Certificates.X509KeyStorageFlags]::Exportable)
    } else {
        $cert.Import($PfxPath)
    }
} elseif ($CertThumbprint) {
    $cert = Get-ChildItem -Path Cert:\CurrentUser\My\$CertThumbprint -ErrorAction SilentlyContinue
    if (-not $cert) {
        $cert = Get-ChildItem -Path Cert:\LocalMachine\My\$CertThumbprint -ErrorAction SilentlyContinue
    }
    if (-not $cert) { throw "未在证书存储中找到指纹: $CertThumbprint" }
} elseif ($CreateLocalDevCert) {
    $existing = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert | Where-Object { $_.Subject -eq "CN=Aoqi Rust Pura Local Publisher" } | Select-Object -First 1
    if ($existing) {
        $cert = $existing
        Write-Host "复用已有本机开发代码签名证书: $($cert.Thumbprint)"
    } else {
        $cert = New-SelfSignedCertificate `
            -Type CodeSigningCert `
            -Subject "CN=Aoqi Rust Pura Local Publisher" `
            -CertStoreLocation "Cert:\CurrentUser\My" `
            -NotAfter (Get-Date).AddYears(5)
        Write-Host "已生成本机开发代码签名证书: $($cert.Thumbprint)"
    }
    $cerOut = Join-Path $root "dist\AoqiRustPura-LocalCert.cer"
    Export-Certificate -Cert $cert -FilePath $cerOut -Force | Out-Null
    Write-Host "已导出公钥证书: $cerOut"
    Write-Host "提示：如需在本机彻底消除未知发布者弹窗，可双击该 .cer 并按 Windows 向导将其安装到「当前用户 -> 受信任的根证书颁发机构」与「受信任的发布者」。"
} else {
    throw "请指定 -PfxPath <证书.pfx>、-CertThumbprint <指纹> 或 -CreateLocalDevCert。"
}

$sigArgs = @{
    FilePath      = $ExePath
    Certificate   = $cert
    HashAlgorithm = "SHA256"
}
if ($TimestampUrl -and -not $CreateLocalDevCert) {
    $sigArgs["TimestampServer"] = $TimestampUrl
}
$result = Set-AuthenticodeSignature @sigArgs
Write-Host "签名结果: Status=$($result.Status) | Signer=$($result.SignerCertificate.Subject) | Message=$($result.StatusMessage)"
