use crate::error::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const PROTOCOL_VERSION: &str = "1";

/// 二进制版本，取自 Cargo.toml
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// `team --version` 的完整一行。协议版本直接写在字符串里，
/// 由下面的单测盯着它和 `PROTOCOL_VERSION` 不许对不上。
pub const VERSION_BANNER: &str = concat!(env!("CARGO_PKG_VERSION"), " (protocol 1)");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub project: ProjectMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub id: String,
    pub name: String,
    pub root_path: String,
    pub created_at: i64,
    #[serde(default = "default_protocol_version")]
    pub protocol_version: String,
}

fn default_protocol_version() -> String {
    PROTOCOL_VERSION.to_string()
}

impl ProjectConfig {
    pub fn new(id: String, name: String, root_path: String, created_at: i64) -> Self {
        Self {
            project: ProjectMeta {
                id,
                name,
                root_path,
                created_at,
                protocol_version: default_protocol_version(),
            },
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&raw)?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let raw = toml::to_string_pretty(self)?;
        std::fs::write(path, raw)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// `team --version` 上写的协议版本必须和代码里的常量一致，
    /// 否则升级二进制后 Agent 会按旧协议对话。
    #[test]
    fn version_banner_matches_protocol_constant() {
        let expected = format!("{} (protocol {})", super::VERSION, super::PROTOCOL_VERSION);
        assert_eq!(super::VERSION_BANNER, expected);
    }
}