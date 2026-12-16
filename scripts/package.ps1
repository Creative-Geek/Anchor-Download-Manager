<#
.SYNOPSIS
Assembles the shipped Anchor folder: the Qt frontend and the host daemon side by side, with the Qt
runtime deployed, so the result runs on a machine that has neither Qt nor the Visual Studio runtime
installed.

.DESCRIPTION
One folder is the whole layout rule, and it is not a preference: `anchor.exe` and
`anchor-host.exe` must sit together, because each finds the other as its sibling. The Qt app
resolves the host next to itself (`qt-app/src/HostPaths.cpp`), the host resolves the GUI next to
itself when a browser handoff arrives with no window open (`crates/anchor-host/src/lib.rs`,
`gui_executable_for`), and native messaging registration writes the sibling host's path. A
packaged layout that splits them breaks the handoff and registration.

This builds both sides (unless -SkipBuild), assembles the folder, and runs Qt's `windeployqt` over
the GUI. It writes nothing outside the output folder: registering the native messaging manifest is
a user action from the app (Settings -> Integration), never something packaging does.

.EXAMPLE
pwsh scripts/package.ps1

.EXAMPLE
pwsh scripts/package.ps1 -Installer
# also builds the extension ZIP, the web guide and AnchorSetup-<version>.exe

.EXAMPLE
pwsh scripts/package.ps1 -Config debug -SkipBuild
#>
[CmdletBinding()]
param(
    [ValidateSet('release', 'debug')]
    [string] $Config = 'release',

    [string] $OutDir,

    [string] $QtPrefix = $(if ($env:ANCHOR_QT_PREFIX) { $env:ANCHOR_QT_PREFIX }
                          else { 'C:\Qt\6.12.0\msvc2022_64' }),

    [switch] $SkipBuild,

    # Build the extension ZIP, the web guide and the Inno Setup installer too.
    [switch] $Installer
)

$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot

# The Cargo workspace version is the one version for the app, the executables and the installer
# (ADR-0147). Cargo reads it for the host and the User-Agent, CMake for the app and its version
# resource, and this script passes it to Inno Setup.
$cargoToml = Get-Content -LiteralPath (Join-Path $repo 'Cargo.toml') -Raw
if ($cargoToml -notmatch '(?s)\[workspace\.package\].*?version\s*=\s*"([^"]+)"') {
    throw 'Cannot read the [workspace.package] version from Cargo.toml'
}
$appVersion = $Matches[1]
foreach ($manifestName in @('manifest.json', 'manifest.firefox.json')) {
    $manifestPath = Join-Path $repo "extension\$manifestName"
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    if ($manifest.version -ne $appVersion) {
        throw "extension\$manifestName says $($manifest.version); the workspace version is $appVersion"
    }
}

if (-not $OutDir) {
    $OutDir = Join-Path $repo 'dist\anchor'
}
$cargoProfile = if ($Config -eq 'release') { 'release' } else { 'debug' }
$cmakeConfig = if ($Config -eq 'release') { 'Release' } else { 'Debug' }
$preset = "msvc-$Config"
$cmake = 'C:\Qt\Tools\CMake_64\bin\cmake.exe'
if (-not (Test-Path -LiteralPath $cmake)) {
    $command = Get-Command cmake.exe -ErrorAction SilentlyContinue
    if ($command) { $cmake = $command.Source } else { throw 'CMake was not found.' }
}
$deployQt = Join-Path $QtPrefix 'bin\windeployqt.exe'

function Step([string] $message) {
    Write-Host ''
    Write-Host "== $message"
}

function Require([string] $path, [string] $what) {
    if (-not (Test-Path -LiteralPath $path)) {
        throw "$what not found at $path"
    }
}

# The app and Qt link the Visual C++ runtime dynamically. `windeployqt --compiler-runtime` is
# supposed to copy it but does not on this toolchain, and a clean Windows Sandbox then fails with
# a missing-DLL error. Copy the app-local runtime ourselves: no admin, no network, no separate
# redistributable for the tester.
function Find-VcRuntimeDir {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $candidates = @()
    if (Test-Path -LiteralPath $vswhere) {
        $installs = & $vswhere -latest -products * `
            -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        foreach ($install in $installs) {
            $redistRoot = Join-Path $install 'VC\Redist\MSVC'
            if (Test-Path -LiteralPath $redistRoot) {
                $candidates += Get-ChildItem -Path (Join-Path $redistRoot '*\x64\Microsoft.VC*.CRT') `
                    -Directory -ErrorAction SilentlyContinue |
                    Sort-Object FullName -Descending |
                    Select-Object -ExpandProperty FullName
            }
        }
    }
    $candidates += Get-ChildItem -Path `
        'C:\Program Files\Microsoft Visual Studio\2022\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT' `
        -Directory -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending |
        Select-Object -ExpandProperty FullName
    $candidates | Where-Object { Test-Path -LiteralPath (Join-Path $_ 'vcruntime140.dll') } |
        Select-Object -First 1
}

