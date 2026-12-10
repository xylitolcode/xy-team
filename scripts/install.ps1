#Requires -Version 5.1
<#
.SYNOPSIS
    安装 team（Windows）。可从 GitHub Releases 下载，也可从本地包安装。

.EXAMPLE
    # 装最新版到 %LOCALAPPDATA%\Programs\team
    irm https://raw.githubusercontent.com/xylitolcode/xy-team/main/scripts/install.ps1 | iex

.EXAMPLE
    # 装指定版本
    .\install.ps1 -Version 0.1.0

.EXAMPLE
    # 离线：直接装本地产物（zip 或解压后的目录）
    .\install.ps1 -FromPath .\dist\team-v0.1.0-x86_64-pc-windows-msvc.zip

.NOTES
    脚本可重复执行，重复跑就是覆盖升级。
#>
[CmdletBinding()]
param(
    # latest 或 0.1.0
    [string]$Version = 'latest',
    # 安装目录
    [string]$InstallDir = "$env:LOCALAPPDATA\Programs\team",
    # GitHub 仓库，不填读 TEAM_REPO
    [string]$Repo = $(if ($env:TEAM_REPO) { $env:TEAM_REPO } else { 'xylitolcode/xy-team' }),
    # 本地包路径，给了就不联网
    [string]$FromPath = '',
    # 不修改 PATH
    [switch]$NoPath
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Say($msg) { Write-Host "  $msg" }
function Fail($msg) { Write-Host "  安装失败: $msg" -ForegroundColor Red; exit 1 }

Write-Host "team installer" -ForegroundColor Cyan

# ---- 1. 目标平台
$arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
switch ($arch) {
    'X64'   { $target = 'x86_64-pc-windows-msvc' }
    'Arm64' { $target = 'aarch64-pc-windows-msvc' }
    default { Fail "不支持的架构: $arch" }
}
Say "平台 $target"

# ---- 2. 定位安装包
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("team-install-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Path $tmp -Force | Out-Null

try {
    if ($FromPath) {
        if (-not (Test-Path -LiteralPath $FromPath)) { Fail "本地包不存在: $FromPath" }
        $resolved = (Resolve-Path -LiteralPath $FromPath).Path
        if (Test-Path -LiteralPath $resolved -PathType Container) {
            # 解压后的目录，直接拷
            $exe = Get-ChildItem -LiteralPath $resolved -Filter 'team.exe' -File | Select-Object -First 1
            if (-not $exe) { Fail "目录里没有 team.exe: $resolved" }
            $extracted = $resolved
            Say "来源 本地目录 $resolved"
        } else {
            $pkg = $resolved
            Say "来源 本地包 $pkg"
        }
    } else {
        if ($Version -eq 'latest') {
            try {
                $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" `
                    -Headers @{ 'User-Agent' = 'team-installer' } -TimeoutSec 30
                $Version = $rel.tag_name.TrimStart('v')
            } catch {
                Fail "查询最新版本失败（网络或仓库地址不对）: $($_.Exception.Message)"
            }
        }
        $Version = $Version.TrimStart('v')
        $asset = "team-v$Version-$target.zip"
        $base = "https://github.com/$Repo/releases/download/v$Version"
        $pkg = Join-Path $tmp $asset
        Say "下载 $base/$asset"
        try {
            Invoke-WebRequest -Uri "$base/$asset" -OutFile $pkg -UseBasicParsing -TimeoutSec 300
            Invoke-WebRequest -Uri "$base/$asset.sha256" -OutFile "$pkg.sha256" -UseBasicParsing -TimeoutSec 60
        } catch {
            Fail "下载失败: $($_.Exception.Message)"
        }
    }

    # ---- 3. 校验（有清单就强校验，本地包没有清单则只打印）
    if ($pkg) {
        $actual = (Get-FileHash -LiteralPath $pkg -Algorithm SHA256).Hash.ToLower()
        $sidecar = "$pkg.sha256"
        if (Test-Path -LiteralPath $sidecar) {
            $expected = ((Get-Content -LiteralPath $sidecar -Raw) -split '\s+')[0].ToLower()
            if ($actual -ne $expected) { Fail "校验和不匹配`n  期望 $expected`n  实际 $actual" }
            Say "校验 sha256 通过"
        } else {
            Say "包内无 .sha256，跳过校验（sha256 $actual）"
        }
        $extracted = Join-Path $tmp 'unpack'
        Expand-Archive -LiteralPath $pkg -DestinationPath $extracted -Force
    }

    $src = Get-ChildItem -LiteralPath $extracted -Filter 'team.exe' -Recurse -File | Select-Object -First 1
    if (-not $src) { Fail "包里没有 team.exe" }

    # ---- 4. 落地
    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $dest = Join-Path $InstallDir 'team.exe'
    if (Test-Path -LiteralPath $dest) {
        # 覆盖前先确认没被占用（正在跑 team 的 shell 会占住）
        try { Copy-Item -LiteralPath $src.FullName -Destination $dest -Force }
        catch { Fail "写不进 $dest，可能有 team 进程正在运行: $($_.Exception.Message)" }
        Say "覆盖 $dest"
    } else {
        Copy-Item -LiteralPath $src.FullName -Destination $dest -Force
        Say "安装到 $dest"
    }

    # ---- 5. 清单落到安装目录，team update check 就近就能读到
    try {
        $localManifest = if ($pkg) { Join-Path (Split-Path -Parent $pkg) 'latest.json' } else { Join-Path (Split-Path -Parent $extracted) 'latest.json' }
        if ($pkg -and (Test-Path -LiteralPath $localManifest)) {
            Copy-Item -LiteralPath $localManifest -Destination (Join-Path $InstallDir 'latest.json') -Force
        } elseif ($Version) {
            Invoke-WebRequest -Uri "https://github.com/$Repo/releases/download/v$Version/latest.json" `
                -OutFile (Join-Path $InstallDir 'latest.json') -UseBasicParsing -TimeoutSec 30
        }
        Say "清单 latest.json 已就位"
    } catch {
        Say "清单没取到，不影响使用（update check 会退化成只报本机版本）"
    }

    # ---- 6. PATH
    if (-not $NoPath) {
        $userPath = [Environment]::GetEnvironmentVariable('PATH', 'User')
        $parts = @()
        if ($userPath) { $parts = $userPath -split ';' | Where-Object { $_ } }
        if ($parts -notcontains $InstallDir) {
            $newPath = (@($parts) + $InstallDir) -join ';'
            [Environment]::SetEnvironmentVariable('PATH', $newPath, 'User')
            Say "已加入用户 PATH（新窗口生效）"
        }
        if (($env:PATH -split ';') -notcontains $InstallDir) {
            $env:PATH = "$env:PATH;$InstallDir"
        }
    }

    # ---- 7. 自检
    $ver = & $dest --version
    if ($LASTEXITCODE -ne 0) { Fail "装完跑不起来，退出码 $LASTEXITCODE" }
    Say "自检 $ver"
    Write-Host "完成。下一步：在项目目录里跑 team init" -ForegroundColor Green
}
finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}