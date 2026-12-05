# Builds the launcher (launcher\Launcher.cs) into target\launcher\Foxhound.exe with the C# compiler of the
# .NET Framework that Windows 10 and 11 have; nothing to install.
#   .\scripts\build-launcher.ps1
#   .\scripts\build-launcher.ps1 -Package     also builds victory.exe (profile dist: one optimized unit, x86-64-v3; without this PC's paths in it)
#                                             and puts the portable package in target\foxhound-windows-x64 and its .zip
#   .\scripts\build-launcher.ps1 -Package -Diagnostics
#                                             also builds victory-diag.exe (profile diag + diagnostics feature)
#                                             so the launcher's D3D12 diagnostic mode is available.
param(
    [switch]$Package,
    [switch]$Diagnostics,
    # Optional private title files. Never committed to this repository or uploaded to Releases.
    [string]$TitleAssetsDir = $env:FOXHOUND_TITLE_ASSETS,
    [string]$TitleExe = $env:FOXHOUND_TITLE_EXE
)
$ErrorActionPreference = 'Stop'

# Keep the table-section expression in one place and exercise it even on a launcher-only build.
# This catches malformed expressions before the longer Rust package build starts.
$tableSectionPattern = '(?ms)^\[\[table\]\]\s*(.*?)(?=^\[\[table\]\]|\z)'
$tableSectionProbe = @'
[[table]]
name = "first"
file = "first.bin"

[[table]]
name = "second"
file = "second.bin"
'@
if ([regex]::Matches($tableSectionProbe, $tableSectionPattern).Count -ne 2) {
    throw 'The title-profile table parser failed its self-test.'
}

