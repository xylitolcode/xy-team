#Requires -Version 5.1
<#
.SYNOPSIS
    打 release 包：编译 release、压缩、生成 .sha256 和 latest.json。

.DESCRIPTION
    产物命名固定为 team-v<版本>-<target>.zip / .tar.gz，安装脚本按这个名字找。
    latest.json 是安装脚本和 team update check 共用的清单，多次打包会按 target 合并。

.EXAMPLE
    .\scripts\package.ps1
    .\scripts\package.ps1 -Version 0.1.0 -SkipBuild
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$Repo = $(if ($env:TEAM_REPO) { $env:TEAM_REPO } else { 'xylitolcode/xy-team' }),
    [string]$OutDir = 'dist',
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# ---- 版本：默认取 Cargo.toml
if (-not $Version) {
    $line = Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"(.+)"' | Select-Object -First 1
    if (-not $line) { throw 'Cargo.toml 里读不到 version' }
    $Version = $line.Matches[0].Groups[1].Value
}
$Version = $Version.TrimStart('v')

# ---- 目标三元组：当前主机
$hostTarget = (& rustc -vV | Select-String '^host: (.+)$').Matches[0].Groups[1].Value
if (-not $SkipBuild) {
    Write-Host "编译 release ($hostTarget)" -ForegroundColor Cyan
    & cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release 失败' }
}

$exeName = if ($hostTarget -like '*windows*') { 'team.exe' } else { 'team' }
$bin = Join-Path $root "target\release\$exeName"
if (-not (Test-Path -LiteralPath $bin)) { throw "找不到产物 $bin" }

$outPath = Join-Path $root $OutDir
New-Item -ItemType Directory -Path $outPath -Force | Out-Null

$stageName = "team-v$Version-$hostTarget"
$stage = Join-Path $outPath 'stage' $stageName
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null

Copy-Item -LiteralPath $bin -Destination (Join-Path $stage $exeName) -Force
foreach ($extra in @('README.md', 'LICENSE', 'scripts\install.ps1', 'scripts\install.sh')) {
    $p = Join-Path $root $extra
    if (Test-Path -LiteralPath $p) {
        if ($extra -like 'scripts\*') {
            New-Item -ItemType Directory -Path (Join-Path $stage 'scripts') -Force | Out-Null
            Copy-Item -LiteralPath $p -Destination (Join-Path $stage 'scripts') -Force
        } else {
            Copy-Item -LiteralPath $p -Destination $stage -Force
        }
    }
}

# ---- 打包
if ($hostTarget -like '*windows*') {
    $asset = "$stageName.zip"
    $assetPath = Join-Path $outPath $asset
    if (Test-Path -LiteralPath $assetPath) { Remove-Item -LiteralPath $assetPath -Force }
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $assetPath -CompressionLevel Optimal
} else {
    $asset = "$stageName.tar.gz"
    $assetPath = Join-Path $outPath $asset
    if (Test-Path -LiteralPath $assetPath) { Remove-Item -LiteralPath $assetPath -Force }
    & tar -czf $assetPath -C (Join-Path $outPath 'stage') $stageName
    if ($LASTEXITCODE -ne 0) { throw 'tar 打包失败' }
}

# ---- 校验和
$hash = (Get-FileHash -LiteralPath $assetPath -Algorithm SHA256).Hash.ToLower()
$size = (Get-Item -LiteralPath $assetPath).Length
"$hash  $asset" | Set-Content -LiteralPath "$assetPath.sha256" -Encoding ascii -NoNewline

# ---- 清单
$manifestPath = Join-Path $outPath 'latest.json'
$manifest = if (Test-Path -LiteralPath $manifestPath) {
    Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
} else {
    [pscustomobject]@{ version = $Version; released_at = ''; notes = ''; assets = @() }
}
$url = "https://github.com/$Repo/releases/download/v$Version/$asset"
$kept = @($manifest.assets | Where-Object { $_.target -ne $hostTarget })
$manifest.assets = @($kept) + @([pscustomobject]@{
    target = $hostTarget
    url    = $url
    sha256 = $hash
    size   = $size
})
$manifest.version = $Version
$manifest.released_at = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
$manifest | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $manifestPath -Encoding utf8

Remove-Item -LiteralPath (Join-Path $outPath 'stage') -Recurse -Force

Write-Host "`n产物" -ForegroundColor Green
Write-Host "  $assetPath"
Write-Host "  $assetPath.sha256"
Write-Host "  $manifestPath"
Write-Host "  target $hostTarget · $([math]::Round($size/1MB,2)) MB · sha256 $($hash.Substring(0,12))…"