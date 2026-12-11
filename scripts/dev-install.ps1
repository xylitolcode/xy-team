#Requires -Version 5.1
<#
.SYNOPSIS
    本地开发用：编译并把 target\release\team.exe 直接换到安装目录。
    不联网、不读 GitHub Releases、不改 latest.json —— 源码改了就换，省掉发版的往返。

.DESCRIPTION
    - 安装目录里已有 team.exe 时，先按时间戳备份，再覆盖；只保留最近 3 个备份。
    - 哈希相同就跳过，重复跑没有副作用。
    - 有 team 进程在跑会直接拒绝，Windows 上被占用的 exe 换不掉。

.EXAMPLE
    .\scripts\dev-install.ps1

.EXAMPLE
    .\scripts\dev-install.ps1 -SkipBuild      # 已经编译过，只换二进制

.EXAMPLE
    .\scripts\dev-install.ps1 -InstallDir D:\tools\team
#>
[CmdletBinding()]
param(
    # 安装目录，默认与 install.ps1 一致
    [string]$InstallDir = "$env:LOCALAPPDATA\Programs\team",
    # 跳过 cargo build，直接用现有产物
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

if (-not $SkipBuild) {
    Write-Host "编译 release…" -ForegroundColor Cyan
    Push-Location $root
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（退出码 $LASTEXITCODE）" }
    } finally {
        Pop-Location
    }
}

$src = Join-Path $root 'target\release\team.exe'
if (-not (Test-Path -LiteralPath $src)) { throw "没有构建产物: $src" }

$running = Get-Process -Name team -ErrorAction SilentlyContinue
if ($running) {
    $ids = ($running | ForEach-Object { $_.Id }) -join ', '
    throw "有 team 进程在跑（PID $ids），先关掉再换；Windows 下被占用的 exe 覆盖不了"
}

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
$dest = Join-Path $InstallDir 'team.exe'

if (Test-Path -LiteralPath $dest) {
    $oldHash = (Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash
    $newHash = (Get-FileHash -LiteralPath $src -Algorithm SHA256).Hash
    if ($oldHash -eq $newHash) {
        Write-Host "已是最新构建，跳过替换" -ForegroundColor Green
        & $dest --version
        return
    }

    $bak = "$dest.bak-" + (Get-Date -Format 'yyyyMMdd-HHmmss')
    Copy-Item -LiteralPath $dest -Destination $bak
    Write-Host "旧版备份 $bak"
} else {
    Write-Host "全新安装到 $dest"
}

Copy-Item -LiteralPath $src -Destination $dest -Force
Write-Host "已替换 $dest" -ForegroundColor Green

# 只留最近 3 个备份，别让安装目录变成垃圾场
Get-ChildItem -LiteralPath $InstallDir -Filter 'team.exe.bak-*' -File |
    Sort-Object LastWriteTime -Descending |
    Select-Object -Skip 3 |
    Remove-Item -Force -ErrorAction SilentlyContinue

Push-Location $root
try {
    $rev = (git rev-parse --short HEAD 2>$null)
    $dirty = (git status --porcelain 2>$null)
} finally {
    Pop-Location
}
$stamp = if ($rev) { "$rev" + $(if ($dirty) { '+' } else { '' }) } else { 'unknown' }

& $dest --version
Write-Host "构建来源 $stamp · 安装路径 $dest"