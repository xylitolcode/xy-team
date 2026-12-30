use std::fmt;

/// 对外稳定的错误码，Agent 可据此分支处理
#[allow(dead_code)] // 部分错误码要到 Sprint 2 之后才会被真正抛出
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    ProjectNotFound,
    ProjectAlreadyInitialized,
    ConfigInvalid,
    AuthFailed,
    PermissionDenied,
    AgentNotFound,
    AgentOffDuty,
    TaskNotFound,
    TaskStateInvalid,
    TaskAlreadyClaimed,
    TaskLimitReached,
    MessageNotFound,
    MessageStateInvalid,
    DependencyCycle,
    DecisionNotFound,
    DecisionStateInvalid,
    MilestoneNotFound,
    MilestoneLocked,
    PitNotFound,
    SnapshotInvalid,
    SnapshotVersionMismatch,
    SnapshotTargetNotEmpty,
    RequestIdConflict,
    RequestInProgress,
    Network,
    UpdateFailed,
    Timeout,
    Interrupted,
    Db,
    Io,
    Usage,
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProjectNotFound => "PROJECT_NOT_FOUND",
            Self::ProjectAlreadyInitialized => "PROJECT_ALREADY_INITIALIZED",
            Self::ConfigInvalid => "CONFIG_INVALID",
            Self::AuthFailed => "AUTH_FAILED",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::AgentNotFound => "AGENT_NOT_FOUND",
            Self::AgentOffDuty => "AGENT_OFF_DUTY",
            Self::TaskNotFound => "TASK_NOT_FOUND",
            Self::TaskStateInvalid => "TASK_STATE_INVALID",
            Self::TaskAlreadyClaimed => "TASK_ALREADY_CLAIMED",
            Self::TaskLimitReached => "TASK_LIMIT_REACHED",
            Self::MessageNotFound => "MESSAGE_NOT_FOUND",
            Self::MessageStateInvalid => "MESSAGE_STATE_INVALID",
            Self::DependencyCycle => "DEPENDENCY_CYCLE",
            Self::DecisionNotFound => "DECISION_NOT_FOUND",
            Self::DecisionStateInvalid => "DECISION_STATE_INVALID",
            Self::MilestoneNotFound => "MILESTONE_NOT_FOUND",
            Self::MilestoneLocked => "MILESTONE_LOCKED",
            Self::PitNotFound => "PIT_NOT_FOUND",
            Self::SnapshotInvalid => "SNAPSHOT_INVALID",
            Self::SnapshotVersionMismatch => "SNAPSHOT_VERSION_MISMATCH",
            Self::SnapshotTargetNotEmpty => "SNAPSHOT_TARGET_NOT_EMPTY",
            Self::RequestIdConflict => "REQUEST_ID_CONFLICT",
            Self::RequestInProgress => "REQUEST_IN_PROGRESS",
            Self::Network => "NETWORK_ERROR",
            Self::UpdateFailed => "UPDATE_FAILED",
            Self::Timeout => "TIMEOUT",
            Self::Interrupted => "INTERRUPTED",
            Self::Db => "DB_ERROR",
            Self::Io => "IO_ERROR",
            Self::Usage => "USAGE_ERROR",
            Self::Internal => "INTERNAL",
        }
    }

    pub fn exit_code(self) -> i32 {
        match self {
            Self::Usage => 2,
            Self::Timeout => 2,
            Self::Interrupted => 130,
            Self::ProjectNotFound => 3,
            Self::AuthFailed => 4,
            _ => 1,
        }
    }
}

#[derive(Debug)]
pub struct AppError {
    pub code: ErrorCode,
    pub message: String,
    pub details: Option<serde_json::Value>,
    pub cause: Option<String>,
}

impl AppError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), details: None, cause: None }
    }

    #[allow(dead_code)]
    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }

    #[allow(dead_code)]
    pub fn with_cause(mut self, cause: impl fmt::Display) -> Self {
        self.cause = Some(cause.to_string());
        self
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for AppError {}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        Self::new(ErrorCode::Io, format!("文件操作失败: {e}"))
    }
}

impl From<rusqlite::Error> for AppError {
    fn from(e: rusqlite::Error) -> Self {
        Self::new(ErrorCode::Db, format!("数据库错误: {e}"))
    }
}

impl From<toml::de::Error> for AppError {
    fn from(e: toml::de::Error) -> Self {
        Self::new(ErrorCode::ConfigInvalid, format!("配置解析失败: {e}"))
    }
}

impl From<toml::ser::Error> for AppError {
    fn from(e: toml::ser::Error) -> Self {
        Self::new(ErrorCode::ConfigInvalid, format!("配置序列化失败: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, AppError>;