//! 更新检测与自更新。
//!
//! 检查分两层：本机（哪几份 team、版本新旧、本地清单）+ 远端（GitHub Release 的
//! `latest.json`）。应用更新只做一件事：下包、校验 sha256、把当前可执行文件换掉。

use crate::config::{PROTOCOL_VERSION, VERSION};
use crate::error::{AppError, ErrorCode, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[cfg(windows)]
const EXE: &str = "team.exe";
#[cfg(not(windows))]
const EXE: &str = "team";

/// 默认仓库，可用 --repo 或 TEAM_REPO 覆盖
pub const DEFAULT_REPO: &str = "xylitolcode/xy-team";

/// 当前二进制对应的 Release 资产 target
pub const TARGET: &str = {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(all(windows, target_arch = "aarch64"))]
    {
        "aarch64-pc-windows-msvc"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(not(any(
        all(windows, target_arch = "x86_64"),
        all(windows, target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    {
        "unknown"
    }
};

const USER_AGENT: &str = concat!("team-cli/", env!("CARGO_PKG_VERSION"));

// ---------------------------------------------------------------- 版本号

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

impl Version {
    /// 接受 `1.2.3`、`v1.2.3`、`1.2.3-beta.1`
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let (core, pre) = match s.split_once('-') {
            Some((head, tail)) if !tail.is_empty() => (head, Some(tail.to_string())),
            Some((head, _)) => (head, None),
            None => (s, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().unwrap_or("0").parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self { major, minor, patch, pre })
    }

    pub fn current() -> Self {
        Self::parse(VERSION).expect("Cargo 版本号必须是合法的 x.y.z")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                // 正式版高于同号的预发布版
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// ---------------------------------------------------------------- 清单

/// `latest.json`：发版时随产物一起上传，安装脚本、更新检测、自更新读同一份
#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub target: String,
    pub url: String,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
}

impl Manifest {
    pub fn pick(&self, target: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.target == target)
    }
}

fn load_manifest(path: &Path) -> Result<Manifest> {
    let raw = std::fs::read_to_string(path)?;
    parse_manifest(raw.as_bytes())
}

fn parse_manifest(bytes: &[u8]) -> Result<Manifest> {
    serde_json::from_slice(bytes)
        .map_err(|e| AppError::new(ErrorCode::ConfigInvalid, format!("清单解析失败: {e}")))
}

pub fn repo_name(cli: Option<&str>) -> String {
    if let Some(r) = cli.map(str::trim).filter(|r| !r.is_empty()) {
        return r.to_string();
    }
    if let Ok(r) = std::env::var("TEAM_REPO") {
        if !r.trim().is_empty() {
            return r.trim().to_string();
        }
    }
    DEFAULT_REPO.to_string()
}

// ---------------------------------------------------------------- 网络

fn http_get(url: &str) -> Result<Vec<u8>> {
    let resp = ureq::get(url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/octet-stream, application/json")
        .timeout(Duration::from_secs(120))
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => {
                AppError::new(ErrorCode::Network, format!("请求失败 HTTP {code}: {url}"))
            }
            other => AppError::new(ErrorCode::Network, format!("连不上 {url}: {other}")),
        })?;
    let mut buf = Vec::new();
    resp.into_reader()
        .take(256 * 1024 * 1024)
        .read_to_end(&mut buf)?;
    Ok(buf)
}

/// 远端清单：指定版本读该 tag 的 latest.json，否则读 latest release 的
pub fn fetch_manifest(repo: &str, version: Option<&str>) -> Result<Manifest> {
    let url = match version {
        Some(v) => format!(
            "https://github.com/{repo}/releases/download/v{}/latest.json",
            v.trim_start_matches('v')
        ),
        None => format!("https://github.com/{repo}/releases/latest/download/latest.json"),
    };
    parse_manifest(&http_get(&url)?)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ---------------------------------------------------------------- 本机探测

fn current_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from(EXE))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// 安装脚本的默认落点，和 scripts/install.* 保持一致
fn default_install_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Programs").join("team"))
    } else {
        home_dir().map(|h| h.join(".local").join("bin"))
    }
}

fn candidate_copies(extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = vec![current_exe()];
    if let Some(dir) = default_install_dir() {
        out.push(dir.join(EXE));
    }
    if let Some(home) = home_dir() {
        out.push(home.join(".local").join("bin").join(EXE));
        out.push(home.join(".cargo").join("bin").join(EXE));
    }
    if let Some(paths) = std::env::var_os("PATH") {
        out.extend(std::env::split_paths(&paths).map(|d| d.join(EXE)));
    }
    out.extend(extra.iter().cloned());
    out
}

fn normalize(path: &Path) -> PathBuf {
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let text = canon.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        PathBuf::from(text.to_lowercase())
    } else {
        PathBuf::from(text)
    }
}

/// 只认文件名是 team 的可执行文件，跑一下 `--version` 取版本号
fn probe_version(path: &Path) -> Option<Version> {
    let stem = path.file_stem()?.to_string_lossy().to_lowercase();
    if stem != "team" {
        return None;
    }
    let out = Command::new(path).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_whitespace().find_map(Version::parse)
}

fn find_manifest(hints: &[PathBuf]) -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = vec![];
    for base in hints {
        cands.push(base.join("latest.json"));
        cands.push(base.join("releases").join("latest.json"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        cands.push(cwd.join("latest.json"));
        cands.push(cwd.join("releases").join("latest.json"));
        cands.push(cwd.join("dist").join("latest.json"));
    }
    cands.into_iter().find(|p| p.is_file())
}

// ---------------------------------------------------------------- 检查

pub struct CheckOpts<'a> {
    pub extra: &'a [PathBuf],
    pub manifest: Option<&'a Path>,
    /// 联网查远端 release
    pub online: bool,
    pub repo: &'a str,
}

pub struct Outcome {
    pub text: String,
    pub data: Value,
}

pub fn check(opts: &CheckOpts) -> Result<Outcome> {
    let running = current_exe();
    let current = Version::current();
    // 顺手清掉上次自更新留下的备份（运行中的那个删不掉，等下次）
    cleanup_stale(&running);

    let mut seen: Vec<PathBuf> = vec![];
    let mut copies: Vec<(PathBuf, Option<Version>)> = vec![];
    for path in candidate_copies(opts.extra) {
        if !path.is_file() {
            continue;
        }
        let key = normalize(&path);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let version = if normalize(&path) == normalize(&running) {
            Some(current.clone())
        } else {
            probe_version(&path)
        };
        copies.push((path, version));
    }

    // 清单：显式指定 > 联网 > 可执行文件附近的本地文件
    let remote;
    let manifest_file: Option<PathBuf>;
    let origin;
    if let Some(p) = opts.manifest {
        if !p.is_file() {
            return Err(AppError::new(
                ErrorCode::Io,
                format!("找不到清单文件: {}", p.display()),
            ));
        }
        origin = "指定文件".to_string();
        manifest_file = Some(p.to_path_buf());
        remote = None;
    } else if opts.online {
        origin = format!("远端 GitHub（{}）", opts.repo);
        remote = Some(fetch_manifest(opts.repo, None)?);
        manifest_file = None;
    } else {
        let mut hints = vec![];
        if let Some(dir) = running.parent() {
            hints.push(dir.to_path_buf());
        }
        manifest_file = find_manifest(&hints);
        origin = "本机".to_string();
        remote = None;
    }
    let manifest = match (&manifest_file, &remote) {
        (Some(p), _) => Some((p.display().to_string(), load_manifest(p)?)),
        (None, Some(m)) => Some((origin.clone(), m.clone())),
        (None, None) => None,
    };

    let manifest_version = manifest
        .as_ref()
        .and_then(|(_, m)| Version::parse(&m.version));

    // 本机能拿到的最新版本：本机副本与清单里取最大
    let mut latest = Some(current.clone());
    for (_, v) in &copies {
        if let Some(v) = v {
            if Some(v) > latest.as_ref() {
                latest = Some(v.clone());
            }
        }
    }
    if let Some(v) = &manifest_version {
        if Some(v) > latest.as_ref() {
            latest = Some(v.clone());
        }
    }
    let latest = latest.expect("至少是当前版本");
    let update_available = latest > current;

    // ---- 文本
    let mut text = String::new();
    text.push_str(&format!("team {current} · protocol {PROTOCOL_VERSION}\n"));
    text.push_str(&format!("运行中      {}\n", running.display()));
    text.push_str(&format!("\n本机找到 {} 份 team：\n", copies.len()));
    for (path, version) in &copies {
        let (mark, label) = match version {
            None => ("?", "版本未知"),
            Some(_) if normalize(path) == normalize(&running) => ("*", "当前运行"),
            Some(v) if *v == current => ("=", "同版本"),
            Some(v) if *v > current => ("+", "比当前新，可切换"),
            Some(_) => ("-", "比当前旧"),
        };
        let shown = version
            .as_ref()
            .map(|v| v.to_string())
            .unwrap_or_else(|| "?".to_string());
        text.push_str(&format!("  {mark} {shown:<10} {}  （{label}）\n", path.display()));
    }
    match &manifest {
        Some((origin, m)) => {
            text.push_str(&format!("清单        {origin}（声明 {}）\n", m.version));
            if m.pick(TARGET).is_some() {
                text.push_str(&format!("            本机 target {TARGET} 有对应包\n"));
            } else if !m.assets.is_empty() {
                let targets: Vec<&str> = m.assets.iter().map(|a| a.target.as_str()).collect();
                text.push_str(&format!(
                    "            本机 target {TARGET} 没有对应包，现有：{}\n",
                    targets.join(", ")
                ));
            }
        }
        None => text.push_str("清单        本机没有 latest.json，也没联网（--online 可查远端）\n"),
    }
    if update_available {
        text.push_str(&format!("结论        有更新：{current} → {latest}\n"));
        text.push_str("            跑 team update apply 直接换掉当前二进制\n");
    } else {
        text.push_str(&format!("结论        已是最新（{current}）\n"));
    }
    if copies.iter().filter(|(_, v)| v.is_some()).count() > 1 {
        text.push_str("提示        本机有多份副本，update apply 只换当前运行的那一份\n");
    }

    // ---- JSON
    let data = json!({
        "current": {
            "version": current.to_string(),
            "protocol_version": PROTOCOL_VERSION,
            "target": TARGET,
            "path": running.display().to_string(),
        },
        "copies": copies.iter().map(|(path, version)| {
            let state = match version {
                None => "unknown",
                Some(_) if normalize(path) == normalize(&running) => "running",
                Some(v) if *v == current => "same",
                Some(v) if *v > current => "newer",
                Some(_) => "older",
            };
            json!({
                "path": path.display().to_string(),
                "version": version.as_ref().map(|v| v.to_string()),
                "state": state,
            })
        }).collect::<Vec<_>>(),
        "manifest": manifest.as_ref().map(|(origin, m)| json!({
            "origin": origin,
            "version": m.version,
            "notes": m.notes,
            "has_target": m.pick(TARGET).is_some(),
            "assets": m.assets.iter().map(|a| json!({
                "target": a.target,
                "url": a.url,
                "sha256": a.sha256,
                "size": a.size,
            })).collect::<Vec<_>>(),
        })),
        "latest": latest.to_string(),
        "update_available": update_available,
    });

    Ok(Outcome { text, data })
}

// ---------------------------------------------------------------- 应用更新

pub struct ApplyOpts<'a> {
    pub version: Option<&'a str>,
    pub manifest: Option<&'a Path>,
    pub repo: &'a str,
    pub dry_run: bool,
    pub force: bool,
}

