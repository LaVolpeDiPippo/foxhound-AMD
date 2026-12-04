param(
    [Parameter(Position = 0)]
    [string]$TitleAssetsDir,
    [Parameter(Position = 1)]
    [string]$TitleExe
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$buildScript = Join-Path $PSScriptRoot 'build-launcher.ps1'
$vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio\Installer\vswhere.exe'
$vsInstaller = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio\Installer\vs_installer.exe'
$cargoBin = if ($env:CARGO_HOME) { Join-Path $env:CARGO_HOME 'bin' } else { Join-Path $env:USERPROFILE '.cargo\bin' }

if (-not $TitleAssetsDir) { $TitleAssetsDir = $env:FOXHOUND_TITLE_ASSETS }
if (-not $TitleExe) { $TitleExe = $env:FOXHOUND_TITLE_EXE }

# Reuse an existing local package when one is already beside the checkout or under target.
# Otherwise ask once: the user can paste a folder path or drag the existing ZIP into this window.
if ([string]::IsNullOrWhiteSpace($TitleAssetsDir)) {
    $autoCandidates = @(
        (Join-Path $repo 'foxhound-windows-x64.zip'),
        (Join-Path $env:USERPROFILE 'Downloads\foxhound-windows-x64.zip'),
        (Join-Path $repo 'target\foxhound-windows-x64.zip'),
        (Join-Path $repo 'target\foxhound-windows-x64'),
        (Join-Path $repo 'title-profile')
    )
    foreach ($candidate in $autoCandidates) {
        if ((Test-Path -LiteralPath $candidate -PathType Leaf) -and ([IO.Path]::GetExtension($candidate) -ieq '.zip')) {
            $TitleAssetsDir = $candidate
            break
        }
        if (Test-Path -LiteralPath $candidate -PathType Container) {
            $candidateProfile = Get-ChildItem -LiteralPath $candidate -Filter 'profile.toml' -File -Recurse | Select-Object -First 1
            if ($candidateProfile) {
                $TitleAssetsDir = $candidate
                break
            }
        }
    }
    if ([string]::IsNullOrWhiteSpace($TitleAssetsDir)) {
        $entered = Read-Host 'Profilo facoltativo: trascina qui foxhound-windows-x64.zip o una cartella con profile.toml (INVIO per saltare)'
        if (-not [string]::IsNullOrWhiteSpace($entered)) {
            $TitleAssetsDir = $entered.Trim().Trim('"')
        }
    }
}

if ($TitleExe -and [string]::IsNullOrWhiteSpace($TitleAssetsDir)) {
    throw 'TitleExe richiede anche il percorso dello ZIP o della cartella del profilo.'
}
if ($TitleExe -and -not (Test-Path -LiteralPath $TitleExe -PathType Leaf)) {
    throw "Eseguibile del gioco non trovato: $TitleExe"
}

# Accept either a folder with profile.toml or the existing portable ZIP.
# Extract ZIP input to a temporary directory so the regular packager can validate and stage its tables.
$tempAssets = $null
$resolvedTitleAssets = $null
if (-not [string]::IsNullOrWhiteSpace($TitleAssetsDir)) {
    if (-not (Test-Path -LiteralPath $TitleAssetsDir)) {
        throw "Percorso del profilo non trovato: $TitleAssetsDir"
    }
    $assetSource = (Resolve-Path -LiteralPath $TitleAssetsDir).Path
    if (Test-Path -LiteralPath $assetSource -PathType Container) {
        $assetRoot = $assetSource
    }
    elseif ([IO.Path]::GetExtension($assetSource) -ieq '.zip') {
        $tempAssets = Join-Path $env:TEMP ('foxhound-title-assets-' + [guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Force $tempAssets | Out-Null
        try {
            Expand-Archive -LiteralPath $assetSource -DestinationPath $tempAssets -Force
        }
        catch {
            Remove-Item -LiteralPath $tempAssets -Recurse -Force -ErrorAction SilentlyContinue
            throw "Impossibile estrarre lo ZIP del profilo: $($_.Exception.Message)"
        }
        $assetRoot = $tempAssets
    }
    else {
        throw 'Il primo argomento deve essere una cartella del profilo oppure un file .zip.'
    }

    $profileFiles = @(Get-ChildItem -LiteralPath $assetRoot -Filter 'profile.toml' -File -Recurse)
    if ($profileFiles.Count -ne 1) {
        if ($tempAssets) { Remove-Item -LiteralPath $tempAssets -Recurse -Force -ErrorAction SilentlyContinue }
        throw "Mi aspettavo un solo profile.toml nello ZIP/cartella, ne ho trovati $($profileFiles.Count)."
    }
    $resolvedTitleAssets = Split-Path -Parent $profileFiles[0].FullName
    if (-not (Test-Path -LiteralPath (Join-Path $resolvedTitleAssets 'bcpack-tables.bin') -PathType Leaf)) {
        if ($tempAssets) { Remove-Item -LiteralPath $tempAssets -Recurse -Force -ErrorAction SilentlyContinue }
        throw 'Nel profilo manca bcpack-tables.bin.'
    }
}
if (-not (Test-Path -LiteralPath (Join-Path $repo 'Cargo.toml'))) {
    throw 'Esegui build.bat dalla cartella principale della repository.'
}
if (-not (Test-Path -LiteralPath $buildScript)) {
    throw "Script di compilazione non trovato: $buildScript"
}
if (-not (Test-Path -LiteralPath (Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'))) {
    throw 'Manca il compilatore C# .NET Framework incluso in Windows.'
}

function Require-WinGet {
    if (-not (Get-Command winget.exe -ErrorAction SilentlyContinue)) {
        Write-Host 'winget non e'' installato. Apro la pagina Microsoft Store di App Installer.' -ForegroundColor Yellow
        Start-Process 'ms-windows-store://pdp/?ProductId=9NBLGGH4NNS1'
        throw 'Installa o aggiorna App Installer, poi riesegui build.bat.'
    }
}

function Install-WinGetPackage {
    param(
        [Parameter(Mandatory = $true)][string]$Id,
        [string[]]$ExtraArgs = @()
    )
    Require-WinGet
    Write-Host "Installazione: $Id" -ForegroundColor Cyan
    & winget.exe install --id $Id --exact --accept-package-agreements --accept-source-agreements @ExtraArgs
    if ($LASTEXITCODE -ne 0) {
        throw "winget non ha completato l''installazione di $Id (codice $LASTEXITCODE)."
    }
}

function Find-VsDevCmd {
    if (-not (Test-Path -LiteralPath $vswhere)) { return $null }
    $found = & $vswhere -latest -products '*' -version '[17.0,18.0)' -requires 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64' -find 'Common7\Tools\VsDevCmd.bat' 2>$null
    return ($found | Select-Object -First 1)
}

Write-Host ''
Write-Host '=== FOXHOUND: SETUP E BUILD WINDOWS ===' -ForegroundColor Cyan
Write-Host 'Verifico e installo gli strumenti mancanti, poi compilo launcher e runtime.'
Write-Host 'Le installazioni di Visual Studio potrebbero richiedere conferma UAC.'
Write-Host ''

# Git is part of the documented source-build toolset; it is installed only if missing.
if (-not (Get-Command git.exe -ErrorAction SilentlyContinue)) {
    Install-WinGetPackage -Id 'Git.Git' -ExtraArgs @('--silent')
    $gitPaths = @(
        (Join-Path $env:ProgramFiles 'Git\cmd'),
        (Join-Path $env:LOCALAPPDATA 'Programs\Git\cmd')
    ) | Where-Object { Test-Path -LiteralPath $_ }
    if ($gitPaths) { $env:Path = (($gitPaths -join ';') + ';' + $env:Path) }
}
if (-not (Get-Command git.exe -ErrorAction SilentlyContinue)) {
    throw 'Git risulta installato ma non e'' disponibile nel PATH. Riapri il terminale e riprova.'
}

# Rustup reads the exact compiler version, components and target from rust-toolchain.toml.
$env:Path = $cargoBin + ';' + $env:Path
if (-not (Get-Command rustup.exe -ErrorAction SilentlyContinue)) {
    Install-WinGetPackage -Id 'Rustlang.Rustup' -ExtraArgs @('--silent')
    $env:Path = $cargoBin + ';' + (Join-Path $env:USERPROFILE '.cargo\bin') + ';' + $env:Path
}
if (-not (Get-Command rustup.exe -ErrorAction SilentlyContinue) -or
    -not (Get-Command cargo.exe -ErrorAction SilentlyContinue)) {
    throw 'Rustup/Cargo non e'' disponibile nel PATH. Chiudi e riapri la finestra, poi riprova.'
}

# Install or complete the VS 2022 C++ workload (MSVC linker/compiler + Windows SDK).
$vsDevCmd = Find-VsDevCmd
if (-not $vsDevCmd) {
    $vsInstall = $null
    if (Test-Path -LiteralPath $vswhere) {
        $vsInstall = & $vswhere -latest -products '*' -version '[17.0,18.0)' -property installationPath 2>$null |
            Select-Object -First 1
    }
    if ($vsInstall -and (Test-Path -LiteralPath $vsInstaller)) {
        Write-Host 'Aggiungo il workload C++ all''installazione Visual Studio 2022 esistente...' -ForegroundColor Cyan
        & $vsInstaller modify --installPath $vsInstall --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended --passive --norestart --wait
        if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 3010) {
            throw "Visual Studio Installer ha restituito il codice $LASTEXITCODE."
        }
        if ($LASTEXITCODE -eq 3010) {
            throw 'Visual Studio richiede un riavvio di Windows. Riavvia e riesegui build.bat.'
        }
    }
    else {
        Install-WinGetPackage -Id 'Microsoft.VisualStudio.2022.BuildTools' -ExtraArgs @(
            '--override',
            '--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
        )
    }
    $vsDevCmd = Find-VsDevCmd
}
if (-not $vsDevCmd) {
    throw 'Non trovo VsDevCmd di Visual Studio 2022 con i componenti C++ x64. Verifica il workload Desktop development with C++ e Windows SDK.'
}

# Install the pinned Rust compiler, target and components from the repository manifest.
Push-Location $repo
try {
    Write-Host 'Installazione/verifica della toolchain Rust fissata dal progetto...' -ForegroundColor Cyan
    & rustup.exe toolchain install
    if ($LASTEXITCODE -ne 0) {
        throw "rustup toolchain install e'' fallito (codice $LASTEXITCODE)."
    }
}
finally {
    Pop-Location
}

# The existing packaging script is run inside the Visual Studio developer environment
# so cargo can find cl.exe, link.exe and the Windows SDK libraries.
$command = 'call "' + $vsDevCmd + '" -no_logo -arch=x64 -host_arch=x64 && powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "' + $buildScript + '" -Package'
if ($resolvedTitleAssets) {
    $command += ' -TitleAssetsDir "' + $resolvedTitleAssets + '"'
}
if ($TitleExe) {
    $command += ' -TitleExe "' + $TitleExe + '"'
}

Write-Host ''
Write-Host 'Compilazione del pacchetto Foxhound...' -ForegroundColor Cyan
Push-Location $repo
try {
    & $env:ComSpec /d /s /c $command
    if ($LASTEXITCODE -ne 0) {
        throw "La compilazione o il packaging sono falliti (codice $LASTEXITCODE)."
    }
}
finally {
    Pop-Location
    if ($tempAssets -and (Test-Path -LiteralPath $tempAssets)) {
        Remove-Item -LiteralPath $tempAssets -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$outputDir = Join-Path $repo 'target\foxhound-windows-x64'
$outputZip = Join-Path $repo 'target\foxhound-windows-x64.zip'
Write-Host ''
Write-Host 'BUILD COMPLETATA' -ForegroundColor Green
Write-Host "Cartella: $outputDir"
Write-Host "Archivio: $outputZip"
Write-Host 'Il pacchetto e'' portabile: estrailo e avvia Foxhound.exe.'
if (Test-Path -LiteralPath $outputDir) {
    Start-Process explorer.exe -ArgumentList ('"' + $outputDir + '"')
}