function Find-Dumpbin {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere) {
        $installs = & $vswhere -latest -products * `
            -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        foreach ($install in $installs) {
            $candidate = Get-ChildItem -Path `
                (Join-Path $install 'VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe') `
                -ErrorAction SilentlyContinue |
                Sort-Object FullName -Descending |
                Select-Object -First 1
            if ($candidate) { return $candidate.FullName }
        }
    }
    $command = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    return $null
}


if (-not $SkipBuild) {
    Step "Building the host ($cargoProfile)"
    & cargo build "-p" anchor-host $(if ($Config -eq 'release') { '--release' })
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

    Step "Building the Qt app ($cmakeConfig)"
    Push-Location (Join-Path $repo 'qt-app')
    try {
        & $cmake "--preset" $preset "-DCMAKE_PREFIX_PATH=$QtPrefix"
        if ($LASTEXITCODE -ne 0) { throw 'cmake configure failed' }
        & $cmake "--build" "--preset" $preset
        if ($LASTEXITCODE -ne 0) { throw 'cmake build failed' }
    } finally {
        Pop-Location
    }
}

Step 'Collecting the build output'
$hostExe = Join-Path $repo "target\$cargoProfile\anchor-host.exe"
Require $hostExe 'The host executable'

# Visual Studio puts the binary in build/<preset>/<Config>; Ninja puts it in build/<preset>.
$appCandidates = @(
    (Join-Path $repo "qt-app\build\$preset\$cmakeConfig\anchor.exe"),
    (Join-Path $repo "qt-app\build\$preset\anchor.exe")
)
$appExe = $appCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $appExe) {
    throw "The Qt executable was not found. Looked in: $($appCandidates -join ', ')"
}
Write-Host "  host: $hostExe"
Write-Host "  app:  $appExe"

# The version resource is compiled from the same workspace version; a mismatch means the app was
# built before the version changed, or the RC template lost its values.
$appFileVersion = (Get-Item -LiteralPath $appExe).VersionInfo.FileVersion
if ($appFileVersion -ne $appVersion) {
    throw "anchor.exe reports FileVersion '$appFileVersion', expected '$appVersion'"
}

Step "Assembling $OutDir"
if (Test-Path -LiteralPath $OutDir) {
    Get-ChildItem -LiteralPath $OutDir -Force | Remove-Item -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
Copy-Item -LiteralPath $hostExe -Destination $OutDir
Copy-Item -LiteralPath $appExe -Destination $OutDir
# The About window carries the same documents as resources; they also travel as files so the
# installed folder answers the question without opening the app (ADR-0147, ADR-0148).
foreach ($legal in @('THIRD-PARTY-NOTICES.md', 'LGPL-3.0.txt')) {
    Copy-Item -LiteralPath (Join-Path $repo "scripts\legal\$legal") -Destination $OutDir
}
Copy-Item -LiteralPath (Join-Path $repo 'LICENSE') -Destination $OutDir

Step 'Deploying the Qt runtime'
Require $deployQt 'windeployqt'
$deployArgs = @(
    '--no-translations',          # the app installs no QTranslator and ships no .qm files
    '--no-opengl-sw',             # Widgets/QPainter app; no Qt Quick, no software GL fallback
    '--no-system-d3d-compiler',   # no ANGLE/Qt Quick; the D3D compiler is unused
    '--compiler-runtime',         # windeployqt's copy is incomplete here; the CRT is copied below
    $(if ($Config -eq 'release') { '--release' } else { '--debug' }),
    (Join-Path $OutDir 'anchor.exe')
)
& $deployQt @deployArgs
if ($LASTEXITCODE -ne 0) { throw 'windeployqt failed' }

# The runner image's Qt carries a D3D12 shader compiler and the VC redist installer, and the
# deployer copies them whenever it finds them. This is a Widgets/QPainter app: it uses neither,
# and the CRT DLLs are copied below rather than installed by the redistributable. Removing them
# keeps CI's package the same size as the one tested here (ADR-0161).
$deployerExtras = @('dxcompiler.dll', 'dxil.dll', 'vc_redist.x64.exe')
$removedExtras = @()
foreach ($name in $deployerExtras) {
    $path = Join-Path $OutDir $name
    if (Test-Path -LiteralPath $path) {
        Remove-Item -LiteralPath $path -Force
        $removedExtras += $name
    }
}
if ($removedExtras.Count -gt 0) {
    Write-Host ("  removed deployer extras: {0}" -f ($removedExtras -join ', '))
}

Step 'Deploying the Visual C++ runtime'
$vcRuntime = Find-VcRuntimeDir
if (-not $vcRuntime) {
    throw 'The Visual C++ runtime was not found. Install the MSVC x64 build tools or pass a path.'
}
$vcDlls = Get-ChildItem -LiteralPath $vcRuntime -Filter '*.dll'
foreach ($dll in $vcDlls) {
    Copy-Item -LiteralPath $dll.FullName -Destination $OutDir -Force
}
Write-Host ("  copied {0} DLLs from {1}" -f $vcDlls.Count, $vcRuntime)

Step 'Staging the browser extensions'
function Copy-Extension([string]$Destination, [string]$Manifest) {
    if (Test-Path -LiteralPath $Destination) {
        Remove-Item -LiteralPath $Destination -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path $Destination | Out-Null
    Copy-Item -LiteralPath (Join-Path $repo "extension\$Manifest") `
        -Destination (Join-Path $Destination 'manifest.json')
    foreach ($name in @('background.js', 'content.js', 'popup.html', 'popup.js')) {
        Copy-Item -LiteralPath (Join-Path $repo "extension\$name") -Destination $Destination
    }
    Copy-Item -LiteralPath (Join-Path $repo 'extension\src') -Destination $Destination -Recurse
    Copy-Item -LiteralPath (Join-Path $repo 'extension\icons') -Destination $Destination -Recurse
    $isFirefox = $Destination -like '*firefox*'
    $readme = if ($isFirefox) {
        @"
Anchor browser extension for Firefox - beta $appVersion

Load it from about:debugging#/runtime/this-firefox with "Load Temporary Add-on" and select
manifest.json. It lasts until Firefox restarts.

If the extension cannot reach Anchor, open Anchor and use Settings > General >
Register Native Messaging Manifest.
"@
    } else {
        @"
Anchor browser extension - beta $appVersion

Load it from chrome://extensions (brave://extensions, edge://extensions) with Developer mode
and "Load unpacked", selecting this folder.

If the extension cannot reach Anchor, open Anchor and use Settings > General >
Register Native Messaging Manifest.
"@
    }
    Set-Content -LiteralPath (Join-Path $Destination 'README.txt') -Value $readme -Encoding UTF8
}
Copy-Extension (Join-Path $OutDir 'chrome-extension') 'manifest.json'
Copy-Extension (Join-Path $OutDir 'firefox-extension') 'manifest.firefox.json'
Write-Host '  chrome-extension\ and firefox-extension\'

