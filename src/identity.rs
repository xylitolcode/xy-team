use crate::error::{AppError, ErrorCode, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// 花名合法字符：允许中日韩等非 ASCII 字符（“老金”“小美”都是正当名字），
/// 只挡掉会破坏路径或终端阅读的字符，长度 1..=32
pub fn validate_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    let ok_len = !trimmed.is_empty() && trimmed.chars().count() <= 32;
    let ok_chars = trimmed.chars().all(|c| {
        !c.is_whitespace()
            && !c.is_control()
            && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '.')
    });
    let reserved = matches!(trimmed, "default" | "latest");
    if ok_len && ok_chars && !reserved {
        Ok(())
    } else {
        Err(AppError::new(
            ErrorCode::Usage,
            format!(
                "Agent 名称不合法: {name:?}（1~32 个字符，不能含空白和 / \\ : * ? \" < > | . ，也不能是 default）"
            ),
        ))
    }
}

/// 平台标识：doubao / claude-code / codex 这类，小写字母数字加 - _ .
pub fn validate_platform(platform: &str) -> Result<()> {
    let trimmed = platform.trim();
    let ok_len = !trimmed.is_empty() && trimmed.chars().count() <= 32;
    let ok_chars = trimmed
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'));
    if ok_len && ok_chars {
        Ok(())
    } else {
        Err(AppError::new(
            ErrorCode::Usage,
            format!("平台标识不合法: {platform:?}（1~32 个字符，小写字母、数字、- _ .）"),
        ))
    }
}

/// 凭证根目录：项目外，跟随本机用户
pub fn credentials_root(project_id: &str) -> Result<PathBuf> {
    let base = if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| AppError::new(ErrorCode::Io, "环境变量 LOCALAPPDATA 未设置"))?;
        local.join("agent-team").join("credentials")
    } else {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| AppError::new(ErrorCode::Io, "环境变量 HOME 未设置"))?;
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));
        data.join("agent-team").join("credentials")
    };
    Ok(base.join(project_id))
}

pub fn token_path(project_id: &str, agent_name: &str) -> Result<PathBuf> {
    Ok(credentials_root(project_id)?.join(format!("{agent_name}.token")))
}

/// 32 字节随机数 → 64 位十六进制
pub fn new_token() -> String {
    let a = uuid::Uuid::new_v4().simple().to_string();
    let b = uuid::Uuid::new_v4().simple().to_string();
    format!("{a}{b}")
}

pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.trim().as_bytes());
    format!("{:x}", hasher.finalize())
}

pub fn write_token(project_id: &str, agent_name: &str, token: &str) -> Result<PathBuf> {
    let path = token_path(project_id, agent_name)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, token)?;
    restrict_permissions(&path)?;
    Ok(path)
}

pub fn read_token(project_id: &str, agent_name: &str) -> Result<String> {
    let path = token_path(project_id, agent_name)?;
    if !path.is_file() {
        return Err(AppError::new(
            ErrorCode::AuthFailed,
            format!("未找到 {agent_name} 的凭证文件，请先 team join --name {agent_name}"),
        ));
    }
    let raw = std::fs::read_to_string(&path)?;
    let token = raw.trim().to_string();
    if token.is_empty() {
        return Err(AppError::new(ErrorCode::AuthFailed, "凭证文件内容为空，请重新 join"));
    }
    Ok(token)
}

pub fn has_token(project_id: &str, agent_name: &str) -> bool {
    token_path(project_id, agent_name)
        .map(|p| p.is_file())
        .unwrap_or(false)
}

/// 本机已经 join 过的身份名单（凭证文件就是名单），只用于报错提示
pub fn local_agents(project_id: &str) -> Vec<String> {
    let root = match credentials_root(project_id) {
        Ok(path) => path,
        Err(_) => return Vec::new(),
    };
    let mut names = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("token") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                names.push(stem.to_string());
            }
        }
    }
    names.sort();
    names
}

/// `--agent` > `TEAM_AGENT_ID`，没有第三级回落。
///
/// 身份必须由调用方声明：多个 agent 软件共用一台机器、一个项目目录时，
/// 任何"本机默认身份"都会把 A 的写命令记到 B 头上，而且不报错。
/// 这里宁可返回 None 让上层拒绝执行，也不从共享状态里猜。
pub fn resolve_name(explicit: Option<&str>, _project_id: &str) -> Result<Option<String>> {
    let candidate = explicit
        .map(str::to_string)
        .or_else(|| std::env::var("TEAM_AGENT_ID").ok().filter(|s| !s.trim().is_empty()));
    match candidate {
        Some(name) => {
            validate_name(&name)?;
            Ok(Some(name.trim().to_string()))
        }
        None => Ok(None),
    }
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let perms = std::fs::Permissions::from_mode(0o600);
    std::fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> Result<()> {
    // Windows 上依赖用户目录本身的 ACL，V1 不做额外收紧
    Ok(())
}