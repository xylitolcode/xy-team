#!/usr/bin/env sh
# team 安装脚本（Linux / macOS）
#
#   curl -fsSL https://raw.githubusercontent.com/xylitolcode/xy-team/main/scripts/install.sh | sh
#   ./install.sh --version 0.1.0
#   ./install.sh --from ./dist/team-v0.1.0-x86_64-unknown-linux-gnu.tar.gz
#
# 可重复执行：重复跑就是覆盖升级。只需 sh + curl 或 wget。
set -eu

REPO="${TEAM_REPO:-xylitolcode/xy-team}"
VERSION="latest"
INSTALL_DIR="${TEAM_INSTALL_DIR:-$HOME/.local/bin}"
FROM_PATH=""
NO_PATH=0

say() { printf '  %s\n' "$*"; }
die() { printf '  安装失败: %s\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --version) VERSION="$2"; shift 2 ;;
    --install-dir) INSTALL_DIR="$2"; shift 2 ;;
    --repo) REPO="$2"; shift 2 ;;
    --from) FROM_PATH="$2"; shift 2 ;;
    --no-path) NO_PATH=1; shift ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) die "未知参数 $1" ;;
  esac
done

printf 'team installer\n'

# ---- 1. 目标平台
os=$(uname -s)
arch=$(uname -m)
case "$os" in
  Linux*)  os_part="unknown-linux-gnu" ;;
  Darwin*) os_part="apple-darwin" ;;
  *) die "不支持的系统: $os" ;;
esac
case "$arch" in
  x86_64|amd64) arch_part="x86_64" ;;
  arm64|aarch64) arch_part="aarch64" ;;
  *) die "不支持的架构: $arch" ;;
esac
target="${arch_part}-${os_part}"
say "平台 $target"

download() { # url dest
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --retry 3 -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$2" "$1"
  else
    die "需要 curl 或 wget"
  fi
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d' ' -f1
  else echo ""; fi
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

# ---- 2. 定位安装包
if [ -n "$FROM_PATH" ]; then
  [ -f "$FROM_PATH" ] || die "本地包不存在: $FROM_PATH"
  pkg="$FROM_PATH"
  say "来源 本地包 $pkg"
else
  if [ "$VERSION" = "latest" ]; then
    api=$(download "https://api.github.com/repos/$REPO/releases/latest" "$tmp/rel.json" 2>/dev/null && cat "$tmp/rel.json" || true)
    [ -n "$api" ] || die "查询最新版本失败（网络或仓库地址不对）"
    VERSION=$(printf '%s' "$api" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"v\{0,1\}\([^"]*\)".*/\1/p' | head -n 1)
    [ -n "$VERSION" ] || die "解析不到版本号"
  fi
  ext="tar.gz"
  asset="team-v$VERSION-$target.$ext"
  base="https://github.com/$REPO/releases/download/v$VERSION"
  pkg="$tmp/$asset"
  say "下载 $base/$asset"
  download "$base/$asset" "$pkg" || die "下载失败"
  if download "$base/$asset.sha256" "$pkg.sha256" 2>/dev/null; then :; fi
fi

# ---- 3. 校验
actual=$(sha256_of "$pkg")
if [ -f "$pkg.sha256" ]; then
  expected=$(cut -d' ' -f1 < "$pkg.sha256")
  [ "$actual" = "$expected" ] || die "校验和不匹配
  期望 $expected
  实际 $actual"
  say "校验 sha256 通过"
else
  say "无 .sha256，跳过校验（sha256 $actual）"
fi

# ---- 4. 解包
mkdir -p "$tmp/unpack"
case "$pkg" in
  *.tar.gz|*.tgz) tar -xzf "$pkg" -C "$tmp/unpack" ;;
  *.zip) command -v unzip >/dev/null 2>&1 || die "需要 unzip"; unzip -q "$pkg" -d "$tmp/unpack" ;;
  *) die "不认识的包格式: $pkg" ;;
esac

src=$(find "$tmp/unpack" -type f -name team | head -n 1)
[ -n "$src" ] || die "包里没有 team"

# ---- 5. 落地
mkdir -p "$INSTALL_DIR"
dest="$INSTALL_DIR/team"
cp "$src" "$dest.tmp"
chmod 755 "$dest.tmp"
mv -f "$dest.tmp" "$dest"   # 原子替换，正在运行的旧进程不受影响
say "安装到 $dest"

# ---- 6. 清单落到安装目录，team update check 就近就能读到
manifest_src="$(dirname "$pkg")/latest.json"
if [ -f "$manifest_src" ]; then
  cp "$manifest_src" "$INSTALL_DIR/latest.json" && say "清单 latest.json 已就位"
elif [ -z "$FROM_PATH" ] && download "$base/latest.json" "$INSTALL_DIR/latest.json" 2>/dev/null; then
  say "清单 latest.json 已就位"
else
  say "清单没取到，不影响使用（update check 会退化成只报本机版本）"
fi

# ---- 7. PATH
if [ "$NO_PATH" -eq 0 ]; then
  case ":${PATH}:" in
    *":$INSTALL_DIR:"*) : ;;
    *)
      for rc in "$HOME/.bashrc" "$HOME/.zshrc" "$HOME/.profile"; do
        [ -f "$rc" ] || continue
        grep -q "team-install-path" "$rc" 2>/dev/null && continue
        printf '\n# team-install-path\nexport PATH="%s:$PATH"\n' "$INSTALL_DIR" >> "$rc"
        say "已写入 $rc（重开 shell 生效）"
      done
      ;;
  esac
fi

# ---- 8. 自检
ver=$("$dest" --version) || die "装完跑不起来"
say "自检 $ver"
printf '完成。下一步：在项目目录里跑 team init\n'