Step 'Checking the dependency closure'
$dumpbin = Find-Dumpbin
if (-not $dumpbin) {
    throw 'dumpbin was not found. Install the MSVC x64 build tools.'
}
$missing = @()
$binaries = @(Get-ChildItem -LiteralPath $OutDir -File |
    Where-Object { $_.Extension -in '.exe', '.dll' })
foreach ($binary in $binaries) {
    $lines = & $dumpbin /nologo /dependents $binary.FullName
    foreach ($line in $lines) {
        if ($line -match '^\s+([A-Za-z0-9_.-]+\.dll)\s*$') {
            $dep = $Matches[1]
            if (Test-Path -LiteralPath (Join-Path $OutDir $dep)) { continue }
            if (Test-Path -LiteralPath (Join-Path $env:WINDIR "System32\$dep")) { continue }
            if ($dep -like 'api-ms-win-*' -or $dep -like 'ext-ms-*') { continue }
            $missing += "$($binary.Name) -> $dep"
        }
    }
}
if ($missing.Count -gt 0) {
    $missing | ForEach-Object { Write-Host "  MISSING $_" }
    throw 'The package is missing runtime dependencies.'
}
Write-Host '  every non-system dependency is present'

if ($Installer) {
    Step 'Building the extension ZIP'
    $stage = Join-Path $repo 'dist\anchor-extension'
    if (Test-Path -LiteralPath $stage) {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    foreach ($name in @('manifest.json', 'background.js', 'content.js', 'popup.html', 'popup.js')) {
        Copy-Item -LiteralPath (Join-Path $repo "extension\$name") -Destination $stage
    }
    Copy-Item -LiteralPath (Join-Path $repo 'extension\src') -Destination $stage -Recurse
    Copy-Item -LiteralPath (Join-Path $repo 'extension\icons') -Destination $stage -Recurse
    $extensionReadme = @"
Anchor browser extension - beta $appVersion

Before you install:
- Disable any other download manager extension before installing, since two extensions cannot both own the same download.
- Keep this folder where it is. Do not move or delete it after loading.

Install:
1. Open chrome://extensions (Chrome, Brave, Helium) or edge://extensions (Edge).
2. Turn on Developer mode.
3. Click "Load unpacked" and select this folder (the one containing manifest.json).
4. Pin the Anchor icon to the toolbar.

If the extension cannot reach Anchor, open Anchor and use Settings > General >
Register Native Messaging Manifest.
"@
    Set-Content -LiteralPath (Join-Path $stage 'README.txt') -Value $extensionReadme -Encoding UTF8
    $zip = Join-Path $repo "dist\anchor-extension-$appVersion.zip"
    if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
    Compress-Archive -Path $stage -DestinationPath $zip -Force
    Write-Host "  $zip"

    Step 'Building the Firefox extension ZIP'
    $firefoxStage = Join-Path $repo 'dist\anchor-firefox-extension'
    Copy-Extension $firefoxStage 'manifest.firefox.json'
    $firefoxReadme = @"
Anchor browser extension for Firefox - beta $appVersion

Before you install:
- Disable any other download manager extension before installing, since two extensions cannot both own the same download.
- Keep this folder where it is. Do not move or delete it after loading.

Install:
1. Open about:debugging#/runtime/this-firefox.
2. Click "Load Temporary Add-on" and select this folder's manifest.json.
3. The add-on lasts until Firefox restarts; load it again after a restart.

If the extension cannot reach Anchor, open Anchor and use Settings > General >
Register Native Messaging Manifest.
"@
    Set-Content -LiteralPath (Join-Path $firefoxStage 'README.txt') -Value $firefoxReadme -Encoding UTF8
    $firefoxZip = Join-Path $repo "dist\anchor-firefox-$appVersion.zip"
    if (Test-Path -LiteralPath $firefoxZip) { Remove-Item -LiteralPath $firefoxZip -Force }
    Compress-Archive -Path $firefoxStage -DestinationPath $firefoxZip -Force
    Write-Host "  $firefoxZip"

    Step 'Building the guide'
    $guide = Join-Path $repo 'dist\guide'
    if (Test-Path -LiteralPath $guide) {
        Remove-Item -LiteralPath $guide -Recurse -Force
    }
    $guideAssets = Join-Path $guide 'assets'
    New-Item -ItemType Directory -Force -Path $guideAssets | Out-Null
    Copy-Item -LiteralPath (Join-Path $repo 'scripts\quickstart.html') `
        -Destination (Join-Path $guide 'index.html')
    $guideHtml = Get-Content -LiteralPath (Join-Path $guide 'index.html') -Raw
    $guideHtml = $guideHtml.Replace('__ANCHOR_VERSION__', $appVersion)
    [System.IO.File]::WriteAllText(
        (Join-Path $guide 'index.html'),
        $guideHtml,
        (New-Object System.Text.UTF8Encoding($false)))
    # The guide's public assets live in guide/assets so a source checkout outside the private
    # marketing/site tree can still build the installer (ADR-0148).
    Copy-Item -Path (Join-Path $repo 'guide\assets\*') -Destination $guideAssets
    Write-Host "  $guide"

    Step 'Building the installer'
    $iscc = 'C:\Program Files\Inno Setup 7\ISCC.exe'
    if (-not (Test-Path -LiteralPath $iscc)) {
        $command = Get-Command iscc.exe -ErrorAction SilentlyContinue
        if ($command) { $iscc = $command.Source } else { throw 'Inno Setup 7 (ISCC.exe) was not found.' }
    }
    & $iscc "/DMyAppVersion=$appVersion" (Join-Path $repo 'scripts\installer.iss')
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup compile failed' }
    $setupExe = Get-ChildItem -LiteralPath (Join-Path $repo 'dist') -Filter 'AnchorSetup-*.exe' |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($setupExe) { Write-Host ("  " + $setupExe.FullName) }
}

Step 'Result'
$files = Get-ChildItem -LiteralPath $OutDir -Recurse -File
$totalMb = [math]::Round(($files | Measure-Object Length -Sum).Sum / 1MB, 1)
Write-Host ("  {0} files, {1} MB" -f $files.Count, $totalMb)
Write-Host "  $OutDir\anchor.exe        the frontend (windowed)"
Write-Host "  $OutDir\anchor-host.exe   the daemon, the native messaging host"
Write-Host ''
Write-Host 'Run it with:'
Write-Host ("  & '{0}\anchor.exe'" -f $OutDir)
Write-Host 'Register the browser handoff from the app: Settings -> General.'
