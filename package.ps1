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

function Get-SdkTool([string]$exeName) {
    $cmd = Get-Command $exeName -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    if (Test-Path -LiteralPath $kits) {
        # Direct x64 lookup by descending SDK version; avoids a multi-minute recursive scan of Windows Kits.
        $cand = Get-ChildItem -LiteralPath $kits -Directory |
            Sort-Object Name -Descending |
            ForEach-Object { Join-Path (Join-Path $_.FullName 'x64') $exeName } |
            Where-Object { Test-Path -LiteralPath $_ } |
            Select-Object -First 1
        if ($cand) { return $cand }
    }
    return $null
}

function Get-SignTool { return Get-SdkTool 'signtool.exe' }
function Get-MakeAppx {
    $ma = Get-SdkTool 'makeappx.exe'
    if (-not $ma) { throw 'makeappx.exe not found (Windows SDK required to pack the desktop menu sparse package)' }
    return $ma
}

function Sign-AppxFile([string]$path, $cert, [string]$signtool) {
    if (-not $signtool) { throw 'signtool.exe is required to sign the desktop menu package' }
    $ts = 'http://timestamp.digicert.com'
    & $signtool sign /sha1 $cert.Thumbprint /fd SHA256 /td SHA256 /tr $ts $path | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Host "  timestamp failed, signing without timestamp: $path"
        & $signtool sign /sha1 $cert.Thumbprint /fd SHA256 $path | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "signtool failed: $path" }
    }
    Write-Host "  signed: $(Split-Path -Leaf $path)"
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

# Single source of truth: root VERSION file. Sync the values Cargo / docs require,
# then build.rs injects the same value as CORRAL_VERSION into both binaries.
$ver = (Get-Content -LiteralPath (Join-Path $root 'VERSION') -Raw).Trim()
if ($ver -notmatch '^\d+\.\d+\.\d+$') { throw "Invalid VERSION file content: '$ver' (expected x.y.z)" }

function Set-CorralPackageVersion([string]$path, [string]$version) {
    $text = [System.IO.File]::ReadAllText($path, [System.Text.Encoding]::UTF8)
    $nl = if ($text.Contains("`r`n")) { "`r`n" } else { "`n" }
    $lines = $text -split "`r?`n"
    $inPackage = $false
    $done = $false
    for ($i = 0; $i -lt $lines.Length; $i++) {
        $line = $lines[$i]
        if ($line -match '^\[package\]\s*$') { $inPackage = $true; continue }
        if ($inPackage -and $line -match '^\[') { break }
        if ($inPackage -and $line -match '^(\s*version\s*=\s*")[^"]+(")') {
            $lines[$i] = $Matches[1] + $version + $Matches[2]
            $done = $true
            break
        }
    }
    if (-not $done) { throw "Failed to sync [package] version in $path" }
    $updated = $lines -join $nl
    if ($text.EndsWith($nl) -and -not $updated.EndsWith($nl)) { $updated += $nl }
    if ($updated -ne $text) {
        [System.IO.File]::WriteAllText($path, $updated, (New-Object System.Text.UTF8Encoding($false)))
    }
}

Set-CorralPackageVersion (Join-Path $root 'Cargo.toml') $ver
Set-CorralPackageVersion (Join-Path $root 'installer\Cargo.toml') $ver
# 扫描根目录 Markdown 并用 ASCII 锚点定位版本行：Windows PowerShell 5.1 读无 BOM 的 .ps1
# 会按本地代码页解析中文，脚本里的中文路径 / prefix 会失真，导致文档版本行长期不更新
foreach ($docFile in (Get-ChildItem -LiteralPath $root -Filter '*.md' -File)) {
    $doc = [System.IO.File]::ReadAllText($docFile.FullName, [System.Text.Encoding]::UTF8)
    $anchor = $doc.IndexOf('Rust 2024', [StringComparison]::Ordinal)
    if ($anchor -ge 0) {
        $valueStart = $doc.IndexOf('`', $anchor)
        if ($valueStart -ge 0) {
            $valueStart += 1
            $valueEnd = $doc.IndexOf('`', $valueStart)
            if ($valueEnd -gt $valueStart) {
                $old = $doc.Substring($valueStart, $valueEnd - $valueStart)
                if ($old -ne $ver) {
                    $updated = $doc.Substring(0, $valueStart) + $ver + $doc.Substring($valueEnd)
                    [System.IO.File]::WriteAllText($docFile.FullName, $updated, (New-Object System.Text.UTF8Encoding($false)))
                    Write-Host "   synced doc: $($docFile.Name) ($old -> $ver)"
                }
            }
        }
    }
}
Write-Host "Version: $ver (from VERSION)"

