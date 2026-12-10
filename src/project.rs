use crate::config::ProjectConfig;
use crate::db;
use crate::error::{AppError, ErrorCode, Result};
use crate::util::{display_relative, now_ts};
use std::fs;
use std::path::{Path, PathBuf};

pub const STATE_DIR: &str = ".agent-team";
pub const CONFIG_FILE: &str = "config.toml";
pub const DB_FILE: &str = "state/team.db";
pub const CONTEXT_FILE: &str = "context/project.md";

/// 需要存在的子目录
const SUBDIRS: &[&str] = &[
    "state",
    "context",
    "context/decisions",
    "agents",
    "artifacts",
    "runtime",
    "locks",
];

const GITIGNORE_ENTRIES: &[&str] = &[
    ".agent-team/state/",
    ".agent-team/runtime/",
    ".agent-team/locks/",
];

pub struct InitOutcome {
    pub root: PathBuf,
    pub project_id: String,
    pub name: String,
    pub schema_version: u32,
    pub applied_migrations: Vec<u32>,
    pub created: Vec<String>,
    pub skipped: Vec<String>,
}

fn marker_path(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join(CONFIG_FILE)
}

pub fn state_dir(root: &Path) -> PathBuf {
    root.join(STATE_DIR)
}

pub fn db_path(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join(DB_FILE)
}

pub fn load_config(root: &Path) -> Result<ProjectConfig> {
    ProjectConfig::load(&marker_path(root))
}

/// 从 start 向上查找项目根
pub fn find_root(start: &Path) -> Option<PathBuf> {
    let mut cur: Option<&Path> = Some(start);
    while let Some(dir) = cur {
        if marker_path(dir).is_file() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

/// 定位项目根：显式参数优先，否则从 cwd 向上找
pub fn resolve_root(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        let root = std::path::absolute(p)?;
        if marker_path(&root).is_file() {
            return Ok(root);
        }
        return Err(AppError::new(
            ErrorCode::ProjectNotFound,
            format!("{} 不是团队项目（缺少 {STATE_DIR}/{CONFIG_FILE}）", root.display()),
        ));
    }

    let cwd = std::env::current_dir()?;
    let cwd = std::path::absolute(&cwd)?;
    find_root(&cwd).ok_or_else(|| {
        AppError::new(
            ErrorCode::ProjectNotFound,
            "当前目录及其上级均未找到 .agent-team，请先执行 team init",
        )
    })
}

/// 初始化项目协作空间。幂等：已存在的内容一律不覆盖
pub fn init(root: &Path, name: Option<&str>) -> Result<InitOutcome> {
    if !root.exists() {
        fs::create_dir_all(root)?;
    }
    let root = std::path::absolute(root)?;
    let base = state_dir(&root);

    let mut created = Vec::new();
    let mut skipped = Vec::new();

    for sub in SUBDIRS {
        let path = base.join(sub);
        if path.is_dir() {
            skipped.push(display_relative(&root, &path));
        } else {
            fs::create_dir_all(&path)?;
            created.push(display_relative(&root, &path));
        }
    }

    // 配置：已存在则读取，不覆盖
    let config_path = marker_path(&root);
    let config = if config_path.is_file() {
        skipped.push(display_relative(&root, &config_path));
        ProjectConfig::load(&config_path)?
    } else {
        let project_name = name
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                root.file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "team-project".to_string());

        let config = ProjectConfig::new(
            uuid::Uuid::new_v4().to_string(),
            project_name,
            root.to_string_lossy().to_string(),
            now_ts(),
        );
        config.save(&config_path)?;
        created.push(display_relative(&root, &config_path));
        config
    };

    // 数据库 + 迁移
    let db_file = db_path(&root);
    let db_existed = db_file.is_file();
    let mut conn = db::open(&db_file)?;
    let report = db::migrate::migrate(&mut conn)?;
    if !db_existed {
        created.push(display_relative(&root, &db_file));
    } else if report.applied.is_empty() {
        skipped.push(display_relative(&root, &db_file));
    }

    // projects 表留一行真身，空表会让 export/import 对不上号
    conn.execute(
        "INSERT INTO projects (id, name, root_path, created_at, protocol_version)
         SELECT ?1, ?2, ?3, ?4, ?5
         WHERE NOT EXISTS (SELECT 1 FROM projects)",
        rusqlite::params![
            config.project.id,
            config.project.name,
            root.to_string_lossy(),
            now_ts(),
            crate::config::PROTOCOL_VERSION
        ],
    )?;

    // 项目上下文
    let context_path = base.join(CONTEXT_FILE);
    if context_path.is_file() {
        skipped.push(display_relative(&root, &context_path));
    } else {
        fs::write(&context_path, default_project_md(&config))?;
        created.push(display_relative(&root, &context_path));
    }

    // .gitignore
    let gitignore = root.join(".gitignore");
    let (path, changed) = ensure_gitignore(&gitignore)?;
    let label = display_relative(&root, &path);
    if changed {
        created.push(label);
    } else {
        skipped.push(label);
    }

    Ok(InitOutcome {
        root,
        project_id: config.project.id.clone(),
        name: config.project.name.clone(),
        schema_version: report.to,
        applied_migrations: report.applied,
        created,
        skipped,
    })
}

fn ensure_gitignore(path: &Path) -> Result<(PathBuf, bool)> {
    let existing = if path.is_file() { fs::read_to_string(path)? } else { String::new() };
    let mut missing = Vec::new();
    for entry in GITIGNORE_ENTRIES {
        if !existing.lines().any(|line| line.trim() == *entry) {
            missing.push(*entry);
        }
    }
    if missing.is_empty() {
        return Ok((path.to_path_buf(), false));
    }

    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    if !content.contains("# agent-team") {
        content.push_str("\n# agent-team 运行时数据，不入库\n");
    }
    for entry in missing {
        content.push_str(entry);
        content.push('\n');
    }
    fs::write(path, content)?;
    Ok((path.to_path_buf(), true))
}

fn default_project_md(config: &ProjectConfig) -> String {
    format!(
        "# {name}\n\n<!-- 人类可编辑的项目背景，team context 会读取本文件 -->\n\n## 项目简介\n\n待补充。\n\n## 技术栈\n\n待补充。\n\n## 约定\n\n待补充。\n\n---\n\n项目 ID：`{id}`\n"
        , name = config.project.name
        , id = config.project.id
    )
}