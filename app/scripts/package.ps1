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
$version = $conf.version
$base = "Sambler-$version-windows-x64"

if (-not $SkipBuild) {
    Ensure-CMakeOnPath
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

$release = Join-Path $app 'src-tauri\target\release'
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
$opusNoticesFile = Join-Path $repo 'crates\rambler-audio\THIRD_PARTY_LICENSES'
if (-not (Test-Path -LiteralPath $licenseFile)) { throw "Licence introuvable : $licenseFile" }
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
Copy-Item -LiteralPath $opusNoticesFile -Destination (Join-Path $dest 'THIRD_PARTY_LICENSES-opus.txt')

$thirdPartyLicenses = @"
Sambler $version - Third-Party Licenses and Notices
===================================================

Sambler's own source code and documentation are licensed under the MIT License
(see LICENSE.md). Third-party components keep their own licenses and notices.

Sambler started from PixelBoard (https://github.com/Akshayykadam/PixelBoard),
an independent Android keyboard by Akshayykadam. Sambler is not affiliated with
Google or with PixelBoard.

------------------------------------------------------------------------
1. Application Framework & User Interface
------------------------------------------------------------------------

Tauri (tauri, @tauri-apps/api, tauri-plugin-global-shortcut,
tauri-plugin-single-instance)
  https://tauri.app/
  Copyright (c) Tauri Programme within The Commons Conservancy
  License: Apache-2.0 OR MIT

React & React DOM (react, react-dom)
  https://react.dev/
  Copyright (c) Meta Platforms, Inc. and affiliates
  License: MIT

Microsoft Edge WebView2 Runtime
  System prerequisite (not bundled with Sambler; provided by Microsoft).

------------------------------------------------------------------------
2. Audio Codec (Opus / libopus)
------------------------------------------------------------------------

opus (MIT OR Apache-2.0) and opusic-sys / bundled libopus (BSD-3-Clause)
  https://opus-codec.org/
  Full verbatim copyright, license, and patent notices are included in
  THIRD_PARTY_LICENSES-opus.txt alongside this file.

------------------------------------------------------------------------
3. Local Storage (SQLite)
------------------------------------------------------------------------

SQLite (bundled via rusqlite / libsqlite3-sys)
  https://www.sqlite.org/copyright.html
  SQLite is in the Public Domain.
  rusqlite and libsqlite3-sys are licensed under the MIT License.

------------------------------------------------------------------------
4. Embedded Fonts (via Fontsource) -- SIL Open Font License 1.1 (OFL-1.1)
------------------------------------------------------------------------

The following fonts are embedded in the Sambler interface:

- Figtree (@fontsource-variable/figtree)
  Copyright 2022 The Figtree Project Authors (https://github.com/erikdkennedy/figtree)

- Fraunces (@fontsource-variable/fraunces)
  Copyright 2020 The Fraunces Project Authors (https://github.com/undercasetype/Fraunces)

- Geist Mono (@fontsource-variable/geist-mono)
  Copyright 2024 The Geist Project Authors (https://github.com/vercel/geist-font)

- Hanken Grotesk (@fontsource-variable/hanken-grotesk)
  Copyright 2021 The Hanken Grotesk Project Authors (https://github.com/marcologous/hanken-grotesk)

- Mona Sans (@fontsource-variable/mona-sans)
  Copyright 2022 The Mona Sans Project Authors (https://github.com/github/mona-sans),
  with Reserved Font Name "Mona"

- DM Mono (@fontsource/dm-mono)
  Copyright 2020 The DM Mono Project Authors (https://github.com/googlefonts/dm-mono)

Each Font Software listed above is licensed under the SIL Open Font License,
Version 1.1, reproduced below:

-----------------------------------------------------------
SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
-----------------------------------------------------------

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded,
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION & CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OF THIS FONT SOFTWARE OR FROM OTHER DEALINGS IN
THE FONT SOFTWARE.
"@
Write-Utf8NoBom -Path (Join-Path $dest 'THIRD_PARTY_LICENSES.txt') -Content ($thirdPartyLicenses + "`r`n")

$readmeContent = @"
Sambler $version - édition portable pour Windows 11 x64

1. Extrayez tout le dossier « Sambler » dans un emplacement inscriptible.
2. Lancez Sambler.exe (compte standard, aucune installation).
3. Les réglages sont enregistrés dans le dossier Data à côté de Sambler.exe.
   L'accès Rambler n'est jamais enregistré dans ce dossier.

Prérequis : Microsoft Edge WebView2 Runtime (préinstallé avec Windows 11).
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
Compress-Archive -Path $dest -DestinationPath $zip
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