Write-Host "[0/5] Checking system association safety ..."
& (Join-Path $root 'tools\check-system-associations.ps1') -Root $root
if ($LASTEXITCODE -ne 0) { throw 'system association safety guard failed' }

Write-Host "[1/5] Building Corral (release) ..."
cargo build --release --manifest-path (Join-Path $root 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
cargo build --release -p corral-dock --manifest-path (Join-Path $root 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'cargo build (corral-dock) failed' }
cargo build --release -p corral-desktopmenu --manifest-path (Join-Path $root 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'cargo build (corral-desktopmenu) failed' }
cargo build --release -p corral-sso --manifest-path (Join-Path $root 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'cargo build (corral-sso) failed' }

Write-Host "[2/5] Signing corral.exe / corral_dock.dll / corral_desktop_menu.dll / corral_sso.dll ..."
$cert = Get-CorralSigningCert
$signtool = Get-SignTool
$corralExe = Join-Path $root 'target\release\corral.exe'
$dockDll = Join-Path $root 'target\release\corral_dock.dll'
$menuDll = Join-Path $root 'target\release\corral_desktop_menu.dll'
$ssoDll = Join-Path $root 'target\release\corral_sso.dll'
Sign-CorralFile $corralExe $cert $signtool
Sign-CorralFile $dockDll $cert $signtool
Sign-CorralFile $menuDll $cert $signtool
Sign-CorralFile $ssoDll $cert $signtool
$payload = Join-Path $root 'installer\payload'
New-Item -ItemType Directory -Force -Path $payload | Out-Null
Copy-Item $corralExe (Join-Path $payload 'corral.exe') -Force
Copy-Item $dockDll (Join-Path $payload 'corral_dock.dll') -Force
Copy-Item $menuDll (Join-Path $payload 'corral_desktop_menu.dll') -Force
Copy-Item $ssoDll (Join-Path $payload 'corral_sso.dll') -Force
# Public certificate for the desktop-menu sparse package: the installer imports it into
# the machine trust stores (one UAC prompt on first install) before Add-AppxPackage.
[System.IO.File]::WriteAllBytes(
    (Join-Path $payload 'corral-codesign.cer'),
    $cert.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Cert))

Write-Host "[3/5] Packing desktop menu sparse package ..."
$makeappx = Get-MakeAppx
$sparse = Join-Path $root 'target\sparse\desktopmenu'
if (Test-Path $sparse) { Remove-Item $sparse -Recurse -Force }
New-Item -ItemType Directory -Force -Path $sparse | Out-Null
Copy-Item (Join-Path $root 'desktopmenu\AppxManifest.xml') (Join-Path $sparse 'AppxManifest.xml') -Force
Copy-Item (Join-Path $root 'desktopmenu\Assets') (Join-Path $sparse 'Assets') -Recurse -Force
$msix = Join-Path $payload 'corral_desktopmenu.msix'
if (Test-Path $msix) { Remove-Item $msix -Force }
& $makeappx pack /d $sparse /p $msix /o /nv | Out-Null
if ($LASTEXITCODE -ne 0 -or -not (Test-Path $msix)) { throw 'makeappx failed' }
Sign-AppxFile $msix $cert $signtool

Write-Host "[4/5] Building installer (release) ..."
cargo build --release --manifest-path (Join-Path $root 'installer\Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'installer build failed' }

$dist = Join-Path $root 'dist'
# 构建全部成功后才清空 dist 里的旧包，避免中途失败把上一版可用安装包删掉
if (Test-Path -LiteralPath $dist) {
    foreach ($item in Get-ChildItem -LiteralPath $dist -Force) {
        Remove-Item -LiteralPath $item.FullName -Recurse -Force
    }
} else {
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
}
$out = Join-Path $dist "Corral-Setup-$ver.exe"
Copy-Item (Join-Path $root 'installer\target\release\corral-setup.exe') $out -Force

Write-Host "[5/5] Signing installer ..."
Sign-CorralFile $out $cert $signtool

$size = [math]::Round((Get-Item $out).Length / 1MB, 2)
Write-Host "Installer created: $out ($size MB)"
