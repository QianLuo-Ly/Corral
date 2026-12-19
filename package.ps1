# Build Corral (release) and package a single-file exe installer: dist\Corral-Setup-<ver>.exe
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File .\package.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $root

$ver = ([regex]::Match((Get-Content (Join-Path $root 'Cargo.toml') -Raw), '(?m)^version\s*=\s*"([^"]+)"')).Groups[1].Value
if (-not $ver) { throw 'Failed to read version from Cargo.toml' }

Write-Host "[1/3] Building Corral (release) ..."
cargo build --release --manifest-path (Join-Path $root 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
cargo build --release -p corral-dock --manifest-path (Join-Path $root 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'cargo build (corral-dock) failed' }

$payload = Join-Path $root 'installer\payload'
New-Item -ItemType Directory -Force -Path $payload | Out-Null
Copy-Item (Join-Path $root 'target\release\corral.exe') (Join-Path $payload 'corral.exe') -Force
Copy-Item (Join-Path $root 'target\release\corral_dock.dll') (Join-Path $payload 'corral_dock.dll') -Force

Write-Host "[2/3] Building installer (release) ..."
# 安装器把版本写进卸载注册表（DisplayVersion）；由根 Cargo.toml 统一提供，免得两处版本号不同步
$env:CORRAL_VERSION = $ver
cargo build --release --manifest-path (Join-Path $root 'installer\Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'installer build failed' }

$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
$out = Join-Path $dist "Corral-Setup-$ver.exe"
Copy-Item (Join-Path $root 'installer\target\release\corral-setup.exe') $out -Force

$size = [math]::Round((Get-Item $out).Length / 1MB, 2)
Write-Host "[3/3] Installer created: $out ($size MB)"
