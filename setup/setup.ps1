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

$architecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
if ($architecture -notin @('X64', 'Arm64')) {
    Fail "no fact build for Windows on $architecture. The build is for x86_64, which Windows on Arm runs by emulation."
}
$target = 'x86_64-pc-windows-msvc'

$gh = Get-Command gh -ErrorAction SilentlyContinue
if (-not $gh) {
    Fail 'gh is required to verify the build provenance attestation of fact'
}

$repo = Get-Setting 'FACT_REPO' 'liatrio-labs/fact'
$signerWorkflow = Get-Setting 'FACT_SIGNER_WORKFLOW' "$repo/.github/workflows/release.yml"
$runnerTemp = Get-Setting 'RUNNER_TEMP'
$defaultInstallDir = if ($runnerTemp) {
    Join-Path $runnerTemp 'fact-bin'
} else {
    Join-Path (Get-Setting 'LOCALAPPDATA' $HOME) 'fact\bin'
}
$installDir = Get-Setting 'FACT_INSTALL_DIR' $defaultInstallDir

$version = Get-Setting 'FACT_VERSION'
if ([string]::IsNullOrEmpty($version)) {
    Fail 'version input is required'
}
if ($version -match '^\d+\.\d+\.\d+') { $version = "v$version" }
if ($version -notmatch '^v\d+\.\d+\.\d+([+-][0-9A-Za-z.+-]+)?$') {
    Fail "'$version' is not a pinned release version such as 0.1.0 or v0.1.0"
}

$expected = (Get-Setting 'FACT_SHA256').Trim().ToLowerInvariant()
if (-not [string]::IsNullOrEmpty($expected) -and $expected -notmatch '^[0-9a-f]{64}$') {
    Fail "sha256 input '$expected' must be 64 hexadecimal characters"
}

$hadGhToken = Test-Path Env:GH_TOKEN
$previousGhToken = $env:GH_TOKEN
$effectiveToken = Get-Setting 'GH_TOKEN' (Get-Setting 'GITHUB_TOKEN' (Get-Setting 'FACT_DEFAULT_TOKEN'))
if (-not (Get-Setting 'GH_TOKEN') -and -not (Get-Setting 'GITHUB_TOKEN') -and $effectiveToken) {
    $env:GH_TOKEN = $effectiveToken
}

$package = "fact-cli-$version-$target"
$archive = "$package.zip"
$customBase = Get-Setting 'FACT_BASE_URL'
$base = if ($customBase) { $customBase } else { "https://github.com/$repo/releases/download/$version" }

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("fact-setup-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null

function Fetch-Asset([string]$Name, [string]$OutPath) {
    if ($base.StartsWith('file://', [System.StringComparison]::OrdinalIgnoreCase)) {
        $uri = [System.Uri]"$($base.TrimEnd('/'))/$Name"
        if (-not (Test-Path $uri.LocalPath)) {
            Fail "could not read $($uri.LocalPath)"
        }
        Copy-Item -Path $uri.LocalPath -Destination $OutPath -Force
        return
    }
    try {
        Invoke-WebRequest -UseBasicParsing -Uri "$($base.TrimEnd('/'))/$Name" -OutFile $OutPath
        return
    } catch {
        if (-not $customBase -and $effectiveToken) {
            & $gh.Source release download $version -R $repo -p $Name -O $OutPath | Out-Null
            if ($LASTEXITCODE -eq 0) { return }
        }
        Fail "could not download $base/${Name}: $($_.Exception.Message)"
    }
}

try {
    Write-Host "Setting up fact $version for $target"
    $archivePath = Join-Path $work $archive
    Fetch-Asset $archive $archivePath

    if ([string]::IsNullOrEmpty($expected)) {
        $checksumPath = "$archivePath.sha256"
        Fetch-Asset "$archive.sha256" $checksumPath
        $expected = ((Get-Content -Raw $checksumPath).Trim() -split '\s+')[0].ToLowerInvariant()
        if ($expected -notmatch '^[0-9a-f]{64}$') {
            Fail "the checksum file $archive.sha256 does not hold a valid SHA-256 digest"
        }
    }

    $actual = (Get-FileHash -Algorithm SHA256 -Path $archivePath).Hash.ToLowerInvariant()
    if ([string]::IsNullOrEmpty($expected) -or $expected -ne $actual) {
        Fail "the checksum of $archive does not match: expected '$expected', got '$actual'. Nothing was installed."
    }
    Write-Host "Checksum ok ($actual)"

    & $gh.Source attestation verify $archivePath --repo $repo --signer-workflow $signerWorkflow | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Fail "the build provenance attestation of $archive did not verify for $repo ($signerWorkflow). Nothing was installed."
    }
    Write-Host "Attestation ok (built by $signerWorkflow)"

    Expand-Archive -Path $archivePath -DestinationPath $work -Force
    $binary = Join-Path $work "$package\fact.exe"
    if (-not (Test-Path $binary)) { Fail "$archive does not hold $package\fact.exe" }
    New-Item -ItemType Directory -Path $installDir -Force | Out-Null
    $staged = Join-Path $installDir 'fact.exe.new'
    Copy-Item -Path $binary -Destination $staged -Force
    Move-Item -Path $staged -Destination (Join-Path $installDir 'fact.exe') -Force
    $githubPath = Get-Setting 'GITHUB_PATH'
    if ($githubPath) {
        Add-Content -Path $githubPath -Value $installDir
    }
    Write-Host "Installed $(Join-Path $installDir 'fact.exe')"
} finally {
    if ($hadGhToken) {
        $env:GH_TOKEN = $previousGhToken
    } else {
        Remove-Item Env:GH_TOKEN -ErrorAction SilentlyContinue
    }
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
