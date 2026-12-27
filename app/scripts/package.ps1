# Build both Windows x64 downloads from ONE release build:
#   Sambler-<version>-windows-x64-setup.exe    (NSIS, per-user install)
#   Sambler-<version>-windows-x64-portable.zip (extract and run Sambler.exe)
#   SHA256SUMS.txt
# Usage (from anywhere):  powershell -ExecutionPolicy Bypass -File app\scripts\package.ps1
# See docs/windows/09-distribution-et-version-portable.md.
param(
    [string]$OutDir = (Join-Path $PSScriptRoot '..\..\dist-windows'),
    [switch]$SkipBuild,
    [switch]$SkipChecks
)
$ErrorActionPreference = 'Stop'

function Ensure-CMakeOnPath {
    if ($env:CMAKE) {
        if (Test-Path -LiteralPath $env:CMAKE -PathType Leaf) {
            $cmakeDir = Split-Path -Parent $env:CMAKE
            if ($cmakeDir) { $env:PATH = "$cmakeDir;$env:PATH" }
            return
        }
        if (Test-Path -LiteralPath (Join-Path $env:CMAKE 'cmake.exe') -PathType Leaf) {
            $env:PATH = "$($env:CMAKE);$env:PATH"
            return
        }
    }
    if (Get-Command cmake -ErrorAction SilentlyContinue) {
        return
    }

    # 1. Visual Studio 2022/2026 (including Build Tools and prereleases) via vswhere.
    $vswhereCandidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'),
        (Join-Path $env:ProgramFiles 'Microsoft Visual Studio\Installer\vswhere.exe')
    ) | Where-Object { $_ -and (Test-Path -LiteralPath $_) }

    foreach ($vswhere in $vswhereCandidates) {
        $installPaths = @()
        try {
            $jsonRaw = (& $vswhere -prerelease -products * -utf8 -format json 2>$null) -join "`n"
            if ($LASTEXITCODE -eq 0 -and $jsonRaw -and $jsonRaw.Trim().StartsWith('[')) {
                $instances = @($jsonRaw | ConvertFrom-Json) | Sort-Object -Descending {
                    try { [version]$_.installationVersion } catch { [version]'0.0' }
                }
                $installPaths = @($instances | ForEach-Object { $_.installationPath } | Where-Object { $_ })
            }
        } catch {
            $installPaths = @()
        }
        if ($installPaths.Count -eq 0) {
            $installPaths = @(& $vswhere -prerelease -products * -property installationPath 2>$null | Where-Object { $_ })
        }
        foreach ($install in $installPaths) {
            $dir = Join-Path $install 'Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin'
            if (Test-Path -LiteralPath (Join-Path $dir 'cmake.exe')) {
                $env:PATH = "$dir;$env:PATH"
                return
            }
        }
    }

    # 2. Standard CMake installations.
    $standardDirs = @(
        $(if ($env:ProgramFiles) { Join-Path $env:ProgramFiles 'CMake\bin' }),
        $(if (${env:ProgramFiles(x86)}) { Join-Path ${env:ProgramFiles(x86)} 'CMake\bin' })
    ) | Where-Object { $_ }

    foreach ($dir in $standardDirs) {
        if (Test-Path -LiteralPath (Join-Path $dir 'cmake.exe')) {
            $env:PATH = "$dir;$env:PATH"
            return
        }
    }

    # 3. User Python Scripts\cmake.exe (newest Python version first).
    $pythonRoots = @(
        $(if ($env:APPDATA) { Join-Path $env:APPDATA 'Python' }),
        $(if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'Programs\Python' })
    ) | Where-Object { $_ -and (Test-Path -LiteralPath $_) }

    $pythonCMakes = foreach ($root in $pythonRoots) {
        Get-ChildItem -LiteralPath $root -Directory -Filter 'Python*' -ErrorAction SilentlyContinue |
            ForEach-Object {
                $scriptsDir = Join-Path $_.FullName 'Scripts'
                $cmakeExe = Join-Path $scriptsDir 'cmake.exe'
                if (Test-Path -LiteralPath $cmakeExe) {
                    $verRank = 0
                    if ($_.Name -match '^Python(\d)(\d+)') {
                        $verRank = ([int]$Matches[1] * 1000) + [int]$Matches[2]
                    }
                    [pscustomobject]@{
                        Dir     = $scriptsDir
                        VerRank = $verRank
                        Mtime   = (Get-Item -LiteralPath $cmakeExe).LastWriteTimeUtc
                    }
                }
            }
    }

    $bestPythonCMake = @($pythonCMakes) |
        Sort-Object -Property @{ Expression = 'VerRank'; Descending = $true }, @{ Expression = 'Mtime'; Descending = $true } |
        Select-Object -First 1

    if ($bestPythonCMake) {
        $env:PATH = "$($bestPythonCMake.Dir);$env:PATH"
        return
    }

    throw (
        "CMake introuvable (requis pour compiler libopus / opusic-sys). " +
        "Installez CMake (https://cmake.org/download/ ou « winget install Kitware.CMake »), " +
        "le composant « Outils CMake C++ pour Windows » dans Visual Studio, ou ajoutez cmake.exe au PATH. " +
        "[CMake not found: install Kitware.CMake, Visual Studio CMake tools, or add cmake.exe to PATH.]"
    )
}