/// 下载、校验、换二进制。不碰项目状态库，跟当前目录是哪个项目无关。
pub fn apply(opts: &ApplyOpts) -> Result<Outcome> {
    let exe = current_exe();
    let current = Version::current();

    // 上次替换留下的备份，能删就删（Windows 上运行中的旧文件删不掉，下次再说）
    cleanup_stale(&exe);

    let manifest = match opts.manifest {
        Some(p) => load_manifest(p)?,
        None => fetch_manifest(opts.repo, opts.version)?,
    };
    let target_version = Version::parse(&manifest.version).ok_or_else(|| {
        AppError::new(
            ErrorCode::UpdateFailed,
            format!("清单里的版本号不认识: {}", manifest.version),
        )
    })?;

    if target_version <= current && !opts.force {
        return Ok(Outcome {
            text: format!(
                "当前 {current} 已经不低于清单里的 {target_version}，不用更新（要重装加 --force）"
            ),
            data: json!({
                "updated": false,
                "current": current.to_string(),
                "latest": target_version.to_string(),
            }),
        });
    }

    let asset = manifest.pick(TARGET).ok_or_else(|| {
        AppError::new(
            ErrorCode::UpdateFailed,
            format!(
                "{} 这个包在 {} 里没有，现有：{}",
                TARGET,
                manifest.version,
                manifest
                    .assets
                    .iter()
                    .map(|a| a.target.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
    })?;

    if opts.dry_run {
        return Ok(Outcome {
            text: format!(
                "试运行：会把 {current} 换成 {target_version}\n  包 {}\n  装到 {}\n",
                asset.url,
                exe.display()
            ),
            data: json!({
                "updated": false,
                "dry_run": true,
                "current": current.to_string(),
                "latest": target_version.to_string(),
                "url": asset.url,
                "target": TARGET,
            }),
        });
    }

    let raw = download(asset)?;
    if let Some(expected) = asset.sha256.as_deref().map(|s| s.trim().to_lowercase()) {
        let actual = sha256_hex(&raw);
        if actual != expected {
            return Err(AppError::new(
                ErrorCode::UpdateFailed,
                format!("包校验和对不上\n  期望 {expected}\n  实际 {actual}"),
            ));
        }
    }
    let binary = extract_binary(&raw, &asset.url)?;
    replace_binary(&exe, &binary)?;
    cleanup_stale(&exe);

    // 自检：换上去的二进制必须能正常报版本
    let ok = Command::new(&exe)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        return Err(AppError::new(
            ErrorCode::UpdateFailed,
            format!("换完跑不起来：{}，建议用安装脚本重装", exe.display()),
        ));
    }

    Ok(Outcome {
        text: format!(
            "{current} → {target_version}\n  已替换 {}\n  下次运行生效（当前进程还是旧的）",
            exe.display()
        ),
        data: json!({
            "updated": true,
            "from": current.to_string(),
            "to": target_version.to_string(),
            "path": exe.display().to_string(),
            "target": TARGET,
            "sha256": sha256_hex(&raw),
        }),
    })
}

fn download(asset: &Asset) -> Result<Vec<u8>> {
    if asset.url.starts_with("http://") || asset.url.starts_with("https://") {
        return http_get(&asset.url);
    }
    // 本地路径，离线或测试用
    let path = asset.url.strip_prefix("file://").unwrap_or(&asset.url);
    Ok(std::fs::read(path)?)
}

fn extract_binary(raw: &[u8], name: &str) -> Result<Vec<u8>> {
    let lower = name.to_lowercase();
    if lower.ends_with(".zip") {
        return from_zip(raw);
    }
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        return from_targz(raw);
    }
    // 裸二进制
    Ok(raw.to_vec())
}

fn from_zip(raw: &[u8]) -> Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(raw))
        .map_err(|e| AppError::new(ErrorCode::UpdateFailed, format!("解压失败: {e}")))?;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| AppError::new(ErrorCode::UpdateFailed, format!("解压失败: {e}")))?;
        if entry.is_dir() {
            continue;
        }
        let is_team = entry
            .name()
            .rsplit(['/', '\\'])
            .next()
            .map(|n| n.eq_ignore_ascii_case(EXE))
            .unwrap_or(false);
        if is_team {
            let mut out = Vec::new();
            entry.read_to_end(&mut out)?;
            return Ok(out);
        }
    }
    Err(AppError::new(
        ErrorCode::UpdateFailed,
        format!("zip 里没有 {EXE}"),
    ))
}

