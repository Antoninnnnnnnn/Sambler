# Launch Sambler in development mode.
# Optional: loads Rambler access values from the repository's local .env file
# (never committed) into THIS process only, then runs `npm run tauri dev`.
param(
    [string]$EnvFile = (Join-Path $PSScriptRoot '..\..\.env')
)
$ErrorActionPreference = 'Stop'

function Ensure-CMakeOnPath {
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

if (Test-Path -LiteralPath $EnvFile) {
    foreach ($line in Get-Content -LiteralPath $EnvFile -Encoding UTF8) {
        if ($line -match '^\s*(RAMBLER_[A-Z0-9_]+)\s*=\s*(.*)\s*$') {
            $value = $Matches[2].Trim().Trim('"').Trim("'")
            if ($value) { [Environment]::SetEnvironmentVariable($Matches[1], $value, 'Process') }
        }
    }
    Write-Host "Accès Rambler chargé depuis .env pour cette session."
} else {
    Write-Host "Aucun .env : Sambler utilisera son accès Rambler intégré (modifiable dans Réglages)."
}

Ensure-CMakeOnPath
Ensure-CMakeGenerator

Push-Location (Join-Path $PSScriptRoot '..')
try {
    if (-not (Test-Path -LiteralPath 'node_modules')) {
        $global:LASTEXITCODE = 0
        npm ci
        if ($LASTEXITCODE -ne 0) {
            throw "npm ci a échoué (code de sortie $LASTEXITCODE)."
        }
    }
    $global:LASTEXITCODE = 0
    npm run tauri dev
    if ($LASTEXITCODE -ne 0) {
        throw "npm run tauri dev s'est terminé avec le code $LASTEXITCODE."
    }
} finally {
    Pop-Location
}