function Ensure-CMakeGenerator {
    # Respect any explicit user override or Ninja already on PATH.
    if ($env:CMAKE_GENERATOR_x86_64_pc_windows_msvc -or ${env:CMAKE_GENERATOR_x86_64-pc-windows-msvc}) {
        return
    }
    if (Get-Command ninja -ErrorAction SilentlyContinue) {
        return
    }
    $vswhereCandidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'),
        (Join-Path $env:ProgramFiles 'Microsoft Visual Studio\Installer\vswhere.exe')
    ) | Where-Object { $_ -and (Test-Path -LiteralPath $_) }

    foreach ($vswhere in $vswhereCandidates) {
        try {
            $jsonRaw = (& $vswhere -prerelease -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -utf8 -format json 2>$null) -join "`n"
            if ($LASTEXITCODE -eq 0 -and $jsonRaw -and $jsonRaw.Trim().StartsWith('[')) {
                $majors = @($jsonRaw | ConvertFrom-Json | ForEach-Object {
                    try { ([version]$_.installationVersion).Major } catch { 0 }
                })
                if ($majors -contains 17) {
                    return
                }
                if ($majors -contains 18) {
                    $env:CMAKE_GENERATOR_x86_64_pc_windows_msvc = 'Visual Studio 18 2026'
                    return
                }
            }
        } catch {
            # Leave Cargo's default generator untouched if detection fails.
        }
    }
}

function Invoke-CheckedCommand {
    param(
        [Parameter(Mandatory)][string]$Label,
        [Parameter(Mandatory)][scriptblock]$Command
    )
    $global:LASTEXITCODE = 0
    & $Command
    if ($LASTEXITCODE -ne 0) {
        throw "$Label a échoué (code de sortie $LASTEXITCODE)."
    }
}

function Write-Utf8NoBom {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Content
    )
    [System.IO.File]::WriteAllText($Path, $Content, [System.Text.UTF8Encoding]::new($false))
}

$app = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$repo = (Resolve-Path -LiteralPath (Join-Path $app '..')).Path

$conf = Get-Content -LiteralPath (Join-Path $app 'src-tauri\tauri.conf.json') -Raw -Encoding UTF8 | ConvertFrom-Json
$pkg = Get-Content -LiteralPath (Join-Path $app 'package.json') -Raw -Encoding UTF8 | ConvertFrom-Json
$cargoToml = Get-Content -LiteralPath (Join-Path $app 'src-tauri\Cargo.toml') -Raw -Encoding UTF8
$cargoMatch = [regex]::Match($cargoToml, '(?m)^version\s*=\s*"([^"]+)"')
$cargoVersion = if ($cargoMatch.Success) { $cargoMatch.Groups[1].Value } else { '' }
$version = $conf.version
if (-not $version -or $version -ne $pkg.version -or $version -ne $cargoVersion) {
    throw "Incohérence de version : tauri.conf.json=$version, package.json=$($pkg.version), src-tauri/Cargo.toml=$cargoVersion"
}
$base = "Sambler-$version-windows-x64"

if (-not $SkipBuild) {
    Ensure-CMakeOnPath
    Ensure-CMakeGenerator
    Push-Location $app
    try {
        Invoke-CheckedCommand -Label 'npm ci' -Command { npm ci }
        if (-not $SkipChecks) {
            Invoke-CheckedCommand -Label 'npm run typecheck' -Command { npm run typecheck }
            Invoke-CheckedCommand -Label 'npm test' -Command { npm test }
        }
        # Pass `--locked` through `tauri build` to Cargo so Cargo.lock is strictly honored.
        Invoke-CheckedCommand -Label 'tauri build (--locked)' -Command { npm run tauri '--' build '--' --locked }
    } finally {
        Pop-Location
    }
}

