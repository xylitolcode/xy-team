//! 更新检测。
//!
//! 目前只查本机：当前运行的是哪个副本、本机还有几份 team、哪份新哪份旧，
//! 以及本地若有 `latest.json` 清单，清单里声明的最新版本是多少。
//! 联网查 GitHub Releases 留到发版之后再做，接口形状按同一份清单设计。

use crate::config::{PROTOCOL_VERSION, VERSION};
use crate::error::{AppError, ErrorCode, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
const EXE: &str = "team.exe";
#[cfg(not(windows))]
const EXE: &str = "team";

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

/// `latest.json`：发版时随产物一起上传，安装脚本和更新检测读同一份
#[derive(Debug, Deserialize)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
pub struct Asset {
    pub target: String,
    pub url: String,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
}

fn load_manifest(path: &Path) -> Result<Manifest> {
    let raw = std::fs::read_to_string(path)?;
    serde_json::from_str(&raw)
        .map_err(|e| AppError::new(ErrorCode::ConfigInvalid, format!("清单解析失败: {e}")))
}

// ---------------------------------------------------------------- 探测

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
        std::env::var_os("LOCALAPPDATA")
            .map(|p| PathBuf::from(p).join("Programs").join("team"))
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

pub struct Outcome {
    pub text: String,
    pub data: Value,
}

pub fn check(extra: &[PathBuf], manifest_path: Option<&Path>) -> Result<Outcome> {
    let running = current_exe();
    let current = Version::current();

    let mut seen: Vec<PathBuf> = vec![];
    let mut copies: Vec<(PathBuf, Option<Version>)> = vec![];
    for path in candidate_copies(extra) {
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

    // 清单：显式指定优先，否则在可执行文件附近和当前目录找
    let explicit = manifest_path.map(Path::to_path_buf);
    let manifest_file = match &explicit {
        Some(p) => {
            if !p.is_file() {
                return Err(AppError::new(
                    ErrorCode::Io,
                    format!("找不到清单文件: {}", p.display()),
                ));
            }
            Some(p.clone())
        }
        None => {
            let mut hints = vec![];
            if let Some(dir) = running.parent() {
                hints.push(dir.to_path_buf());
            }
            find_manifest(&hints)
        }
    };
    let manifest = match &manifest_file {
        Some(p) => Some((p.clone(), load_manifest(p)?)),
        None => None,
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
            Some(v) if normalize(path) == normalize(&running) => ("*", "当前运行"),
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
        Some((path, m)) => {
            text.push_str(&format!("清单        {}（声明 {}）\n", path.display(), m.version));
            if !m.assets.is_empty() {
                let targets: Vec<&str> = m.assets.iter().map(|a| a.target.as_str()).collect();
                text.push_str(&format!("            {}\n", targets.join(", ")));
            }
        }
        None => text.push_str("清单        本机没有 latest.json（暂未联网检查远端）\n"),
    }
    if update_available {
        text.push_str(&format!("结论        有更新：{current} → {latest}\n"));
    } else {
        text.push_str(&format!("结论        已是最新（{current}）\n"));
    }
    if copies.iter().filter(|(_, v)| v.is_some()).count() > 1 {
        text.push_str("提示        本机有多份副本，PATH 里先命中的那份才是 shell 实际调用的\n");
    }

    // ---- JSON
    let data = json!({
        "current": {
            "version": current.to_string(),
            "protocol_version": PROTOCOL_VERSION,
            "path": running.display().to_string(),
        },
        "copies": copies.iter().map(|(path, version)| {
            let state = match version {
                None => "unknown",
                Some(v) if normalize(path) == normalize(&running) => "running",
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
        "manifest": manifest.as_ref().map(|(path, m)| json!({
            "path": path.display().to_string(),
            "version": m.version,
            "notes": m.notes,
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