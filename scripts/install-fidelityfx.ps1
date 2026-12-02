#requires -Version 5.1
[CmdletBinding()]
param([Parameter(Mandatory = $true)][string]$Destination)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

# Foxhound's runtime adapter targets the AMD FidelityFX SDK 2.x ABI.
# Pin the SDK tag so a rebuild is reproducible and never downloads arbitrary latest binaries.
$version = 'v2.4.0'
$base = "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/$version"
$files = @(
    @{ Name = 'amd_fidelityfx_loader_dx12.dll'; Path = 'Kits/FidelityFX/signedbin/amd_fidelityfx_loader_dx12.dll'; Min = 16000 },
    @{ Name = 'amd_fidelityfx_upscaler_dx12.dll'; Path = 'Kits/FidelityFX/signedbin/amd_fidelityfx_upscaler_dx12.dll'; Min = 10000000 },
    @{ Name = 'amd_fidelityfx_framegeneration_dx12.dll'; Path = 'Kits/FidelityFX/signedbin/amd_fidelityfx_framegeneration_dx12.dll'; Min = 5000000 }
)

function Assert-AmdSignature([string]$Path) {
    $sig = Get-AuthenticodeSignature -LiteralPath $Path
    if ($sig.Status -ne [System.Management.Automation.SignatureStatus]::Valid) {
        throw "AMD signature verification failed for '$Path': status=$($sig.Status); detail=$($sig.StatusMessage)"
    }
    if ($sig.SignerCertificate.Subject -notmatch 'Advanced Micro Devices') {
        throw "The downloaded DLL is not signed by Advanced Micro Devices: $($sig.SignerCertificate.Subject)"
    }
}

$dest = [IO.Path]::GetFullPath($Destination)
New-Item -ItemType Directory -Force -Path $dest | Out-Null
$versionFile = Join-Path $dest 'AMD-FidelityFX-SDK-VERSION.txt'

# Reuse only a complete installation whose signatures still verify.
$alreadyInstalled = (Test-Path -LiteralPath $versionFile) -and
    ((Get-Content -LiteralPath $versionFile -Raw) -match [regex]::Escape($version))
if ($alreadyInstalled) {
    foreach ($file in $files) {
        $path = Join-Path $dest $file.Name
        if (-not (Test-Path -LiteralPath $path) -or (Get-Item -LiteralPath $path).Length -lt $file.Min) {
            $alreadyInstalled = $false
            break
        }
        try { Assert-AmdSignature $path } catch { $alreadyInstalled = $false; break }
    }
}
if ($alreadyInstalled) {
    Write-Host "[OK] AMD FidelityFX SDK $version is already installed and verified."
    exit 0
}

$stage = Join-Path $env:TEMP ("Foxhound-FidelityFX-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $stage | Out-Null
try {
    Write-Host "[FSR] Downloading official AMD FidelityFX SDK $version DirectX 12 binaries..."
    foreach ($file in $files) {
        $download = Join-Path $stage $file.Name
        $url = "$base/$($file.Path)"
        Write-Host "[FSR] Downloading $($file.Name)..."
        Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $download -TimeoutSec 600 -Headers @{ 'User-Agent' = 'Foxhound-Setup/1.0' }
        if (-not (Test-Path -LiteralPath $download) -or (Get-Item -LiteralPath $download).Length -lt $file.Min) {
            throw "AMD download was incomplete: $($file.Name)"
        }
        Assert-AmdSignature $download
        Write-Host "[OK] Valid AMD signature: $($file.Name)"
    }

    $license = Join-Path $stage 'AMD-FidelityFX-SDK-LICENSE.md'
    Invoke-WebRequest -UseBasicParsing -Uri "$base/Kits/FidelityFX/docs/license.md" -OutFile $license -TimeoutSec 120 -Headers @{ 'User-Agent' = 'Foxhound-Setup/1.0' }
    if (-not (Test-Path -LiteralPath $license) -or (Get-Content -LiteralPath $license -Raw) -notmatch 'REDISTRIBUTION') {
        throw 'The AMD FidelityFX SDK license could not be downloaded or validated.'
    }

    $notice = Join-Path $stage 'AMD-FidelityFX-3RDPARTY-NOTICE.md'
    Invoke-WebRequest -UseBasicParsing -Uri "$base/3rdpartynotice.md" -OutFile $notice -TimeoutSec 120 -Headers @{ 'User-Agent' = 'Foxhound-Setup/1.0' }

    foreach ($file in $files) {
        Copy-Item -LiteralPath (Join-Path $stage $file.Name) -Destination (Join-Path $dest $file.Name) -Force
    }
    Copy-Item -LiteralPath $license -Destination (Join-Path $dest 'AMD-FidelityFX-SDK-LICENSE.md') -Force
    Copy-Item -LiteralPath $notice -Destination (Join-Path $dest 'AMD-FidelityFX-3RDPARTY-NOTICE.md') -Force
    foreach ($file in $files) { Assert-AmdSignature (Join-Path $dest $file.Name) }

    @(
        "AMD FidelityFX SDK $version"
        "Source: https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/releases/tag/$version"
        'Contents: signed DX12 loader, FSR upscaler, and FSR frame-generation provider.'
        'The SDK license and third-party notices are included in this folder.'
    ) | Set-Content -LiteralPath $versionFile -Encoding UTF8

    Write-Host "[OK] AMD FidelityFX SDK $version installed and verified in: $dest" -ForegroundColor Green
}
finally {
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue }
}
