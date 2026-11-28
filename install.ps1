#Requires -Version 5.1
param([string]$ArchivePath)

$ErrorActionPreference = 'Stop'
$releaseVersion = '0.5.0'
$assetName = 'mixly-x86_64-pc-windows-msvc.zip'
$baseUrl = "https://github.com/Zyl0812/mixly/releases/download/v$releaseVersion"
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\mixly'
$executable = Join-Path $installDir 'mixly.exe'
$attemptId = [guid]::NewGuid().ToString('N')
$candidate = Join-Path $installDir "mixly-$attemptId.exe"
$download = Join-Path ([IO.Path]::GetTempPath()) "mixly-$attemptId.zip"

try {
    if ($ArchivePath) {
        $archive = (Get-Item -LiteralPath $ArchivePath -ErrorAction Stop).FullName
    } else {
        $archive = $download
        Write-Host "==> downloading Mixly $releaseVersion"
        Invoke-WebRequest -UseBasicParsing -Uri "$baseUrl/$assetName" -OutFile $archive
        Invoke-WebRequest -UseBasicParsing -Uri "$baseUrl/$assetName.sha256" -OutFile "$archive.sha256"
    }

    if (Test-Path -LiteralPath "$archive.sha256") {
        $checksum = (Get-Content -LiteralPath "$archive.sha256" -Raw).Trim()
        $expected = ($checksum -split '\s+')[0]
        if ($expected -notmatch '^[a-fA-F0-9]{64}$' -or
            (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash -ne $expected) {
            throw "SHA-256 mismatch for $archive. Download the matching ZIP and .sha256 again."
        }
    }

    New-Item -ItemType Directory -Force -Path $installDir | Out-Null
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        $entry = $zip.GetEntry('mixly.exe')
        if (!$entry) { throw 'The archive is missing mixly.exe at its root.' }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $candidate)
    } finally {
        $zip.Dispose()
    }

    $reported = (& $candidate --version) -join ' '
    if ($LASTEXITCODE -ne 0 -or $reported -cne "mixly $releaseVersion") {
        throw "Expected mixly $releaseVersion in the archive, got '$reported'."
    }
    if (Test-Path -LiteralPath $executable) {
        if ((Get-FileHash -LiteralPath $candidate).Hash -ne (Get-FileHash -LiteralPath $executable).Hash) {
            try {
                [IO.File]::Replace($candidate, $executable, [System.Management.Automation.Language.NullString]::Value)
            } catch [IO.IOException] {
                throw "Could not replace $executable. Close any running Mixly session and retry. $($_.Exception.Message)"
            }
        }
    } else {
        [IO.File]::Move($candidate, $executable)
    }
} finally {
    foreach ($file in @($candidate, $download, "$download.sha256")) {
        if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file }
    }
}

foreach ($scope in 'User', 'Process') {
    $pathValue = [Environment]::GetEnvironmentVariable('Path', $scope)
    $entries = @($pathValue -split ';' | ForEach-Object { $_.Trim().Trim('"').TrimEnd('\') })
    if ($entries -notcontains $installDir) {
        $newPath = (@($pathValue, $installDir) | Where-Object { $_ }) -join ';'
        [Environment]::SetEnvironmentVariable('Path', $newPath, $scope)
    }
}
Write-Host "==> installed $reported at $executable"

if (-not (Get-Command mpv -ErrorAction SilentlyContinue)) {
    if (Get-Command winget -ErrorAction SilentlyContinue) {
        winget install --id shinchiro.mpv -e --accept-package-agreements --accept-source-agreements
        if ($LASTEXITCODE -ne 0) { Write-Warning 'mpv installation failed. Install mpv or configure player.mpv_path before playback.' }
    } elseif (Get-Command scoop -ErrorAction SilentlyContinue) {
        scoop install mpv
        if ($LASTEXITCODE -ne 0) { Write-Warning 'mpv installation failed. Install mpv or configure player.mpv_path before playback.' }
    } else {
        Write-Warning 'Install mpv from https://mpv.io/installation/ or configure player.mpv_path before playback.'
    }
}

Write-Host 'Open a new terminal if needed. Check: mixly --version    Start: mixly tui'
Write-Host 'Claude Code: mixly statusline install'
Write-Host 'Claude plugin: claude plugin marketplace add Zyl0812/mixly --scope user'
Write-Host '               claude plugin install mixly@mixly --scope user'
Write-Host '               /reload-plugins'
Write-Host 'Other agents: mixly skill install codex --global (or grok / pi)'