$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $app 'src-tauri\target' }
$release = Join-Path $targetDir 'release'
$exe = Join-Path $release 'Sambler.exe'
$nsisDir = Join-Path $release 'bundle\nsis'
$versionPattern = "(?<!\d)$([regex]::Escape($version))(?!\d)"
$nsis = if (Test-Path -LiteralPath $nsisDir) {
    Get-ChildItem -LiteralPath $nsisDir -Filter '*-setup.exe' |
        Where-Object { $_.Name -match $versionPattern } |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
} else {
    $null
}
if (-not (Test-Path -LiteralPath $exe)) { throw "Exécutable introuvable : $exe" }
if (-not $nsis) { throw "Installateur NSIS introuvable pour la version $version dans $nsisDir" }

$licenseFile = Join-Path $repo 'LICENSE.md'
$thirdPartyFile = Join-Path $repo 'THIRD_PARTY_LICENSES.txt'
$opusNoticesFile = Join-Path $repo 'crates\rambler-audio\THIRD_PARTY_LICENSES'
if (-not (Test-Path -LiteralPath $licenseFile)) { throw "Licence introuvable : $licenseFile" }
if (-not (Test-Path -LiteralPath $thirdPartyFile)) { throw "Licences tierces introuvables : $thirdPartyFile" }
if (-not (Test-Path -LiteralPath $opusNoticesFile)) { throw "Notices Opus introuvables : $opusNoticesFile" }

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path
$setup = Join-Path $OutDir "$base-setup.exe"
Copy-Item -LiteralPath $nsis.FullName -Destination $setup -Force

# Portable folder: same executable, marker, licences and notices. No Data/.
# Stage in a unique temporary directory so re-packaging never collides with or
# deletes a user-extracted "$base-portable" directory inside $OutDir.
$stage = Join-Path $OutDir ".stage-$base-portable-$PID"
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
$dest = Join-Path $stage 'Sambler'
$zip = Join-Path $OutDir "$base-portable.zip"
try {
New-Item -ItemType Directory -Path $dest | Out-Null
Copy-Item -LiteralPath $exe -Destination $dest
Write-Utf8NoBom -Path (Join-Path $dest 'portable.flag') -Content "Sambler portable edition: settings are stored in the Data folder next to Sambler.exe.`r`n"
Copy-Item -LiteralPath $licenseFile -Destination $dest
Copy-Item -LiteralPath $thirdPartyFile -Destination (Join-Path $dest 'THIRD_PARTY_LICENSES.txt')
Copy-Item -LiteralPath $opusNoticesFile -Destination (Join-Path $dest 'THIRD_PARTY_LICENSES-opus.txt')

$readmeContent = @"
Sambler $version - édition portable pour Windows 10/11 x64

1. Extrayez tout le dossier « Sambler » dans un emplacement inscriptible.
2. Lancez Sambler.exe (compte standard, aucune installation).
3. Les réglages sont enregistrés dans le dossier Data à côté de Sambler.exe.
   L'accès Rambler n'est jamais enregistré dans ce dossier.

Prérequis : Microsoft Edge WebView2 Runtime (préinstallé avec Windows 11, disponible pour Windows 10).
La dictée utilise Rambler/Jetson de Google : votre voix est transmise à Google
pendant que vous parlez, après activation dans Sambler.
Exécutables non signés : vérifiez l'empreinte SHA-256 publiée avec la version.
Licences : LICENSE.md, THIRD_PARTY_LICENSES.txt et THIRD_PARTY_LICENSES-opus.txt.
"@
Write-Utf8NoBom -Path (Join-Path $dest 'LISEZMOI.txt') -Content ($readmeContent + "`r`n")

$notes = Join-Path $repo "docs\windows\NOTES-DE-VERSION-$version.md"
if (Test-Path -LiteralPath $notes) {
    Copy-Item -LiteralPath $notes -Destination (Join-Path $dest 'NOTES-DE-VERSION.md')
    Copy-Item -LiteralPath $notes -Destination (Join-Path $OutDir "NOTES-DE-VERSION-$version.md") -Force
}

if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
Compress-Archive -LiteralPath $dest -DestinationPath $zip
} finally {
    if (Test-Path -LiteralPath $stage) {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
}

$sums = foreach ($file in @($setup, $zip)) {
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash.ToLowerInvariant()
    "$hash  $(Split-Path $file -Leaf)"
}
Write-Utf8NoBom -Path (Join-Path $OutDir 'SHA256SUMS.txt') -Content (($sums -join "`n") + "`n")
Write-Host "Paquets prêts dans $OutDir"
$sums | ForEach-Object { Write-Host $_ }
