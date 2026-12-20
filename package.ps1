# Build Corral (release), sign binaries, and package a single-file exe installer:
#   dist\Corral-Setup-<ver>.exe
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File .\package.ps1
#
# Code signing: uses a local self-signed code signing certificate
# (CN=Corral Code Signing, CurrentUser\My). Created and trusted (CurrentUser Root /
# TrustedPublisher) automatically on first run so local installs show a verified publisher.
# Signing is done with Windows SDK signtool (SHA256 + DigiCert timestamp), falling back to
# Set-AuthenticodeSignature if signtool is unavailable. The installer embeds the signed
# corral.exe / corral_dock.dll, and the installer itself is signed last.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $root

function Get-CorralSigningCert {
    $subject = 'CN=Corral Code Signing'
    $cert = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert -ErrorAction SilentlyContinue |
        Where-Object { $_.Subject -eq $subject -and $_.HasPrivateKey } |
        Sort-Object NotAfter -Descending | Select-Object -First 1
    if ($cert) { return $cert }
    Write-Host '  Creating self-signed code signing certificate (CN=Corral Code Signing) ...'
    $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject $subject -FriendlyName 'Corral Code Signing' `
        -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddYears(5) `
        -KeyAlgorithm RSA -KeyLength 3072 -HashAlgorithm SHA256 -KeyExportPolicy Exportable -KeyUsage DigitalSignature
    $cerPath = Join-Path $env:TEMP 'corral-codesign.cer'
    [System.IO.File]::WriteAllBytes($cerPath, $cert.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Cert))
    foreach ($name in 'Root', 'TrustedPublisher') {
        $store = New-Object System.Security.Cryptography.X509Certificates.X509Store($name, 'CurrentUser')
        $store.Open('ReadWrite')
        if (-not ($store.Certificates | Where-Object { $_.Thumbprint -eq $cert.Thumbprint })) {
            $store.Add((New-Object System.Security.Cryptography.X509Certificates.X509Certificate2($cerPath)))
        }
        $store.Close()
    }
    Remove-Item $cerPath -Force -ErrorAction SilentlyContinue
    return $cert
}

function Get-SignTool {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    if (Test-Path $kits) {
        $st = Get-ChildItem $kits -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\' } |
            Sort-Object FullName -Descending | Select-Object -First 1
        if ($st) { return $st.FullName }
    }
    return $null
}

function Sign-CorralFile([string]$path, $cert, [string]$signtool) {
    $ts = 'http://timestamp.digicert.com'
    if ($signtool) {
        & $signtool sign /sha1 $cert.Thumbprint /fd SHA256 /td SHA256 /tr $ts $path | Out-Null
        if ($LASTEXITCODE -ne 0) {
            Write-Host "  timestamp failed, signing without timestamp: $path"
            & $signtool sign /sha1 $cert.Thumbprint /fd SHA256 $path | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "signtool failed: $path" }
        }
    } else {
        $sig = Set-AuthenticodeSignature -FilePath $path -Certificate $cert -HashAlgorithm SHA256 -TimestampServer $ts
        if ($sig.Status -ne 'Valid') {
            $sig = Set-AuthenticodeSignature -FilePath $path -Certificate $cert -HashAlgorithm SHA256
            if ($sig.Status -ne 'Valid') { throw "Set-AuthenticodeSignature failed ($($sig.Status)): $path" }
        }
    }
    $check = Get-AuthenticodeSignature -FilePath $path
    if ($check.Status -ne 'Valid') { throw "signature verification failed ($($check.Status)): $path" }
    Write-Host "  signed: $(Split-Path -Leaf $path) [$($check.SignerCertificate.Subject)]"
}

$ver = ([regex]::Match((Get-Content (Join-Path $root 'Cargo.toml') -Raw), '(?m)^version\s*=\s*"([^"]+)"')).Groups[1].Value
if (-not $ver) { throw 'Failed to read version from Cargo.toml' }

Write-Host "[1/4] Building Corral (release) ..."
cargo build --release --manifest-path (Join-Path $root 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
cargo build --release -p corral-dock --manifest-path (Join-Path $root 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'cargo build (corral-dock) failed' }

Write-Host "[2/4] Signing corral.exe / corral_dock.dll ..."
$cert = Get-CorralSigningCert
$signtool = Get-SignTool
$corralExe = Join-Path $root 'target\release\corral.exe'
$dockDll = Join-Path $root 'target\release\corral_dock.dll'
Sign-CorralFile $corralExe $cert $signtool
Sign-CorralFile $dockDll $cert $signtool
$payload = Join-Path $root 'installer\payload'
New-Item -ItemType Directory -Force -Path $payload | Out-Null
Copy-Item $corralExe (Join-Path $payload 'corral.exe') -Force
Copy-Item $dockDll (Join-Path $payload 'corral_dock.dll') -Force

Write-Host "[3/4] Building installer (release) ..."
# Installer writes the version into the uninstall registry (DisplayVersion); sourced from the
# root Cargo.toml via CORRAL_VERSION so the two version numbers cannot drift apart.
$env:CORRAL_VERSION = $ver
cargo build --release --manifest-path (Join-Path $root 'installer\Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'installer build failed' }

$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
$out = Join-Path $dist "Corral-Setup-$ver.exe"
Copy-Item (Join-Path $root 'installer\target\release\corral-setup.exe') $out -Force

Write-Host "[4/4] Signing installer ..."
Sign-CorralFile $out $cert $signtool

$size = [math]::Round((Get-Item $out).Length / 1MB, 2)
Write-Host "Installer created: $out ($size MB)"
