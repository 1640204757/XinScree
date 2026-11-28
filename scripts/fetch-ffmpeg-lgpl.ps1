param(
    [switch]$Force
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$VendorDir = Join-Path $RootDir "vendor\ffmpeg-lgpl"
$DownloadUrl = "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-11-27-12-42/ffmpeg-n8.1.3-41-ga8029b6528-win64-lgpl-shared-8.1.zip"
$ArchiveName = "ffmpeg-n8.1.3-41-ga8029b6528-win64-lgpl-shared-8.1.zip"
$ExpectedSha256 = "bb63313643f91add6ab97f546c216b07378476f4953f983c9e1c8875f4ff9558"

$MarkerFile = Join-Path $VendorDir ".verified-sha256"
if (-not $Force -and (Test-Path (Join-Path $VendorDir "include\libavformat\avformat.h")) -and (Test-Path (Join-Path $VendorDir "lib\avformat.lib"))) {
    Write-Host "FFmpeg LGPL SDK already present at $VendorDir"
    exit 0
}

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("xinscreen-ffmpeg-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

try {
    $ZipPath = Join-Path $TempDir $ArchiveName
    Write-Host "Downloading $DownloadUrl ..."
    Invoke-WebRequest -Uri $DownloadUrl -OutFile $ZipPath -UseBasicParsing

    $ActualSha256 = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host "Downloaded SHA-256: $ActualSha256"
    if ($ExpectedSha256 -and ($ActualSha256 -ne $ExpectedSha256.ToLowerInvariant())) {
        throw "SHA-256 mismatch! Expected $ExpectedSha256, got $ActualSha256"
    }

    $ExtractDir = Join-Path $TempDir "extract"
    Expand-Archive -Path $ZipPath -DestinationPath $ExtractDir -Force

    $TopFolder = Get-ChildItem -Path $ExtractDir -Directory | Select-Object -First 1
    if (-not $TopFolder) {
        throw "Unexpected archive structure: no top-level directory found."
    }

    if (Test-Path $VendorDir) {
        Remove-Item -Path $VendorDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path $VendorDir -Force | Out-Null

    foreach ($sub in @("bin", "include", "lib")) {
        $src = Join-Path $TopFolder.FullName $sub
        if (-not (Test-Path $src)) {
            throw "Missing expected directory '$sub' in extracted FFmpeg archive."
        }
        Copy-Item -Path $src -Destination (Join-Path $VendorDir $sub) -Recurse -Force
    }

    foreach ($doc in @("LICENSE.txt", "README.txt")) {
        $docSrc = Join-Path $TopFolder.FullName $doc
        if (Test-Path $docSrc) {
            Copy-Item -Path $docSrc -Destination (Join-Path $VendorDir $doc) -Force
        }
    }

    Set-Content -Path $MarkerFile -Value $ActualSha256 -Encoding ascii
    Write-Host "Extracted FFmpeg LGPL SDK to $VendorDir"
}
finally {
    if (Test-Path $TempDir) {
        Remove-Item -Path $TempDir -Recurse -Force
    }
}
