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
    /// 可调上限，缺省就用默认值；项目里写 [limits] 就能覆盖
    #[serde(default)]
    pub limits: Limits,
    /// 互锁（死锁）告警阈值，缺省就用默认值；项目里写 [deadlock] 就能覆盖
    #[serde(default)]
    pub deadlock: Deadlock,
}

/// 互锁信号升级为「死锁告警」的阈值
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Deadlock {
    /// 同一对信号首次出现后持续多少分钟仍未解，就告警
    #[serde(default = "default_deadlock_warn_minutes")]
    pub warn_after_minutes: i64,
    /// 同一对信号在窗口内被重复看见几次，就告警
    #[serde(default = "default_deadlock_warn_repeats")]
    pub warn_repeats: i64,
}

fn default_deadlock_warn_minutes() -> i64 {
    10
}

fn default_deadlock_warn_repeats() -> i64 {
    2
}

impl Default for Deadlock {
    fn default() -> Self {
        Self {
            warn_after_minutes: default_deadlock_warn_minutes(),
            warn_repeats: default_deadlock_warn_repeats(),
        }
    }
}

impl Deadlock {
    pub fn sanitized(self) -> Self {
        Self {
            warn_after_minutes: self.warn_after_minutes.clamp(1, 1440),
            warn_repeats: self.warn_repeats.clamp(1, 100),
        }
    }
}

/// 各种"别写太长"的硬上限。单位是字符数（按 Unicode 字符算，不是字节）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Limits {
    /// 一条坑的正文上限
    #[serde(default = "default_pit_max_chars")]
    pub pit_max_chars: usize,
    /// 一条坑的标题上限
    #[serde(default = "default_pit_title_chars")]
    pub pit_title_chars: usize,
}

fn default_pit_max_chars() -> usize {
    300
}

fn default_pit_title_chars() -> usize {
    60
}

impl Default for Limits {
    fn default() -> Self {
        Self { pit_max_chars: default_pit_max_chars(), pit_title_chars: default_pit_title_chars() }
    }
}

impl Limits {
    pub fn sanitized(self) -> Self {
        Self {
            pit_max_chars: self.pit_max_chars.clamp(40, 5000),
            pit_title_chars: self.pit_title_chars.clamp(10, 200),
        }
    }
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
            limits: Limits::default(),
            deadlock: Deadlock::default(),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        let mut config: Self = toml::from_str(&raw)?;
        // 手写的上限可能是 0 或者离谱的大数，收进合理区间再用
        config.limits = config.limits.clone().sanitized();
        config.deadlock = config.deadlock.clone().sanitized();
        Ok(config)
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