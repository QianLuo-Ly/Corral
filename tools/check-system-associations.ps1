# Corral system-association safety guard.
#
# Aborts packaging when source or scripts contain code that deletes or rewrites
# Windows file-association registry state:
#   - any delete/remove operation near IsShortcut / lnkfile / piffile / InternetShortcut
#   - any write/delete operation under HKLM\SOFTWARE\Classes (or HKCR) outside Corral's own CLSID
#   - UserChoice / SetUserFTA / assoc.exe / ftype.exe / reg.exe
#
# Restoring a *missing* standard IsShortcut value (empty REG_SZ) is allowed and is
# checked at install time by installer/src/ops.rs (try_restore_shortcut_assoc).
#
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File tools\check-system-associations.ps1 [-Root <repo>]
param([string]$Root = (Split-Path -Parent $PSScriptRoot))
$ErrorActionPreference = 'Stop'
if (-not $Root) { $Root = (Get-Location).Path }
$Root = (Resolve-Path -LiteralPath $Root).Path.TrimEnd('\')

$scanDirs = @('src', 'dock', 'installer', 'autostart', 'sso', 'desktopmenu', 'protocol')
$scanRootFiles = @('build.rs', 'package.ps1', 'package.cmd')
$exts = @('.rs', '.ps1', '.cmd', '.bat', '.xml', '.toml', '.reg')
$skipDirs = @('target', 'payload', 'dist', '.git', '.workbuddy', 'node_modules')

$assocTargets = 'IsShortcut|lnkfile|piffile|InternetShortcut|UserChoice'
$classesTargets = 'SOFTWARE\\Classes|HKEY_CLASSES_ROOT|HKCR'
$removeVerbs = 'delete_value|delete_subkey|DeleteSubKey|DeleteValue|Remove-ItemProperty|Remove-Item\b|reg\s+delete'
$writeVerbs = $removeVerbs + '|set_value|set_raw_value|create_subkey|New-ItemProperty|Set-ItemProperty|reg\s+add|New-Item\b'
$hardBans = 'SetUserFTA|UserChoice|assoc\.exe|ftype\.exe|reg\.exe'
$allowedClsid = '7E3C9A5F-2B41-4D68-9F03-5A8B6C4E1D72'

$files = New-Object System.Collections.Generic.List[string]
foreach ($name in $scanRootFiles) {
    $p = Join-Path $Root $name
    if (Test-Path -LiteralPath $p) { $files.Add($p) }
}
foreach ($d in $scanDirs) {
    $base = Join-Path $Root $d
    if (-not (Test-Path -LiteralPath $base)) { continue }
    Get-ChildItem -LiteralPath $base -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
        if ($exts -notcontains $_.Extension.ToLowerInvariant()) { return }
        $rel = $_.FullName.Substring($Root.Length).TrimStart('\')
        foreach ($part in $rel.Split('\')) {
            if ($skipDirs -contains $part) { return }
        }
        $files.Add($_.FullName)
    }
}

$violations = New-Object System.Collections.Generic.List[string]
foreach ($file in $files) {
    $lines = [System.IO.File]::ReadAllLines($file, [System.Text.Encoding]::UTF8)
    $rel = $file.Substring($Root.Length).TrimStart('\')
    for ($i = 0; $i -lt $lines.Length; $i++) {
        $line = $lines[$i]
        $ln = $i + 1
        if ($line -match $hardBans) {
            $violations.Add("${rel}:${ln}: forbidden file-association pattern ($($Matches[0]))")
        }
        $lo = [Math]::Max(0, $i - 6)
        $hi = [Math]::Min($lines.Length - 1, $i + 6)
        $window = $lines[$lo..$hi] -join "`n"
        if ($line -match $assocTargets) {
            if ($window -match $removeVerbs) {
                $violations.Add("${rel}:${ln}: delete/remove operation near shortcut association value ($($Matches[0]))")
            }
        }
        if ($line -match $classesTargets) {
            if ($line -notmatch $allowedClsid) {
                if ($window -match $writeVerbs) {
                    $violations.Add("${rel}:${ln}: write/delete under HKLM\SOFTWARE\Classes outside Corral CLSID ($($Matches[0]))")
                }
            }
        }
    }
}

if ($violations.Count -gt 0) {
    Write-Host 'System association safety guard FAILED:' -ForegroundColor Red
    foreach ($v in $violations) { Write-Host "  $v" -ForegroundColor Red }
    Write-Host 'Corral must never delete or rewrite Windows file-association values.' -ForegroundColor Red
    exit 1
}
Write-Host "System association safety guard passed ($($files.Count) files)."
exit 0
