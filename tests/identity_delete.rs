use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
}

fn unique(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("team-idn-{tag}-{nanos}")
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(unique(tag));
        let root = base.join("project");
        let home = base.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let s = Self { root, home };
        assert!(s.raw(&["init", "--name", "sandbox"]).status.success());
        s
    }

    fn raw(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_team"))
            .args(args)
            .current_dir(&self.root)
            .env("LOCALAPPDATA", &self.home)
            .env("XDG_DATA_HOME", &self.home)
            .env_remove("TEAM_AGENT_ID")
            .env_remove("TEAM_TOKEN")
            .output()
            .expect("team 运行失败")
    }

    /// 不带任何身份参数
    fn anonymous(&self, args: &[&str]) -> Output {
        self.raw(args)
    }

    fn json(&self, agent: &str, args: &[&str]) -> Value {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        serde_json::from_slice(&out.stdout).expect("stdout 不是合法 JSON")
    }

    fn join(&self, name: &str, role: &str) {
        assert!(self.raw(&["join", "--name", name, "--role", role]).status.success());
    }

    fn task(&self, agent: &str, title: &str, role: &str) -> String {
        let v = self.json(agent, &["task", "create", title, "--role", role]);
        v["data"]["task"]["code"].as_str().unwrap().to_string()
    }

    fn db(&self) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(
            self.root.join(".agent-team").join("state").join("team.db"),
        )
        .unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn
    }

    fn event_count(&self, entity_id: &str) -> i64 {
        self.db()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE entity_id = ?1",
                rusqlite::params![entity_id],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn credentials(&self, project_id: &str) -> PathBuf {
        self.home.join("agent-team").join("credentials").join(project_id)
    }

    fn project_id(&self) -> String {
        let text = std::fs::read_to_string(self.root.join(".agent-team").join("config.toml")).unwrap();
        text.lines()
            .find_map(|line| line.trim().strip_prefix("id = "))
            .map(|v| v.trim().trim_matches('"').to_string())
            .expect("config.toml 里没有 id")
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn write_commands_require_an_explicit_identity() {
    let s = Sandbox::new("no-identity");
    s.join("老金", "backend");

    let out = s.anonymous(&["--format", "json", "task", "create", "无主任务"]);
    assert!(!out.status.success(), "没有身份也能建卡，说明还在猜身份");
    let err: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
    assert_eq!(err["error"]["code"], "AUTH_FAILED", "错误码不对: {}", stderr(&out));
    assert!(
        stderr(&out).contains("老金"),
        "报错里应该列出本机已 join 的身份: {}",
        stderr(&out)
    );

    // 读命令不要求身份
    let out = s.anonymous(&["--format", "json", "task", "list"]);
    assert!(out.status.success(), "匿名读看板应该放行: {}", stderr(&out));

    // whoami 要身份
    assert!(!s.anonymous(&["whoami"]).status.success());
}

#[test]
fn join_never_writes_a_machine_default() {
    let s = Sandbox::new("no-default");
    s.join("老金", "backend");
    s.join("阿毛", "frontend");

    let creds = s.credentials(&s.project_id());
    assert!(
        !creds.join("default").exists(),
        "join 不应该留下本机默认身份指针"
    );

    // 后 join 的人不会把前一个人顶掉：谁都要自报家门
    assert!(!s.anonymous(&["whoami"]).status.success());
    let v = s.json("老金", &["whoami"]);
    assert_eq!(v["data"]["agent"]["name"], "老金");
}

#[test]
fn team_agent_id_env_var_is_accepted() {
    let s = Sandbox::new("env");
    s.join("老金", "backend");

    let out = Command::new(env!("CARGO_BIN_EXE_team"))
        .args(["--format", "json", "whoami"])
        .current_dir(&s.root)
        .env("LOCALAPPDATA", &s.home)
        .env("XDG_DATA_HOME", &s.home)
        .env("TEAM_AGENT_ID", "老金")
        .env_remove("TEAM_TOKEN")
        .output()
        .unwrap();
    assert!(out.status.success(), "TEAM_AGENT_ID 应该被接受: {}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["agent"]["name"], "老金");
}

#[test]
fn delete_removes_card_and_leaves_a_tombstone() {
    let s = Sandbox::new("delete");
    s.join("老金", "backend");
    let code = s.task("老金", "要被删掉的卡", "backend");
    let id = s.json("老金", &["task", "show", &code])["data"]["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    assert!(!s.anonymous(&["task", "delete", &code]).status.success(), "delete 必须有身份");
    assert!(
        !s.anonymous(&["--agent", "老金", "task", "delete", &code]).status.success(),
        "delete 必须带 --reason"
    );

    let v = s.json("老金", &["task", "delete", &code, "--reason", "created_by 记错人"]);
    assert_eq!(v["data"]["deleted_task"]["code"], code);
    assert_eq!(v["data"]["deleted_task"]["purged_events"], 0);

    // 卡没了
    let out = s.raw(&["--agent", "老金", "--format", "json", "task", "show", &code]);
    assert!(!out.status.success(), "删完还能查到，说明没删掉");

    // 事件还在，墓碑也在
    let tomb = s.db()
        .query_row(
            "SELECT payload FROM events WHERE type = 'TASK_DELETED' AND entity_id = ?1",
            rusqlite::params![id],
            |r| r.get::<_, String>(0),
        )
        .unwrap();
    let payload: Value = serde_json::from_str(&tomb).unwrap();
    assert_eq!(payload["reason"], "created_by 记错人");
    assert_eq!(payload["created_by"], "老金");
    assert_eq!(s.event_count(&id), 2, "默认应保留 TASK_CREATED + TASK_DELETED");

    // 看板上不再出现
    assert!(!s
        .json("老金", &["task", "list"])
        .to_string()
        .contains("要被删掉的卡"));
}

#[test]
fn delete_cascades_dependencies_and_participants() {
    let s = Sandbox::new("delete-cascade");
    s.join("老金", "backend");
    s.join("阿毛", "frontend");
    let up = s.task("老金", "上游", "backend");
    let down = s.task("老金", "下游", "backend");
    s.json("老金", &["task", "depend", &down, &up, "--type", "soft"]);
    s.json("阿毛", &["task", "join", &down, "--role", "review"]);

    let down_id = s.json("老金", &["task", "show", &down])["data"]["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    s.json("老金", &["task", "delete", &up, "--reason", "上游作废"]);

    let conn = s.db();
    let deps: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM task_dependencies WHERE task_id = ?1 OR depends_on = ?1",
            rusqlite::params![s.json("老金", &["task", "show", &down])["data"]["task"]["id"]
                .as_str()
                .unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(deps, 0, "依赖边应该跟着上游一起没了");

    s.json("老金", &["task", "delete", &down, "--reason", "下游也作废"]);
    let parts: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM task_participants WHERE task_id = ?1",
            rusqlite::params![down_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(parts, 0, "参与者应该跟着卡一起删掉");
}

#[test]
fn purge_events_clears_history_and_restores_trigger() {
    let s = Sandbox::new("delete-purge");
    s.join("老金", "backend");
    let code = s.task("老金", "脏卡", "backend");
    let id = s.json("老金", &["task", "show", &code])["data"]["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(s.event_count(&id) >= 1);

    let v = s.json(
        "老金",
        &["task", "delete", &code, "--reason", "整条重来", "--purge-events"],
    );
    assert_eq!(v["data"]["deleted_task"]["purged_events"], 1);

    // 只剩墓碑
    assert_eq!(s.event_count(&id), 1);
    let types: String = s
        .db()
        .query_row(
            "SELECT type FROM events WHERE entity_id = ?1",
            rusqlite::params![id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(types, "TASK_DELETED");

    // 触发器必须复原，否则 append-only 就形同虚设
    let blocked = s
        .db()
        .execute("DELETE FROM events WHERE entity_id = ?1", rusqlite::params![id])
        .is_err();
    assert!(blocked, "purge 之后 events_no_delete 触发器没有恢复");
}

#[test]
fn delete_requires_creator_or_reviewer_role() {
    let s = Sandbox::new("delete-perm");
    s.join("老金", "backend");
    s.join("阿毛", "frontend");
    let code = s.task("老金", "老金的卡", "backend");

    let out = s.raw(&["--agent", "阿毛", "--format", "json", "task", "delete", &code, "--reason", "我想删"]);
    assert!(!out.status.success(), "非创建者不该能删");
    let err: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
    assert_eq!(err["error"]["code"], "PERMISSION_DENIED");
}