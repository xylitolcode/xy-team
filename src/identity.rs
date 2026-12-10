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

fn default_pointer_path(project_id: &str) -> Result<PathBuf> {
    Ok(credentials_root(project_id)?.join("default"))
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

pub fn set_default_agent(project_id: &str, agent_name: &str) -> Result<()> {
    let path = default_pointer_path(project_id)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, agent_name)?;
    Ok(())
}

pub fn default_agent(project_id: &str) -> Option<String> {
    let path = default_pointer_path(project_id).ok()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let name = raw.trim().to_string();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

/// --agent > TEAM_AGENT_ID > 本地默认身份
/// 注意：这三者只决定"读哪份凭证"，身份以 token 校验结果为准
pub fn resolve_name(explicit: Option<&str>, project_id: &str) -> Result<String> {
    let name = explicit
        .map(str::to_string)
        .or_else(|| std::env::var("TEAM_AGENT_ID").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| default_agent(project_id))
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::AuthFailed,
                "未解析到身份：请用 --agent <name>、TEAM_AGENT_ID 或先 join 一次以设置默认身份",
            )
        })?;
    validate_name(&name)?;
    Ok(name)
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