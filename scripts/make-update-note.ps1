# Builds and signs the beta update note the app checks at
# https://anchor.creativegeek.net/updates/beta.json.
#
# The installer stays on GitHub Releases; the note carries its versioned URL, size and SHA-256.
# The signing key is offline and is never written by this script. Keep it out of the repository
# and back it up: losing it means installed copies cannot trust new notes.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string] $Version,

    [Parameter(Mandatory = $true)]
    [string] $Installer,

    [Parameter(Mandatory = $true)]
    [string] $InstallerUrl,

    [Parameter(Mandatory = $true)]
    [string] $KeyPath,

    [Parameter(Mandatory = $true)]
    [string] $OutFile,

    [string] $Notes = '',

    [string] $NotesUrl = '',

    [string] $LinuxPackage = '',

    [string] $LinuxUrl = '',

    [string] $MinimumVersion = '',

    [ValidateRange(0, 100)]
    [int] $Rollout = 100,

    [string[]] $Yanked = @()
)

$ErrorActionPreference = 'Stop'

if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Version must be major.minor.patch; got '$Version'"
}
if ($InstallerUrl -notmatch '^https://') {
    throw "InstallerUrl must be https; got '$InstallerUrl'"
}
if ($NotesUrl -and $NotesUrl -notmatch '^https://') {
    throw "NotesUrl must be https; got '$NotesUrl'"
}
if (-not (Test-Path -LiteralPath $Installer)) {
    throw "Installer not found: $Installer"
}
if ($LinuxPackage -or $LinuxUrl) {
    if (-not $LinuxPackage -or -not $LinuxUrl) {
        throw 'LinuxPackage and LinuxUrl must be provided together.'
    }
    if ($LinuxUrl -notmatch '^https://') {
        throw "LinuxUrl must be https; got '$LinuxUrl'"
    }
    if (-not (Test-Path -LiteralPath $LinuxPackage)) {
        throw "Linux package not found: $LinuxPackage"
    }
}
if (-not (Test-Path -LiteralPath $KeyPath)) {
    throw "Signing key not found: $KeyPath"
}

$installerItem = Get-Item -LiteralPath $Installer
$sha = (Get-FileHash -LiteralPath $installerItem.FullName -Algorithm SHA256).Hash.ToLowerInvariant()

$payload = [ordered]@{
    schema = 1
    channel = 'beta'
    version = $Version
    released = (Get-Date).ToString('yyyy-MM-dd')
    minimumVersion = $MinimumVersion
    installer = [ordered]@{
        url = $InstallerUrl
        size = [long]$installerItem.Length
        sha256 = $sha
    }
    notes = $Notes
    notesUrl = $NotesUrl
    rollout = $Rollout
    yanked = @($Yanked)
}
if ($LinuxPackage) {
    $linuxItem = Get-Item -LiteralPath $LinuxPackage
    $linuxSha = (Get-FileHash -LiteralPath $linuxItem.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    $payload['linux'] = [ordered]@{
        url = $LinuxUrl
        size = [long]$linuxItem.Length
        sha256 = $linuxSha
    }
}
$payloadJson = $payload | ConvertTo-Json -Compress -Depth 6
$payloadBytes = [Text.Encoding]::UTF8.GetBytes($payloadJson)

$rsa = [System.Security.Cryptography.RSA]::Create()
try {
    $rsa.ImportFromPem((Get-Content -LiteralPath $KeyPath -Raw))
    $signature = $rsa.SignData($payloadBytes,
        [System.Security.Cryptography.HashAlgorithmName]::SHA256,
        [System.Security.Cryptography.RSASignaturePadding]::Pkcs1)
} finally {
    $rsa.Dispose()
}

$envelope = [ordered]@{
    schema = 1
    keyId = 'anchor-2026-01'
    payload = [Convert]::ToBase64String($payloadBytes)
    signature = [Convert]::ToBase64String($signature)
}
$outDir = Split-Path -Parent $OutFile
if ($outDir -and -not (Test-Path -LiteralPath $outDir)) {
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null
}
$envelope | ConvertTo-Json -Compress -Depth 4 | Set-Content -LiteralPath $OutFile -NoNewline -Encoding UTF8

Write-Host "Signed beta update note $Version"
Write-Host "  installer: $($installerItem.Length) bytes, sha256 $sha"
if ($LinuxPackage) {
    $linuxItem = Get-Item -LiteralPath $LinuxPackage
    Write-Host "  linux:     $($linuxItem.Length) bytes, sha256 $((Get-FileHash -LiteralPath $linuxItem.FullName -Algorithm SHA256).Hash.ToLowerInvariant())"
}
Write-Host "  note:      $OutFile"
