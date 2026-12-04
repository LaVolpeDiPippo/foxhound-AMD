[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Destination
)

$ErrorActionPreference = 'Stop'
$version = 'v2.4.0'
$baseUrl = "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/$version/Kits/FidelityFX"
$signedBinUrl = "$baseUrl/signedbin"

# These are the exact DirectX 12 binaries used by Foxhound. Their sizes and Git blob
# IDs are pinned to AMD's official v2.4.0 tag so a proxy, mirror or changed download
# cannot silently replace them.
$files = @(
    [pscustomobject]@{
        Name = 'amd_fidelityfx_upscaler_dx12.dll'
        Size = 57664272
        GitBlob = '6d01d9f52c412fc336350f04e948eb1bee196a38'
    },
    [pscustomobject]@{
        Name = 'amd_fidelityfx_loader_dx12.dll'
        Size = 39184
        GitBlob = 'f1afee09dd3bcded005c722b1e94befb3ee3f9e6'
    },
    [pscustomobject]@{
        Name = 'amd_fidelityfx_framegeneration_dx12.dll'
        Size = 29679376
        GitBlob = '445674331676665f18b5acd1b3c8621629cb0e75'
    }
)

function Get-GitBlobSha1 {
    param([Parameter(Mandatory = $true)][string]$Path)

    $item = Get-Item -LiteralPath $Path
    $sha1 = [System.Security.Cryptography.SHA1]::Create()
    $stream = [System.IO.File]::OpenRead($Path)
    try {
        $headerText = 'blob ' + $item.Length + [char]0
        $header = [System.Text.Encoding]::ASCII.GetBytes($headerText)
        [void]$sha1.TransformBlock($header, 0, $header.Length, $header, 0)

        $buffer = New-Object byte[] (1024 * 1024)
        while (($read = $stream.Read($buffer, 0, $buffer.Length)) -gt 0) {
            [void]$sha1.TransformBlock($buffer, 0, $read, $buffer, 0)
        }

        [void]$sha1.TransformFinalBlock([byte[]]@(), 0, 0)
        return ([System.BitConverter]::ToString($sha1.Hash).Replace('-', '').ToLowerInvariant())
    }
    finally {
        $stream.Dispose()
        $sha1.Dispose()
    }
}

function Test-PinnedFile {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)]$Spec
    )

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $false }
    if ((Get-Item -LiteralPath $Path).Length -ne $Spec.Size) { return $false }
    return ((Get-GitBlobSha1 -Path $Path) -eq $Spec.GitBlob)
}

function Download-OfficialFile {
    param(
        [Parameter(Mandatory = $true)][string]$Uri,
        [Parameter(Mandatory = $true)][string]$Path
    )

    $temporary = "$Path.download"
    Remove-Item -LiteralPath $temporary -Force -ErrorAction SilentlyContinue
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        try {
            Invoke-WebRequest -UseBasicParsing -Uri $Uri -OutFile $temporary -TimeoutSec 300
            Move-Item -LiteralPath $temporary -Destination $Path -Force
            return
        }
        catch {
            Remove-Item -LiteralPath $temporary -Force -ErrorAction SilentlyContinue
            if ($attempt -eq 3) {
                throw "Download non riuscito da AMD/GitHub ($Uri): $($_.Exception.Message)"
            }
            Start-Sleep -Seconds 2
        }
    }
}

# Windows PowerShell 5.1 on older installations may otherwise negotiate TLS 1.0.
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
New-Item -ItemType Directory -Force -Path $Destination | Out-Null
$Destination = (Resolve-Path -LiteralPath $Destination).Path

foreach ($spec in $files) {
    $target = Join-Path $Destination $spec.Name
    if (Test-PinnedFile -Path $target -Spec $spec) {
        Write-Host "Gia' verificato: $($spec.Name)"
    }
    else {
        Write-Host ("Download AMD FidelityFX SDK " + $version + ": " + $spec.Name) -ForegroundColor Cyan
        Remove-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue
        Download-OfficialFile -Uri "$signedBinUrl/$($spec.Name)" -Path $target

        if ((Get-Item -LiteralPath $target).Length -ne $spec.Size) {
            throw "Dimensione inattesa per $($spec.Name)."
        }
        $actualBlob = Get-GitBlobSha1 -Path $target
        if ($actualBlob -ne $spec.GitBlob) {
            Remove-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue
            throw "Hash Git non corrispondente per $($spec.Name): $actualBlob"
        }
    }

    # The pinned Git blob is AMD's exact signed binary. Also ask Windows to verify its
    # Authenticode signature and publisher before it is put into the portable package.
    $signature = Get-AuthenticodeSignature -FilePath $target
    if ($signature.Status -ne 'Valid' -or
        $null -eq $signature.SignerCertificate -or
        $signature.SignerCertificate.Subject -notmatch '(?i)Advanced Micro Devices') {
        throw "Firma Authenticode AMD non valida per $($spec.Name): $($signature.Status)"
    }
}

$licensePath = Join-Path $Destination 'AMD-FidelityFX-SDK-LICENSE.md'
if (-not (Test-Path -LiteralPath $licensePath -PathType Leaf)) {
    Write-Host ("Download della licenza AMD FidelityFX SDK " + $version + "...") -ForegroundColor Cyan
    Download-OfficialFile -Uri "$baseUrl/docs/license.md" -Path $licensePath
}
$licenseText = Get-Content -LiteralPath $licensePath -Raw
if ($licenseText -notmatch 'REDISTRIBUTION: Permission' -or
    $licenseText -notmatch 'No reverse engineering' -or
    $licenseText -notmatch 'Advanced Micro Devices') {
    Remove-Item -LiteralPath $licensePath -Force -ErrorAction SilentlyContinue
    throw 'La licenza AMD FidelityFX scaricata non supera il controllo.'
}

Write-Host ("AMD FidelityFX SDK " + $version + " verificato: upscaling, loader e frame generation.")
