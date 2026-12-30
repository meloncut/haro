<#
.SYNOPSIS
    Haro Windows 安装与更改安装目录脚本（支持默认目录、自定义路径、图形化选目录与旧目录迁移）。

.DESCRIPTION
    1. 默认安装目录：%LOCALAPPDATA%\Programs\Haro（如已记录自定义目录则优先沿用）。
    2. 支持 -InstallDir "D:\Apps\Haro" 指定安装目录，或 -ChooseDir 弹出系统文件夹选择框。
    3. 支持 -MigrateFrom "C:\Old\Haro" 或自动检测上次安装目录，更改安装目录时同步更新快捷方式并可选清理旧程序文件。
    4. 安装完整包含 Haro.exe、haro-server.exe、haro-mcp.exe 与 ui/ 前端资源，并逐文件核验 SHA-256。
#>
[CmdletBinding()]
param(
    [string]$InstallDir = "",
    [string]$SourceDir = "",
    [switch]$ChooseDir,
    [string]$MigrateFrom = "",
    [switch]$RemoveOldAfterMigrate,
    [switch]$NoShortcuts,
    [switch]$NoRegistry,
    [switch]$SkipStopRunning,
    [switch]$LaunchAfterInstall
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RegPath = "HKCU:\Software\Haro"
$DefaultInstallDir = Join-Path $env:LOCALAPPDATA "Programs\Haro"

function Get-RecordedInstallDir {
    if (Test-Path $RegPath) {
        try {
            $val = (Get-ItemProperty -Path $RegPath -Name "InstallDir" -ErrorAction SilentlyContinue).InstallDir
            if ($val -and $val.Trim().Length -gt 0) {
                return $val.Trim()
            }
        } catch {}
    }
    return ""
}

function Select-FolderDialog([string]$InitialDir) {
    Add-Type -AssemblyName System.Windows.Forms
    $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
    $dlg.Description = "请选择 Haro（哈罗中枢）的安装目录（将自动创建 Haro 子目录或安装到所选目录）"
    $dlg.ShowNewFolderButton = $true
    if ($InitialDir -and (Test-Path $InitialDir)) {
        $dlg.SelectedPath = $InitialDir
    }
    $owner = New-Object System.Windows.Forms.Form
    $owner.TopMost = $true
    if ($dlg.ShowDialog($owner) -eq [System.Windows.Forms.DialogResult]::OK) {
        return $dlg.SelectedPath
    }
    return ""
}

function Resolve-SourceLayout([string]$ExplicitSource) {
    $scriptDir = Split-Path -Parent $PSCommandPath
    $repoRoot = Split-Path -Parent $scriptDir

    $candidates = @()
    if ($ExplicitSource) {
        $candidates += $ExplicitSource
    }
    $candidates += $scriptDir
    $candidates += (Join-Path $repoRoot "target\release")

    foreach ($cand in $candidates) {
        if (-not (Test-Path $cand)) { continue }
        $desktopExe = if (Test-Path (Join-Path $cand "Haro.exe")) {
            Join-Path $cand "Haro.exe"
        } elseif (Test-Path (Join-Path $cand "haro-desktop.exe")) {
            Join-Path $cand "haro-desktop.exe"
        } else {
            ""
        }
        $serverExe = Join-Path $cand "haro-server.exe"
        $mcpExe = Join-Path $cand "haro-mcp.exe"
        $uiDir = if (Test-Path (Join-Path $cand "ui\index.html")) {
            Join-Path $cand "ui"
        } elseif (Test-Path (Join-Path $repoRoot "ui\index.html")) {
            Join-Path $repoRoot "ui"
        } else {
            ""
        }
        if ($desktopExe -and (Test-Path $serverExe) -and $uiDir) {
            return [PSCustomObject]@{
                DesktopExe = $desktopExe
                ServerExe  = $serverExe
                McpExe     = if (Test-Path $mcpExe) { $mcpExe } else { "" }
                UiDir      = $uiDir
            }
        }
    }
    throw "未找到已编译的 Haro 产物（需包含 Haro.exe/haro-desktop.exe、haro-server.exe 与 ui/ 目录）。请先运行 cargo build --release --workspace 或通过 -SourceDir 指定产物目录。"
}

function New-Shortcut([string]$ShortcutPath, [string]$TargetPath, [string]$WorkingDir, [string]$Description) {
    $wsh = New-Object -ComObject WScript.Shell
    $sc = $wsh.CreateShortcut($ShortcutPath)
    $sc.TargetPath = $TargetPath
    $sc.WorkingDirectory = $WorkingDir
    $sc.IconLocation = "$TargetPath,0"
    $sc.Description = $Description
    $sc.Save()
}

$recordedDir = Get-RecordedInstallDir
$effectiveDefault = if ($recordedDir) { $recordedDir } else { $DefaultInstallDir }

if ($ChooseDir) {
    $picked = Select-FolderDialog $effectiveDefault
    if (-not $picked) {
        Write-Host "已取消目录选择，未做任何改动。"
        exit 0
    }
    if ((Split-Path -Leaf $picked) -ine "Haro") {
        $InstallDir = Join-Path $picked "Haro"
    } else {
        $InstallDir = $picked
    }
} elseif (-not $InstallDir) {
    $InstallDir = $effectiveDefault
}

$InstallDir = [System.IO.Path]::GetFullPath($InstallDir)
$source = Resolve-SourceLayout $SourceDir

$oldDir = ""
if ($MigrateFrom) {
    $oldDir = [System.IO.Path]::GetFullPath($MigrateFrom)
} elseif ($recordedDir -and ([System.IO.Path]::GetFullPath($recordedDir) -ine $InstallDir)) {
    $oldDir = [System.IO.Path]::GetFullPath($recordedDir)
}

Write-Host "=== Haro Windows 安装程序 ==="
Write-Host "目标安装目录: $InstallDir"
if ($oldDir) {
    Write-Host "检测到旧安装目录（将执行目录变更）: $oldDir"
}

# 停止运行中的 Haro / haro-server（不强杀正在为外部宿主服务的 haro-mcp，除非目标路径正被占用）
if (-not $SkipStopRunning) {
    Get-Process -Name "Haro", "haro-server" -ErrorAction SilentlyContinue | ForEach-Object {
        try { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue } catch {}
    }
    Start-Sleep -Milliseconds 350
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$destUi = Join-Path $InstallDir "ui"
New-Item -ItemType Directory -Force -Path $destUi | Out-Null

$filePairs = @(
    @($source.DesktopExe, (Join-Path $InstallDir "Haro.exe")),
    @($source.ServerExe,  (Join-Path $InstallDir "haro-server.exe"))
)
if ($source.McpExe) {
    $filePairs += ,@($source.McpExe, (Join-Path $InstallDir "haro-mcp.exe"))
}

foreach ($pair in $filePairs) {
    $srcFile = $pair[0]
    $dstFile = $pair[1]
    try {
        Copy-Item -Path $srcFile -Destination $dstFile -Force
    } catch {
        if ((Split-Path -Leaf $dstFile) -ieq "haro-mcp.exe") {
            Write-Warning "haro-mcp.exe 正被外部客户端占用，已跳过覆盖（其余核心文件已更新）。"
            continue
        }
        throw
    }
    $h1 = (Get-FileHash -Path $srcFile -Algorithm SHA256).Hash
    $h2 = (Get-FileHash -Path $dstFile -Algorithm SHA256).Hash
    if ($h1 -ne $h2) {
        throw "安装校验失败（SHA-256 不一致）：$dstFile"
    }
    Write-Host "  [OK] $(Split-Path -Leaf $dstFile) (SHA256=$($h2.Substring(0,12))...)"
}

# 同步前端 UI 资源并核验核心入口文件
Get-ChildItem -Path $source.UiDir -File | ForEach-Object {
    $dst = Join-Path $destUi $_.Name
    Copy-Item -Path $_.FullName -Destination $dst -Force
    $h1 = (Get-FileHash -Path $_.FullName -Algorithm SHA256).Hash
    $h2 = (Get-FileHash -Path $dst -Algorithm SHA256).Hash
    if ($h1 -ne $h2) {
        throw "UI 文件校验失败（SHA-256 不一致）：$dst"
    }
}
Write-Host "  [OK] ui/ 前端资源已完整同步并校验通过"

if (-not $NoRegistry) {
    New-Item -Path $RegPath -Force | Out-Null
    Set-ItemProperty -Path $RegPath -Name "InstallDir" -Value $InstallDir
    Set-ItemProperty -Path $RegPath -Name "UpdatedAt" -Value (Get-Date -Format "o")
}

if (-not $NoShortcuts) {
    $desktopShortcut = Join-Path ([Environment]::GetFolderPath("Desktop")) "Haro.lnk"
    $startMenuDir = Join-Path ([Environment]::GetFolderPath("Programs")) "Haro"
    New-Item -ItemType Directory -Force -Path $startMenuDir | Out-Null
    $startShortcut = Join-Path $startMenuDir "Haro.lnk"
    $haroExe = Join-Path $InstallDir "Haro.exe"
    New-Shortcut $desktopShortcut $haroExe $InstallDir "哈罗中枢 · Haro"
    New-Shortcut $startShortcut $haroExe $InstallDir "哈罗中枢 · Haro"
    Write-Host "  [OK] 桌面与开始菜单快捷方式已指向：$haroExe"
}

if ($oldDir -and $RemoveOldAfterMigrate -and (Test-Path $oldDir) -and ($oldDir -ine $InstallDir)) {
    foreach ($oldItem in @("Haro.exe", "haro-server.exe", "haro-mcp.exe", "ui")) {
        $p = Join-Path $oldDir $oldItem
        if (Test-Path $p) {
            Remove-Item -Path $p -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    Write-Host "  [OK] 已清理旧目录程序文件：$oldDir"
}

if ($LaunchAfterInstall) {
    Start-Process -FilePath (Join-Path $InstallDir "Haro.exe") -WorkingDirectory $InstallDir
    Write-Host "  [OK] 已启动新版 Haro.exe"
}

Write-Host "安装完成：$InstallDir"
