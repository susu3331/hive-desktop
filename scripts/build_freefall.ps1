<#
.SYNOPSIS
  Build the bundled Freefall (Windows client + Python brain) for the Hive desktop app.

.DESCRIPTION
  Downloads the pinned Freefall release, applies patches/freefall-<ver>.patch,
  builds freefall-windows.exe, and stages an embeddable Python with the brain
  and its hash-locked dependencies, laid out the way the client expects:

    <OutDir>\bin\freefall-windows.exe
    <OutDir>\brain\python\python.exe

  The client starts the brain next to it on its own; nothing here runs at install time.

.EXAMPLE
  pwsh scripts/build_freefall.ps1 -HostPython python
#>
param(
  [string] $FreefallVersion = "0.6.0",
  [string] $FreefallSha256 = "26987776847d62ca74feb6d0eefdf5e0de2e17ef4e059b9e269bbb294809b7e5",
  [string] $PythonVersion = "3.13.17",
  [string] $PythonSha256 = "9e35319bffedab8b36ad44d8f377cb4f1733bcec257a0b6d04d94f01486ddb38",
  [string] $HostPython = "python",
  [string] $OutDir = ""
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Here = $PSScriptRoot
$Root = (Resolve-Path -LiteralPath (Join-Path $Here "..")).Path
if (-not $OutDir) { $OutDir = Join-Path $Root "src-tauri\freefall" }
$OutDir = [IO.Path]::GetFullPath($OutDir)
$Work = Join-Path $Root ".freefall-build"

if (Test-Path -LiteralPath $Work) { Remove-Item -LiteralPath $Work -Recurse -Force }
New-Item -ItemType Directory -Force -Path $Work, (Join-Path $OutDir "bin") | Out-Null

Write-Host "1/4 source v$FreefallVersion"
$Tar = Join-Path $Work "freefall-$FreefallVersion.tar.gz"
Invoke-WebRequest -Uri "https://codeload.github.com/walidboulanouar/freefall/tar.gz/refs/tags/v$FreefallVersion" -OutFile $Tar -UseBasicParsing
$Actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $Tar).Hash
if ($Actual -ne $FreefallSha256.ToUpperInvariant()) { throw "Freefall archive SHA-256 is $Actual, expected $FreefallSha256" }
$Src = Join-Path $Work "src"
New-Item -ItemType Directory -Force -Path $Src | Out-Null
tar -xzf $Tar -C $Src --strip-components=1
if ($LASTEXITCODE -ne 0) { throw "could not extract the Freefall archive" }
$Patch = Join-Path $Root "patches\freefall-$FreefallVersion.patch"
if (Test-Path -LiteralPath $Patch) {
  git -C $Src init -q
  git -C $Src -c core.autocrlf=false -c core.safecrlf=false apply --whitespace=nowarn $Patch
  if ($LASTEXITCODE -ne 0) { throw "patches\freefall-$FreefallVersion.patch did not apply" }
  Write-Host "    patch applied: patches\freefall-$FreefallVersion.patch"
}

Write-Host "2/4 client (release, crt-static)"
$PreviousRustFlags = $env:RUSTFLAGS
try {
  $env:RUSTFLAGS = "-C target-feature=+crt-static"
  cargo build --locked --release --manifest-path (Join-Path $Src "clients\Cargo.toml") -p freefall-windows --bin freefall-windows
  if ($LASTEXITCODE -ne 0) { throw "cargo build of freefall-windows failed" }
} finally {
  $env:RUSTFLAGS = $PreviousRustFlags
}
$Client = Join-Path $Src "clients\target\release\freefall-windows.exe"
if (-not (Test-Path -LiteralPath $Client)) { throw "freefall-windows.exe was not built" }
Copy-Item -LiteralPath $Client -Destination (Join-Path $OutDir "bin\freefall-windows.exe") -Force

Write-Host "3/4 embeddable Python $PythonVersion"
$PyZip = Join-Path $Work "python-embed.zip"
Invoke-WebRequest -Uri "https://www.python.org/ftp/python/$PythonVersion/python-$PythonVersion-embed-amd64.zip" -OutFile $PyZip -UseBasicParsing
$Actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $PyZip).Hash
if ($Actual -ne $PythonSha256.ToUpperInvariant()) { throw "Python archive SHA-256 is $Actual, expected $PythonSha256" }
$PyDir = Join-Path $OutDir "brain\python"
if (Test-Path -LiteralPath $PyDir) { Remove-Item -LiteralPath $PyDir -Recurse -Force }
New-Item -ItemType Directory -Force -Path $PyDir | Out-Null
Expand-Archive -LiteralPath $PyZip -DestinationPath $PyDir -Force
$Python = Join-Path $PyDir "python.exe"
if (-not (Test-Path -LiteralPath $Python)) { throw "the archive has no python.exe" }
$Pth = @(Get-ChildItem -LiteralPath $PyDir -Filter "python*._pth")
if ($Pth.Count -ne 1) { throw "expected one python*._pth file, found $($Pth.Count)" }
$StdlibZip = $Pth[0].BaseName + ".zip"
Set-Content -LiteralPath $Pth[0].FullName -Encoding ascii -Value @($StdlibZip, ".", "Lib\site-packages", "import site")
$Site = Join-Path $PyDir "Lib\site-packages"
New-Item -ItemType Directory -Force -Path $Site | Out-Null

Write-Host "4/4 brain and its hash-locked dependencies"
$Lock = Join-Path $Src "scripts\brain-lock-windows.txt"
$Common = @("-m", "pip", "install", "--disable-pip-version-check", "--no-cache-dir", "--no-deps")
& $HostPython @Common --require-hashes --only-binary ":all:" --index-url "https://pypi.org/simple" -r $Lock --target $Site
if ($LASTEXITCODE -ne 0) { throw "pip could not install the locked brain dependencies" }
& $HostPython @Common --target $Site --no-build-isolation --no-index $Src
if ($LASTEXITCODE -ne 0) {
  # No setuptools in the host interpreter: fall back to an isolated build (downloads the pinned setuptools).
  & $HostPython @Common --target $Site $Src
  if ($LASTEXITCODE -ne 0) { throw "pip could not install the brain" }
}
foreach ($Pattern in @("setuptools", "setuptools-*.dist-info", "_distutils_hack", "distutils-precedence.pth")) {
  foreach ($Item in @(Get-Item -Path (Join-Path $Site $Pattern) -ErrorAction SilentlyContinue)) {
    Remove-Item -LiteralPath $Item.FullName -Recurse -Force
  }
}
& $Python -I -c "import freefall.cli, freefall.server, mcp, pydantic; print('brain ok')"
if ($LASTEXITCODE -ne 0) { throw "the bundled brain does not import" }

$Size = [math]::Round((Get-ChildItem -LiteralPath $OutDir -Recurse -File | Measure-Object Length -Sum).Sum / 1MB, 1)
Write-Host "freefall bundled at $OutDir ($Size MB)"
