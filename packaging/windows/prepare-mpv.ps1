# Puts libmpv (mpv-2.dll) into the Windows project.
#
# The upstream project only keeps about a month of builds, so a fixed download address stops working.
# By default this takes the newest build and checks it against the SHA-256 that GitHub publishes.
# A build that was downloaded before is used again; delete build/windows/mpv-cache to get a new one.
# To reproduce a package, pass the archive named in mpv/BUILD.txt with -LibMpvArchivePath or -LibMpvArchiveUrl.
param(
  [string]$Destination = "",
  [string]$LibMpvArchiveUrl = "",
  [string]$LibMpvArchivePath = "",
  [string]$LibMpvSha256 = "",
  [string]$SevenZipUrl = "https://www.7-zip.org/a/7zr.exe",
  [switch]$SkipMpvDownload
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$Root = Resolve-Path (Join-Path $PSScriptRoot "../..")
$ReleaseApi = "https://api.github.com/repos/zhongfly/mpv-winbuild/releases/latest"
$ArchivePattern = "^mpv-dev-x86_64-\d{8}-git-[0-9a-f]+\.7z$"
if (-not $Destination) {
  $Destination = Join-Path $Root "windows/MediaTree.Windows/mpv"
}

function Resolve-7ZipTool {
  foreach ($command in @("7z.exe", "7za.exe", "7zr.exe")) {
    $resolved = Get-Command $command -ErrorAction SilentlyContinue
    if ($resolved) {
      return $resolved.Source
    }
  }

  foreach ($programFiles in @($env:ProgramFiles, ${env:ProgramFiles(x86)})) {
    if ($programFiles) {
      $candidate = Join-Path $programFiles "7-Zip/7z.exe"
      if (Test-Path $candidate) {
        return $candidate
      }
    }
  }

  $toolsDir = Join-Path $Root "build/windows/tools"
  $downloaded = Join-Path $toolsDir "7zr.exe"
  if (-not (Test-Path $downloaded)) {
    if ($SkipMpvDownload) {
      throw "7-Zip was not found and SkipMpvDownload was set: $downloaded"
    }
    New-Item -ItemType Directory -Force -Path $toolsDir | Out-Null
    Write-Host "Downloading the 7-Zip extractor: $SevenZipUrl"
    Invoke-WebRequest -UseBasicParsing -Uri $SevenZipUrl -OutFile $downloaded
  }
  return $downloaded
}

function Save-Archive {
  param([string]$Url, [string]$Path)

  if ($SkipMpvDownload) {
    throw "The libmpv archive is missing and SkipMpvDownload was set: $Path"
  }
  Write-Host "Downloading libmpv: $Url"
  # An interrupted download must not be taken for a cached archive next time.
  Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile "$Path.part"
  Move-Item "$Path.part" $Path -Force
}

function Assert-Sha256 {
  param([string]$Path, [string]$Expected)

  $actual = (Get-FileHash $Path -Algorithm SHA256).Hash
  if ($actual -ine $Expected) {
    Remove-Item $Path -Force
    throw "The libmpv archive does not match its SHA-256. Expected $Expected but got $actual."
  }
}

$cacheDir = Join-Path $Root "build/windows/mpv-cache"
$extractDir = Join-Path $Root "build/windows/libmpv-extract"
New-Item -ItemType Directory -Force -Path $cacheDir | Out-Null

if ($LibMpvArchivePath) {
  $archive = $LibMpvArchivePath
  if (-not (Test-Path $archive)) {
    throw "The libmpv archive was not found: $archive"
  }
  if ($LibMpvSha256) {
    # Checked by hand here: a file the caller owns is never deleted.
    if ((Get-FileHash $archive -Algorithm SHA256).Hash -ine $LibMpvSha256) {
      throw "The libmpv archive does not match LibMpvSha256: $archive"
    }
  }
} elseif ($LibMpvArchiveUrl) {
  $archive = Join-Path $cacheDir (Split-Path ([Uri]$LibMpvArchiveUrl).AbsolutePath -Leaf)
  if (-not (Test-Path $archive)) {
    Save-Archive -Url $LibMpvArchiveUrl -Path $archive
  }
  if ($LibMpvSha256) {
    Assert-Sha256 -Path $archive -Expected $LibMpvSha256
  }
} else {
  $cached = Get-ChildItem -Path $cacheDir -File | Where-Object { $_.Name -match $ArchivePattern } |
    Sort-Object Name -Descending | Select-Object -First 1
  if ($cached) {
    $archive = $cached.FullName
  } else {
    if ($SkipMpvDownload) {
      throw "No libmpv archive in $cacheDir and SkipMpvDownload was set."
    }
    $headers = @{ "User-Agent" = "MediaTree-Windows-build"; "Accept" = "application/vnd.github+json" }
    if ($env:GITHUB_TOKEN) {
      $headers["Authorization"] = "Bearer $($env:GITHUB_TOKEN)"
    }
    $release = Invoke-RestMethod -UseBasicParsing -Uri $ReleaseApi -Headers $headers
    $asset = $release.assets | Where-Object { $_.name -match $ArchivePattern } | Select-Object -First 1
    if (-not $asset) {
      throw "The newest mpv build has no x64 development archive: $($release.html_url)"
    }
    if ($asset.digest -notmatch "^sha256:([0-9a-f]{64})$") {
      throw "GitHub did not publish a SHA-256 for $($asset.name). Pass -LibMpvArchiveUrl and -LibMpvSha256 instead."
    }
    $expected = $Matches[1]
    $archive = Join-Path $cacheDir $asset.name
    Save-Archive -Url $asset.browser_download_url -Path $archive
    Assert-Sha256 -Path $archive -Expected $expected
  }
}

if (Test-Path $extractDir) {
  Remove-Item $extractDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $extractDir | Out-Null
& (Resolve-7ZipTool) x $archive "-o$extractDir" -y | Out-Null
if ($LASTEXITCODE -ne 0) {
  throw "7-Zip could not extract $archive (exit code $LASTEXITCODE)."
}

$library = Get-ChildItem -Path $extractDir -Recurse -File |
  Where-Object { $_.Name -in "mpv-2.dll", "libmpv-2.dll" } | Select-Object -First 1
if (-not $library) {
  throw "libmpv-2.dll was not found in $archive."
}

if (Test-Path $Destination) {
  Remove-Item $Destination -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $Destination | Out-Null
Copy-Item $library.FullName (Join-Path $Destination "mpv-2.dll")
$hash = (Get-FileHash $archive -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -Path (Join-Path $Destination "BUILD.txt") -Encoding UTF8 -Value @(
  "libmpv from https://github.com/zhongfly/mpv-winbuild",
  "$(Split-Path $archive -Leaf)",
  "sha256 $hash"
)
Write-Host "libmpv is ready: $Destination ($(Split-Path $archive -Leaf))"