if ((-not [string]::IsNullOrWhiteSpace($TitleAssetsDir) -or -not [string]::IsNullOrWhiteSpace($TitleExe)) -and -not $Package) {
    throw 'TitleAssetsDir/TitleExe are used only with -Package.'
}
if ($Diagnostics -and -not $Package) {
    throw 'Diagnostics is used only with -Package.'
}
if (-not [string]::IsNullOrWhiteSpace($TitleExe) -and [string]::IsNullOrWhiteSpace($TitleAssetsDir)) {
    throw 'Give -TitleAssetsDir together with -TitleExe.'
}
$repo = Split-Path $PSScriptRoot -Parent
$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
if (-not (Test-Path $csc)) { throw "No $csc (the .NET Framework 4 compiler)." }
$out = Join-Path $repo 'target\launcher'
New-Item -ItemType Directory -Force $out | Out-Null
$exe = Join-Path $out 'Foxhound.exe'
& $csc -nologo -target:winexe -platform:x64 -optimize+ "-out:$exe" -r:System.dll -r:System.Drawing.dll -r:System.Windows.Forms.dll (Join-Path $repo 'launcher\Launcher.cs')
if ($LASTEXITCODE -ne 0) { throw 'the launcher did not compile' }
"built $exe"
if ($Package) {
    # The layer, built here so that no path of this PC is left in the program (the compiler writes source paths
    # into it for its error messages): into a target folder of its own, so the usual one keeps its build.
    # CARGO_ENCODED_RUSTFLAGS and not RUSTFLAGS: cargo splits RUSTFLAGS at spaces, so a user name or a checkout
    # path with a space in it reaches the compiler in pieces ("--remap-path-prefix must contain '=' between FROM
    # and TO"). The encoded form is split at U+001F instead, which no path can hold, so the paths arrive whole.
    $sep = [char]0x1f
    $env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$($env:USERPROFILE)=~${sep}--remap-path-prefix=$repo=.${sep}-C${sep}target-cpu=x86-64-v3"
    Push-Location $repo
    # (cargo writes its progress to the error stream: that must not end this script)
    $ErrorActionPreference = 'Continue'
    try { & cargo build --profile dist --locked -p victory --target-dir (Join-Path $repo 'target\dist'); $built = $LASTEXITCODE }
    finally { Pop-Location; Remove-Item Env:CARGO_ENCODED_RUSTFLAGS; $ErrorActionPreference = 'Stop' }
    if ($built -ne 0) { throw 'the layer did not build' }
    $victory = Join-Path $repo 'target\dist\dist\victory.exe'
    $victoryDiag = $null
    if ($Diagnostics) {
        # The launcher selects this binary only when "Layer build: Diagnostics" is chosen.
        # Keep it separate: the normal game run remains the optimized dist build.
        $diagTarget = Join-Path $repo 'target\diagnostics'
        $sep = [char]0x1f
        $env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$($env:USERPROFILE)=~\${sep}--remap-path-prefix=$repo=.\${sep}-C\${sep}target-cpu=x86-64-v3"
        Push-Location $repo
        $ErrorActionPreference = 'Continue'
        try {
            & cargo build --profile diag --locked -p victory --features diagnostics --target-dir $diagTarget
            $diagBuilt = $LASTEXITCODE
        }
        finally {
            Pop-Location
            Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
            $ErrorActionPreference = 'Stop'
        }
        if ($diagBuilt -ne 0) { throw 'the diagnostics layer did not build' }
        $victoryDiag = Join-Path $diagTarget 'diag\victory.exe'
        if (-not (Test-Path -LiteralPath $victoryDiag -PathType Leaf)) {
            throw "The diagnostics build did not produce $victoryDiag"
        }
    }

    $dir = Join-Path $repo 'target\foxhound-windows-x64'
    Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force $dir | Out-Null
    Copy-Item $exe, $victory $dir
    if ($Diagnostics) {
        Copy-Item -LiteralPath $victoryDiag -Destination (Join-Path $dir 'victory-diag.exe')
    }
    Copy-Item (Join-Path $repo 'launcher\README.txt') $dir
    Copy-Item (Join-Path $repo 'LICENSE') $dir
    Copy-Item (Join-Path $repo 'THIRD_PARTY_NOTICES.md') $dir

    # Private title files are staged only in target (never in source control or a public release).
    # Table filenames come from profile.toml. The BCPack decoder also discovers bcpack-tables.bin by filename;
    # some title profiles name that same file as a table such as "settings.offset", not "bcpack".
    if (-not [string]::IsNullOrWhiteSpace($TitleAssetsDir)) {
        if (-not (Test-Path -LiteralPath $TitleAssetsDir -PathType Container)) {
            throw "No title-assets folder: $TitleAssetsDir"
        }
        $assets = (Resolve-Path -LiteralPath $TitleAssetsDir).Path
        $profileSource = Join-Path $assets 'profile.toml'
        $bcpackSource = Join-Path $assets 'bcpack-tables.bin'
        if (-not (Test-Path -LiteralPath $profileSource -PathType Leaf)) { throw "Missing $profileSource" }
        if (-not (Test-Path -LiteralPath $bcpackSource -PathType Leaf)) { throw "Missing $bcpackSource" }
        $profileText = Get-Content -LiteralPath $profileSource -Raw
        $tableFiles = @{}
        foreach ($match in [regex]::Matches($profileText, $tableSectionPattern)) {
            $section = $match.Groups[1].Value
            $nameMatch = [regex]::Match($section, '(?m)^\s*name\s*=\s*"([^"]+)"')
            $fileMatch = [regex]::Match($section, '(?m)^\s*file\s*=\s*"([^"]+)"')
            if ($nameMatch.Success -and $fileMatch.Success) {
                $tableFiles[$nameMatch.Groups[1].Value] = $fileMatch.Groups[1].Value
            }
        }
        # Keep the private profile files beside Foxhound.exe and victory.exe, matching the
        # portable package layout. They are copied only into target, never into the repository.
        $profileDir = $dir
        Copy-Item -LiteralPath $profileSource -Destination (Join-Path $profileDir 'profile.toml')
        # The BCPack fallback looks for bcpack*.bin in profile/game/launcher folders, even when
        # profile.toml names that same file under another logical table name (e.g. settings.offset).
        if (-not ($tableFiles.Values -contains 'bcpack-tables.bin')) {
            Copy-Item -LiteralPath $bcpackSource -Destination (Join-Path $profileDir 'bcpack-tables.bin')
        }
        foreach ($name in $tableFiles.Keys) {
            $fileName = $tableFiles[$name]
            if ([IO.Path]::GetFileName($fileName) -ne $fileName) {
                throw "A title table must be a filename beside profile.toml: $fileName"
            }
            $tableSource = Join-Path $assets $fileName
            if (-not (Test-Path -LiteralPath $tableSource -PathType Leaf)) {
                throw "profile.toml names table '$name' but its file is missing: $tableSource"
            }
            Copy-Item -LiteralPath $tableSource -Destination (Join-Path $profileDir $fileName)
        }

        if (-not [string]::IsNullOrWhiteSpace($TitleExe)) {
            if (-not (Test-Path -LiteralPath $TitleExe -PathType Leaf)) { throw "No title executable: $TitleExe" }
            $oldProfileDir = $env:VICTORY_TITLE_PROFILE_DIR
            try {
                $env:VICTORY_TITLE_PROFILE_DIR = $profileDir
                $statusLines = @(& $victory title-profile status $TitleExe 2>&1)
                $statusExit = $LASTEXITCODE
                $statusLine = ($statusLines | ForEach-Object { "$_" } | Where-Object { $_ -like 'PROFILE *' } | Select-Object -First 1)
                if ($statusExit -ne 0 -or $statusLine -notmatch '^PROFILE loaded ' -or
                    $statusLine -notmatch '\| tables=ok(\s|\|)' -or $statusLine -notmatch '\| bcpack=ok(\s|\|)') {
                    throw "The title profile did not validate against $TitleExe. foxhound said: $statusLine"
                }
                Write-Host "validated private title profile: $statusLine"
            } finally {
                if ($null -eq $oldProfileDir) { Remove-Item Env:VICTORY_TITLE_PROFILE_DIR -ErrorAction SilentlyContinue }
                else { $env:VICTORY_TITLE_PROFILE_DIR = $oldProfileDir }
            }
        }
        Write-Host "staged private title assets in $profileDir (local package output only; do not commit or publish it)"
    }

    # AMD's signed DirectX 12 FSR upscaling and frame-generation runtimes. The downloader
    # pins the official FidelityFX SDK v2.4.0 blobs and checks AMD Authenticode signatures.
    # Keep the download cache outside the package: only the required runtime DLLs and license
    # are copied into the portable output's fidelityfx folder.
    $ffxFetcher = Join-Path $repo 'scripts\get-fidelityfx.ps1'
    if (-not (Test-Path -LiteralPath $ffxFetcher -PathType Leaf)) {
        throw "Missing FidelityFX downloader: $ffxFetcher"
    }
    $ffxCache = Join-Path $repo 'target\cache\amd-fidelityfx-v2.4.0'
    & $ffxFetcher -Destination $ffxCache
    $ffxDir = Join-Path $dir 'fidelityfx'
    New-Item -ItemType Directory -Force $ffxDir | Out-Null
    Copy-Item -Path (Join-Path $ffxCache '*') -Destination $ffxDir -Recurse -Force
    foreach ($required in @(
        'amd_fidelityfx_upscaler_dx12.dll',
        'amd_fidelityfx_loader_dx12.dll',
        'amd_fidelityfx_framegeneration_dx12.dll',
        'AMD-FidelityFX-SDK-LICENSE.md'
    )) {
        if (-not (Test-Path -LiteralPath (Join-Path $ffxDir $required) -PathType Leaf)) {
            throw "The local package is missing fidelityfx\$required"
        }
    }
    Write-Host "staged AMD FidelityFX SDK v2.4.0 in $ffxDir"

    # Windows-10-Patch: the Agility SDK runtime beside victory.exe (see apps\victory\src\agility.rs)
    $agility = Join-Path $repo 'agility\D3D12'
    if (Test-Path $agility) { Copy-Item -Recurse $agility $dir }
    $zip = "$dir.zip"
    Remove-Item $zip -ErrorAction SilentlyContinue
    Compress-Archive -Path (Join-Path $dir '*') -DestinationPath $zip
    Get-ChildItem $dir, $zip | ForEach-Object { '{0,12:N0}  {1}  {2}' -f $_.Length, (Get-FileHash $_.FullName -Algorithm SHA256).Hash, $_.Name }
}
