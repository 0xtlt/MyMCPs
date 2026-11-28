# Install the `mymcp` CLI binary from GitHub Releases (Windows).
#
# Usage:
#   irm https://raw.githubusercontent.com/0xtlt/MyMCPs/main/scripts/install.ps1 | iex
#
# Environment variables:
#   MYMCP_VERSION      Exact release tag to install (e.g. v0.5.0); defaults to latest stable
#   MYMCP_INSTALL_DIR  Destination directory; defaults to %LOCALAPPDATA%\Programs\mymcp\bin

$ErrorActionPreference = 'Stop'

$Repo = '0xtlt/MyMCPs'
$Target = 'x86_64-pc-windows-msvc'
$InstallDir = if ($env:MYMCP_INSTALL_DIR) {
    $env:MYMCP_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA 'Programs\mymcp\bin'
}

if ($env:MYMCP_VERSION) {
    $Tag = $env:MYMCP_VERSION
} else {
    $Release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest"
    $Tag = $Release.tag_name
    if (-not $Tag) {
        throw 'Could not determine the latest MyMCPs release tag.'
    }
}

$Archive = "mymcp-$Tag-$Target.zip"
$Checksums = "mymcp-$Tag-checksums.txt"
$BaseUrl = "https://github.com/$Repo/releases/download/$Tag"

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("mymcp-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    $ArchivePath = Join-Path $TmpDir $Archive
    $ChecksumsPath = Join-Path $TmpDir $Checksums

    Write-Host "Downloading $Archive..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath
    Invoke-WebRequest -Uri "$BaseUrl/$Checksums" -OutFile $ChecksumsPath

    $Expected = $null
    foreach ($Line in Get-Content $ChecksumsPath) {
        $Parts = $Line -split '\s+'
        if ($Parts.Length -ge 2 -and ($Parts[1] -eq $Archive -or $Parts[1] -eq "*$Archive")) {
            $Expected = $Parts[0].ToLowerInvariant()
            break
        }
    }
    if (-not $Expected) {
        throw "Checksum for $Archive not found in $Checksums."
    }

    $Actual = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected) {
        throw "SHA-256 checksum mismatch for $Archive."
    }

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    Expand-Archive -Path $ArchivePath -DestinationPath $InstallDir -Force

    $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not ($UserPath -split ';' | Where-Object { $_ -eq $InstallDir })) {
        $NewPath = if ($UserPath) { "$UserPath;$InstallDir" } else { $InstallDir }
        [Environment]::SetEnvironmentVariable('Path', $NewPath, 'User')
        Write-Host "Added $InstallDir to your user PATH. Restart your terminal to use 'mymcp'."
    }

    Write-Host "Installed mymcp ($Tag) to $(Join-Path $InstallDir 'mymcp.exe')"
} finally {
    Remove-Item -Recurse -Force $TmpDir -ErrorAction SilentlyContinue
}
