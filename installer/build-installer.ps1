$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

# Extract version from Cargo.toml
$Cargo = Get-Content (Join-Path $Root 'Cargo.toml') -Raw
if ($Cargo -match '(?m)^version\s*=\s*"([^"]+)"') {
    $Version = $Matches[1]
} else {
    throw 'Could not read version from Cargo.toml'
}

# Build release binary first if missing or requested
$ReleaseExe = Join-Path $Root 'target\release\oxidewall.exe'
Write-Host "Building OxideWall v$Version (release)..." -ForegroundColor Cyan
cargo build --release
if ($LASTEXITCODE -ne 0) {
    throw "cargo build --release failed with exit code $LASTEXITCODE"
}

Write-Host "Building OxideWall XAML TAP DLL (release)..." -ForegroundColor Cyan
cargo build --release --manifest-path (Join-Path $Root 'tap\Cargo.toml')
if ($LASTEXITCODE -ne 0) {
    throw "tap cargo build --release failed with exit code $LASTEXITCODE"
}

# Locate Inno Setup compiler (ISCC.exe)
$Candidates = @(
    (Get-Command ISCC.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -ErrorAction SilentlyContinue),
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
    'C:\Program Files\Inno Setup 6\ISCC.exe'
) | Where-Object { $_ -and (Test-Path $_) }

$Iscc = $Candidates | Select-Object -First 1
if (-not $Iscc) {
    throw 'Inno Setup 6 (ISCC.exe) not found. Install via: winget install --id JRSoftware.InnoSetup --scope user'
}

Write-Host "Compiling installer with $Iscc..." -ForegroundColor Cyan
$IssPath = Join-Path $PSScriptRoot 'OxideWall.iss'
& $Iscc "/DAppVersion=$Version" $IssPath
if ($LASTEXITCODE -ne 0) {
    throw "ISCC failed with exit code $LASTEXITCODE"
}

$OutExe = Join-Path $Root "dist\OxideWall-Setup-$Version.exe"
if (-not (Test-Path $OutExe)) {
    throw "Expected installer not found: $OutExe"
}

$Info = Get-Item $OutExe
Write-Host ("Built installer: {0} ({1:N2} MB)" -f $Info.FullName, ($Info.Length / 1MB)) -ForegroundColor Green