fn from_targz(raw: &[u8]) -> Result<Vec<u8>> {
    let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(raw));
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| AppError::new(ErrorCode::UpdateFailed, format!("解压失败: {e}")))?;
    for entry in entries {
        let mut entry = entry
            .map_err(|e| AppError::new(ErrorCode::UpdateFailed, format!("解压失败: {e}")))?;
        let path = entry
            .path()
            .map_err(|e| AppError::new(ErrorCode::UpdateFailed, format!("解压失败: {e}")))?
            .to_path_buf();
        let is_team = path
            .file_name()
            .map(|n| n.eq_ignore_ascii_case(EXE))
            .unwrap_or(false);
        if is_team {
            let mut out = Vec::new();
            entry.read_to_end(&mut out)?;
            return Ok(out);
        }
    }
    Err(AppError::new(
        ErrorCode::UpdateFailed,
        format!("tar.gz 里没有 {EXE}"),
    ))
}

/// 先把新文件落到同目录，再换掉旧的。Windows 上运行中的 exe 不能覆盖但能改名，
/// 所以走「旧文件改名 → 新文件就位 → 失败回滚」。
fn replace_binary(exe: &Path, bytes: &[u8]) -> Result<()> {
    let dir = exe.parent().ok_or_else(|| {
        AppError::new(
            ErrorCode::UpdateFailed,
            format!("搞不清 {} 所在目录", exe.display()),
        )
    })?;
    let tmp = dir.join(format!(".team-new-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }

    let backup = dir.join(format!("{EXE}.old-{}", crate::util::now_ts()));

    #[cfg(windows)]
    {
        std::fs::rename(exe, &backup).map_err(|e| {
            AppError::new(
                ErrorCode::UpdateFailed,
                format!("改名不了 {}: {e}", exe.display()),
            )
        })?;
        if let Err(e) = std::fs::rename(&tmp, exe) {
            let _ = std::fs::rename(&backup, exe);
            let _ = std::fs::remove_file(&tmp);
            return Err(AppError::new(
                ErrorCode::UpdateFailed,
                format!("新文件没能就位，已回滚: {e}"),
            ));
        }
    }

    #[cfg(not(windows))]
    {
        let _ = backup;
        std::fs::rename(&tmp, exe).map_err(|e| {
            AppError::new(
                ErrorCode::UpdateFailed,
                format!("替换 {} 失败（目录可写吗？）: {e}", exe.display()),
            )
        })?;
    }

    Ok(())
}

fn cleanup_stale(exe: &Path) {
    let Some(dir) = exe.parent() else { return };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(&format!("{EXE}.old-")) || name.starts_with(".team-new-") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Version;

    fn v(s: &str) -> Version {
        Version::parse(s).expect("应该能解析")
    }

    #[test]
    fn parses_plain_and_prefixed_versions() {
        assert_eq!(v("1.2.3").to_string(), "1.2.3");
        assert_eq!(v("v1.2.3").to_string(), "1.2.3");
        assert_eq!(v(" 0.1.0 ").to_string(), "0.1.0");
        assert_eq!(v("1.2.3-beta.1").to_string(), "1.2.3-beta.1");
        assert!(Version::parse("1.2").is_some());
        assert!(Version::parse("team").is_none());
        assert!(Version::parse("1.2.3.4").is_none());
        assert!(Version::parse("").is_none());
    }

    #[test]
    fn orders_by_field_then_prerelease() {
        assert!(v("0.1.0") < v("0.1.1"));
        assert!(v("0.9.9") < v("1.0.0"));
        assert!(v("1.0.0-beta") < v("1.0.0"));
        assert!(v("1.0.0-alpha") < v("1.0.0-beta"));
        assert_eq!(v("1.0.0"), v("v1.0.0"));
    }
}