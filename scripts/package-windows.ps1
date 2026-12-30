<#
.SYNOPSIS
    构建 Haro Windows Release 并生成可自定义安装目录的便携安装包（含一键图形化选目录安装入口）。
#>
[CmdletBinding()]
param(
    [string]$OutputDir = "",
    [switch]$SkipBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $PSCommandPath
$repoRoot = Split-Path -Parent $scriptDir

if (-not $OutputDir) {
    $OutputDir = Join-Path $repoRoot "dist\windows-x64"
}

if (-not $SkipBuild) {
    Push-Location $repoRoot
    try {
        cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release --workspace 失败" }
    } finally {
        Pop-Location
    }
}

$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repoRoot "target" }
$relDir = Join-Path $targetDir "release"

if (Test-Path $OutputDir) {
    Remove-Item -Path $OutputDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path (Join-Path $OutputDir "ui") | Out-Null

Copy-Item (Join-Path $relDir "haro-desktop.exe") (Join-Path $OutputDir "Haro.exe") -Force
Copy-Item (Join-Path $relDir "haro-server.exe") (Join-Path $OutputDir "haro-server.exe") -Force
Copy-Item (Join-Path $relDir "haro-mcp.exe") (Join-Path $OutputDir "haro-mcp.exe") -Force
Copy-Item (Join-Path $repoRoot "ui\*") (Join-Path $OutputDir "ui\") -Recurse -Force
Copy-Item (Join-Path $scriptDir "install-windows.ps1") (Join-Path $OutputDir "install-windows.ps1") -Force

$batContent = @"
@echo off
chcp 65001 >nul
echo ============================================
echo   Haro（哈罗中枢）Windows 安装向导
echo ============================================
echo 1. 直接回车：安装到默认目录（%%LOCALAPPDATA%%\Programs\Haro 或上次目录）
echo 2. 输入 C 后回车：弹出窗口自定义/更改安装目录
echo.
set /p CHOICE=请选择 [默认=直接回车 / 自定义目录=C]: 
if /i "%CHOICE%"=="C" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install-windows.ps1" -SourceDir "%~dp0" -ChooseDir -LaunchAfterInstall
) else (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install-windows.ps1" -SourceDir "%~dp0" -LaunchAfterInstall
)
pause
"@
Set-Content -Path (Join-Path $OutputDir "安装哈罗.bat") -Value $batContent -Encoding UTF8

Write-Host "Windows 便携安装包已生成：$OutputDir"
