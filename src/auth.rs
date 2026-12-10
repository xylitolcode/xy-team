use crate::agents::{self, Agent};
use crate::error::{AppError, ErrorCode, Result};
use crate::identity;
use rusqlite::{params, Connection};

/// 通过 token 校验确定当前 Actor。名字只是"读哪份凭证"的选择器。
///
/// 凭证来源优先级：
/// 1. `TEAM_TOKEN` 环境变量 —— 由调度器逐个进程注入，Agent 拿不到别人的
/// 2. `--agent` / `TEAM_AGENT_ID` 选中的凭证文件
///
/// 没有第三级回落。身份不能从本机共享状态里猜——多个 agent 软件同机同目录时，
/// 猜错的后果是别人的写命令静默记到你头上。
pub fn authenticate(conn: &Connection, project_id: &str, explicit: Option<&str>) -> Result<Agent> {
    authenticate_optional(conn, project_id, explicit)?
        .ok_or_else(|| missing_identity(project_id))
}

/// 只读命令用：解析不到身份时返回 None，而不是报错
pub fn authenticate_optional(
    conn: &Connection,
    project_id: &str,
    explicit: Option<&str>,
) -> Result<Option<Agent>> {
    if let Some(token) = env_token() {
        return authenticate_by_token(conn, &token).map(Some);
    }

    let name = match identity::resolve_name(explicit, project_id)? {
        Some(name) => name,
        None => return Ok(None),
    };

    let agent = agents::find_by_name(conn, &name)?.ok_or_else(|| {
        AppError::new(
            ErrorCode::AuthFailed,
            format!("Agent {name} 未在本项目注册，请先 team join --name {name}"),
        )
    })?;

    if !identity::has_token(project_id, &name) {
        return Err(AppError::new(
            ErrorCode::AuthFailed,
            format!("本机缺少 {name} 的凭证文件，请重新 join 或指定正确的 --agent"),
        ));
    }

    let token = identity::read_token(project_id, &name)?;
    let provided = identity::hash_token(&token);

    let stored: String = conn.query_row(
        "SELECT token_hash FROM agents WHERE id = ?1",
        params![agent.id],
        |r| r.get(0),
    )?;

    if provided != stored {
        return Err(AppError::new(
            ErrorCode::AuthFailed,
            format!("{name} 的凭证与项目记录不匹配，拒绝执行"),
        ));
    }

    agents::touch(conn, &agent.id)?;
    Ok(Some(agent))
}

/// 写命令的入口：没身份就直接拒绝，不做任何猜测
pub fn require_identity<'a>(identity: &'a Option<Agent>, project_id: &str) -> Result<&'a Agent> {
    identity
        .as_ref()
        .ok_or_else(|| missing_identity(project_id))
}

fn missing_identity(project_id: &str) -> AppError {
    let known = identity::local_agents(project_id);
    let hint = if known.is_empty() {
        "本机还没有 join 过任何身份，先 team join --name <名字>".to_string()
    } else {
        format!("本机已 join：{}", known.join("、"))
    };
    AppError::new(
        ErrorCode::AuthFailed,
        format!(
            "未解析到身份：这条命令会写账本，必须说明自己是谁。\
             用 --agent <名字>，或在环境里 export TEAM_AGENT_ID=<名字>（{}）",
            hint
        ),
    )
}

/// 审核类动作的权限：任务创建者，或具备 reviewer / human / lead 角色
pub fn can_review(actor: &Agent, task_created_by: &str) -> bool {
    if actor.id == task_created_by {
        return true;
    }
    matches!(actor.role.as_deref(), Some("reviewer") | Some("human") | Some("lead"))
}

fn env_token() -> Option<String> {
    match std::env::var("TEAM_TOKEN") {
        Ok(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
        _ => None,
    }
}

/// 直接用 token 反查身份：连名字都不用传，也不依赖本机凭证文件
fn authenticate_by_token(conn: &Connection, token: &str) -> Result<Agent> {
    let hash = identity::hash_token(token);
    let agent = agents::find_by_token(conn, &hash)?.ok_or_else(|| {
        AppError::new(ErrorCode::AuthFailed, "TEAM_TOKEN 与项目内任何 Agent 都不匹配")
    })?;
    agents::touch(conn, &agent.id)?;
    Ok(agent)
}