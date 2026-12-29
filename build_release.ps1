param([string]$Version = "")
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

if (-not $Version) {
  $pkgInfo = Get-Content ".\package.json" -Raw | ConvertFrom-Json
  $Version = $pkgInfo.version
}
$version = $Version

# Make sure version and desktop shell fixes are applied before building.
$confPath = ".\src-tauri\tauri.conf.json"
$confText = Get-Content $confPath -Raw -Encoding UTF8
$confText = $confText -replace '"version": "0\.1\.[0-9]+"', ('"version": "' + $version + '"')
[IO.File]::WriteAllText((Join-Path $PSScriptRoot $confPath), $confText, (New-Object Text.UTF8Encoding($false)))

$cargoPath = ".\src-tauri\Cargo.toml"
$cargoText = Get-Content $cargoPath -Raw -Encoding UTF8
$cargoText = $cargoText -replace '(?m)^version = "0\.1\.[0-9]+"', ('version = "' + $version + '"')
[IO.File]::WriteAllText((Join-Path $PSScriptRoot $cargoPath), $cargoText, (New-Object Text.UTF8Encoding($false)))

$pkgPath = ".\package.json"
$pkgText = Get-Content $pkgPath -Raw -Encoding UTF8
$pkgText = $pkgText -replace '"version": "0\.1\.[0-9]+"', ('"version": "' + $version + '"')
[IO.File]::WriteAllText((Join-Path $PSScriptRoot $pkgPath), $pkgText, (New-Object Text.UTF8Encoding($false)))

$mainPath = ".\src-tauri\src\main.rs"
$mainText = Get-Content $mainPath -Raw -Encoding UTF8
$mainText = $mainText -replace '#!\[cfg_attr\(not\(debug_assertions\), windows_subsystem = "windows"\)\]', '#![cfg_attr(windows, windows_subsystem = "windows")]'
[IO.File]::WriteAllText((Join-Path $PSScriptRoot $mainPath), $mainText, (New-Object Text.UTF8Encoding($false)))

Write-Host "Building Hive desktop $version ..." -ForegroundColor Cyan

if (-not $env:TAURI_SIGNING_PRIVATE_KEY) {
  $env:TAURI_SIGNING_PRIVATE_KEY = (Get-Content ".\updater.key" -Raw).Trim()
}
if (-not $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD) {
  $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ""
}

npm run tauri build
if ($LASTEXITCODE -ne 0) { throw "tauri build failed" }

$nsisDir = Join-Path $PSScriptRoot "src-tauri\target\release\bundle\nsis"
$installer = Get-ChildItem $nsisDir -Filter "*_x64-setup.exe" |
  Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $installer) { throw "NSIS installer not found" }

$sigPath = "$($installer.FullName).sig"
if (-not (Test-Path $sigPath)) { throw "Signature file not found: $sigPath" }

$signature = (Get-Content $sigPath -Raw).Trim()
$url = "http://60.204.204.95/desktop/$($installer.Name)"
$pubDate = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
$manifest = @{
  version = $version
  notes = "Desktop ${version}: custom global shortcuts, day/night themes, in-app update"
  pub_date = $pubDate
  platforms = @{
    "windows-x86_64" = @{
      signature = $signature
      url = $url
    }
  }
}
$json = $manifest | ConvertTo-Json -Depth 6
$latestPath = Join-Path $nsisDir "latest.json"
[IO.File]::WriteAllText($latestPath, $json, (New-Object Text.UTF8Encoding($false)))

$zipPath = Join-Path $PSScriptRoot "hive-desktop-release-$version.zip"
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
Compress-Archive -Path $installer.FullName, $sigPath, $latestPath -DestinationPath $zipPath

Write-Host ""
Write-Host "Build complete:" -ForegroundColor Green
Write-Host "  Installer: $($installer.FullName)"
Write-Host "  Signature: $sigPath"
Write-Host "  Manifest:  $latestPath"
Write-Host "  Release:   $zipPath"
Write-Host ""
Write-Host "Send the release zip back to the assistant to publish the in-app update." -ForegroundColor Yellow
