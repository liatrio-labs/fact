<#
.SYNOPSIS
Installs the `fact` binary from a GitHub release of liatrio-labs/fact.

.DESCRIPTION
Downloads the Windows archive, checks its SHA-256 against the checksum file of the release, and,
when the GitHub CLI is installed, verifies the build provenance attestation with
`gh attestation verify`. Nothing is installed when a check fails.

  irm https://raw.githubusercontent.com/liatrio-labs/fact/main/install/install.ps1 | iex

Settings, all optional, as environment variables:
  FACT_VERSION               a release tag such as v0.1.0 (default: the latest release)
  FACT_INSTALL_DIR           where to put fact.exe (default: %LOCALAPPDATA%\fact\bin)
  FACT_REQUIRE_ATTESTATION   1 fails when gh is not installed instead of printing the command
  FACT_SKIP_ATTESTATION      1 skips the attestation check (the checksum is still checked)
  FACT_REPO                  owner/name of the repository (default: liatrio-labs/fact)
  FACT_BASE_URL              where the release files are; for mirrors
  GH_TOKEN, GITHUB_TOKEN   with gh installed, downloads go through `gh release download`, which
                           works for a repository that is not public
#>
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Get-Setting([string]$Name, [string]$Default = '') {
    $value = [Environment]::GetEnvironmentVariable($Name)
    if ([string]::IsNullOrEmpty($value)) { return $Default }
    return $value
}

function Fail([string]$Message) {
    throw "error: $Message"
}

$repo = Get-Setting 'FACT_REPO' 'liatrio-labs/fact'
$installDir = Get-Setting 'FACT_INSTALL_DIR' (Join-Path $env:LOCALAPPDATA 'fact\bin')

$architecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
if ($architecture -notin @('X64', 'Arm64')) {
    Fail "no fact build for Windows on $architecture. The build is for x86_64, which Windows on Arm runs by emulation."
}
$target = 'x86_64-pc-windows-msvc'

$gh = Get-Command gh -ErrorAction SilentlyContinue
$token = Get-Setting 'GH_TOKEN' (Get-Setting 'GITHUB_TOKEN')
$throughGh = ($null -ne $gh) -and ($token -ne '') -and ((Get-Setting 'FACT_BASE_URL') -eq '')

$version = Get-Setting 'FACT_VERSION'
if ([string]::IsNullOrEmpty($version) -and $throughGh) {
    $version = (& $gh.Source release view -R $repo --json tagName --jq .tagName)
    if ($LASTEXITCODE -ne 0) { Fail "could not find the latest release of $repo" }
} elseif ([string]::IsNullOrEmpty($version)) {
    $headers = @{ 'User-Agent' = 'fact-installer' }
    if ($token) { $headers['Authorization'] = "Bearer $token" }
    try {
        $latest = Invoke-RestMethod -Headers $headers -Uri "https://api.github.com/repos/$repo/releases/latest"
    } catch {
        Fail "could not find the latest release of ${repo}: $($_.Exception.Message)"
    }
    $version = $latest.tag_name
}
if ($version -match '^\d+\.\d+\.\d+') { $version = "v$version" }
if ($version -notmatch '^v\d+\.\d+\.\d+([+-][0-9A-Za-z.+-]+)?$') {
    Fail "'$version' is not a release tag such as v0.1.0"
}

$package = "fact-cli-$version-$target"
$archive = "$package.zip"
$base = Get-Setting 'FACT_BASE_URL' "https://github.com/$repo/releases/download/$version"

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("fact-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
try {
    Write-Host "Installing fact $version for $target"
    $archivePath = Join-Path $work $archive
    $checksumPath = "$archivePath.sha256"
    if ($throughGh) {
        foreach ($name in @($archive, "$archive.sha256")) {
            & $gh.Source release download $version -R $repo -p $name -O (Join-Path $work $name) | Out-Null
            if ($LASTEXITCODE -ne 0) { Fail "could not download $name from the $version release of $repo" }
        }
    } else {
        try {
            Invoke-WebRequest -UseBasicParsing -Uri "$base/$archive" -OutFile $archivePath
            Invoke-WebRequest -UseBasicParsing -Uri "$base/$archive.sha256" -OutFile $checksumPath
        } catch {
            Fail "could not download $base/${archive}: $($_.Exception.Message)"
        }
    }

    $expected = ((Get-Content -Raw $checksumPath).Trim() -split '\s+')[0].ToLowerInvariant()
    $actual = (Get-FileHash -Algorithm SHA256 -Path $archivePath).Hash.ToLowerInvariant()
    if ([string]::IsNullOrEmpty($expected) -or $expected -ne $actual) {
        Fail "the checksum of $archive does not match: expected '$expected', got '$actual'. Nothing was installed."
    }
    Write-Host "Checksum ok ($actual)"

    if ((Get-Setting 'FACT_SKIP_ATTESTATION' '0') -eq '1') {
        Write-Host 'Skipped the attestation check (FACT_SKIP_ATTESTATION=1).'
    } elseif ($gh) {
        & $gh.Source attestation verify $archivePath --repo $repo | Out-Null
        if ($LASTEXITCODE -ne 0) {
            Fail "the build provenance attestation of $archive did not verify. Nothing was installed."
        }
        Write-Host "Attestation ok (built by $repo)"
    } elseif ((Get-Setting 'FACT_REQUIRE_ATTESTATION' '0') -eq '1') {
        Fail 'gh is not installed, and FACT_REQUIRE_ATTESTATION=1 asks for the attestation check'
    } else {
        Write-Host 'The attestation was not checked because gh is not installed. To check it:'
        Write-Host "  gh attestation verify $archive --repo $repo"
    }

    Expand-Archive -Path $archivePath -DestinationPath $work -Force
    $binary = Join-Path $work "$package\fact.exe"
    if (-not (Test-Path $binary)) { Fail "$archive does not hold $package\fact.exe" }
    New-Item -ItemType Directory -Path $installDir -Force | Out-Null
    $staged = Join-Path $installDir 'fact.exe.new'
    Copy-Item -Path $binary -Destination $staged -Force
    Move-Item -Path $staged -Destination (Join-Path $installDir 'fact.exe') -Force
    Write-Host "Installed $(Join-Path $installDir 'fact.exe')"
    if (($env:PATH -split ';') -notcontains $installDir) {
        Write-Host "Add $installDir to your PATH to run it."
    }
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
