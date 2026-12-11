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
    format!("team4-{tag}-{nanos}")
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(unique(tag));
        let root = base.join("project");
        let home = base.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let sandbox = Self { root, home };
        let out = sandbox.raw(&["init", "--name", "sandbox"]);
        assert!(out.status.success(), "init 失败: {}", stderr(&out));
        sandbox
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_team"));
        c.current_dir(&self.root)
            .env("LOCALAPPDATA", &self.home)
            .env("XDG_DATA_HOME", &self.home)
            .env_remove("TEAM_AGENT_ID")
            .env_remove("TEAM_TOKEN");
        c
    }

    fn raw(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().expect("team 运行失败")
    }

    fn json(&self, agent: &str, args: &[&str]) -> Value {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        serde_json::from_slice(&out.stdout).expect("stdout 不是合法 JSON")
    }

    fn fail(&self, agent: &str, args: &[&str]) -> (Option<i32>, Value) {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        let err: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
        (out.status.code(), err)
    }

    fn join(&self, name: &str, role: &str) {
        let out = self.raw(&["join", "--name", name, "--role", role]);
        assert!(out.status.success(), "join {name} 失败: {}", stderr(&out));
    }

    fn task(&self, agent: &str, title: &str, role: &str) -> String {
        let v = self.json(agent, &["task", "create", title, "--role", role]);
        at(&v, &["data", "task", "code"]).as_str().unwrap().to_string()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

fn at<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
    let mut cur = v;
    for key in path {
        cur = &cur[*key];
    }
    cur
}

// ---------------------------------------------------------------- 依赖

#[test]
fn hard_dependency_hides_task_from_available_until_done() {
    let s = Sandbox::new("dep");
    s.join("human", "human");
    s.join("backend", "backend");

    let a = s.task("human", "先做数据层", "backend");
    let b = s.task("human", "再做接口层", "backend");

    let v = s.json("human", &["task", "depend", &b, &a, "--type", "hard"]);
    assert_eq!(at(&v, &["data", "dependency", "depends_on_code"]).as_str().unwrap(), a);

    // 上游没做完，下游不算可认领
    let available = s.json("backend", &["task", "available"]);
    let codes: Vec<&str> = at(&available, &["data", "tasks"])
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, vec![a.as_str()], "只该剩下上游任务");

    // 做完上游，下游自动放出来
    s.json("backend", &["task", "claim", &a]);
    s.json("backend", &["task", "start", &a]);
    s.json("backend", &["task", "submit", &a]);
    s.json("human", &["task", "complete", &a]);

    let available = s.json("backend", &["task", "available"]);
    let codes: Vec<&str> = at(&available, &["data", "tasks"])
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&b.as_str()), "下游应可认领: {codes:?}");

    // 解除依赖
    s.json("human", &["task", "undepend", &b, &a]);
    let deps = s.json("human", &["task", "deps", &b]);
    assert_eq!(at(&deps, &["data", "dependencies"]).as_array().unwrap().len(), 0);
}

#[test]
fn dependency_cycle_is_rejected() {
    let s = Sandbox::new("cycle");
    s.join("human", "human");
    let a = s.task("human", "A", "backend");
    let b = s.task("human", "B", "backend");
    let c = s.task("human", "C", "backend");

    s.json("human", &["task", "depend", &b, &a]);
    s.json("human", &["task", "depend", &c, &b]);

    let (exit, err) = s.fail("human", &["task", "depend", &a, &c]);
    assert_eq!(exit, Some(1));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "DEPENDENCY_CYCLE");
    assert!(
        at(&err, &["error", "message"]).as_str().unwrap().contains("→"),
        "应给出闭环链路"
    );

    let (exit, err) = s.fail("human", &["task", "depend", &a, &a]);
    assert_eq!(exit, Some(2));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "USAGE_ERROR");
}

// ---------------------------------------------------------------- 决策

#[test]
fn decisions_propose_accept_and_supersede() {
    let s = Sandbox::new("dec");
    s.join("human", "human");
    s.join("backend", "backend");

    let v = s.json(
        "backend",
        &["decision", "propose", "统一用 JWT", "--scope", "backend", "--body", "access + refresh"],
    );
    assert_eq!(at(&v, &["data", "decision", "code"]).as_str().unwrap(), "DEC-001");
    assert_eq!(at(&v, &["data", "decision", "status"]).as_str().unwrap(), "proposed");

    // Agent 不能自己定案
    let (exit, err) = s.fail("backend", &["decision", "accept", "DEC-001"]);
    assert_eq!(exit, Some(1));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "PERMISSION_DENIED");

    let accepted = s.json("human", &["decision", "accept", "DEC-001"]);
    assert_eq!(at(&accepted, &["data", "decision", "status"]).as_str().unwrap(), "accepted");

    // 新版本取代旧版本
    let v2 = s.json(
        "backend",
        &["decision", "propose", "改用 PASETO", "--scope", "backend", "--supersedes", "DEC-001"],
    );
    assert_eq!(at(&v2, &["data", "decision", "version"]).as_i64().unwrap(), 2);
    s.json("human", &["decision", "accept", "DEC-002"]);

    let list = s.json("human", &["decision", "list"]);
    let items = at(&list, &["data", "decisions"]).as_array().unwrap();
    assert_eq!(items.len(), 2);
    let old = items.iter().find(|d| d["code"] == "DEC-001").unwrap();
    assert_eq!(old["status"].as_str().unwrap(), "superseded");

    let only = s.json("human", &["decision", "list", "--status", "superseded"]);
    assert_eq!(at(&only, &["data", "decisions"]).as_array().unwrap().len(), 1);

    let (_, err) = s.fail("human", &["decision", "list", "--status", "乱写"]);
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "USAGE_ERROR");
}

// ---------------------------------------------------------------- 收件箱 / 下一步

#[test]
fn inbox_collects_my_work() {
    let s = Sandbox::new("inbox");
    s.join("human", "human");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let mine = s.task("human", "实现登录 API", "backend");
    s.json("backend", &["task", "claim", &mine]);
    s.json("backend", &["task", "start", &mine]);

    s.json(
        "frontend",
        &["msg", "send", "--to", "backend", "--type", "question", "--subject", "字段格式", "--body", "snake_case 还是 camelCase"],
    );

    let v = s.json("backend", &["inbox"]);
    assert_eq!(at(&v, &["data", "tasks"]).as_array().unwrap().len(), 1);
    assert_eq!(at(&v, &["data", "messages"]).as_array().unwrap().len(), 1);
    assert!(
        !at(&v, &["data", "notifications"]).as_array().unwrap().is_empty(),
        "应至少有一条待处理通知"
    );

    // 别人的收件箱里不该出现这条消息
    let other = s.json("human", &["inbox"]);
    assert_eq!(at(&other, &["data", "messages"]).as_array().unwrap().len(), 0);
}

#[test]
fn next_puts_work_before_pickups() {
    let s = Sandbox::new("next");
    s.join("human", "human");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let running = s.task("human", "在跑的任务", "backend");
    s.json("backend", &["task", "claim", &running]);
    s.json("backend", &["task", "start", &running]);

    let free = s.task("human", "空闲可认领", "backend");
    s.task("human", "别人的任务", "frontend");

    s.json(
        "frontend",
        &["msg", "send", "--to", "backend", "--type", "request", "--subject", "要接口文档", "--body", "麻烦给一份"],
    );

    let v = s.json("backend", &["next"]);
    let items = at(&v, &["data", "suggestions"]).as_array().unwrap();
    assert!(items.len() >= 3, "{items:?}");
    assert_eq!(items[0]["kind_of"].as_str().unwrap(), "continue");
    assert!(items.iter().any(|i| i["kind_of"] == "pick" && i["label"].as_str().unwrap().contains(&free)));
    assert!(items.iter().any(|i| i["kind_of"] == "reply"));
    assert!(
        !items.iter().any(|i| i["detail"].as_str().unwrap_or("").contains("别人的任务")),
        "不该推荐别人的任务"
    );
}

// ---------------------------------------------------------------- 上下文预算

#[test]
fn context_respects_budget_and_reports_drops() {
    let s = Sandbox::new("ctx");
    s.join("human", "human");
    s.join("backend", "backend");

    let code = s.task("human", "实现登录 API", "backend");
    let long_desc = "说明".repeat(300);
    let v = s.json(
        "human",
        &["task", "list"],
    );
    assert!(at(&v, &["data", "tasks"]).as_array().unwrap().len() == 1);

    // 加一条相关消息撑大上下文
    s.json(
        "human",
        &["msg", "send", "--to", "backend", "--type", "request", "--task", &code, "--subject", "细节", "--body", &long_desc],
    );

    let full = s.json("backend", &["context", "--task", &code]);
    let full_used = at(&full, &["data", "budget", "used"]).as_u64().unwrap();
    assert!(full_used > 100, "上下文太短: {full_used}");
    assert!(!at(&full, &["data", "budget", "truncated"]).as_bool().unwrap());

    let tight = s.json("backend", &["context", "--task", &code, "--budget", "120"]);
    let budget = at(&tight, &["data", "budget"]);
    assert!(budget["truncated"].as_bool().unwrap(), "应标记截断");
    assert!(
        !budget["dropped"].as_array().unwrap().is_empty(),
        "应给出被丢的段落名单"
    );
    // 任务描述与验收标准不可裁剪
    let body = at(&tight, &["data", "context"]).as_str().unwrap();
    assert!(body.contains("实现登录 API"), "核心段落被裁掉了");
}

// ---------------------------------------------------------------- 身份

#[test]
fn team_token_identifies_agent_without_name() {
    let s = Sandbox::new("token");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let project_id = at(&s.json("backend", &["whoami"]), &["data", "project", "id"])
        .as_str()
        .unwrap()
        .to_string();
    let token_path = s.home
        .join("agent-team")
        .join("credentials")
        .join(&project_id)
        .join("frontend.token");
    let token = std::fs::read_to_string(&token_path).unwrap();
    let token = token.trim().to_string();

    // 只给 token，不给 --agent、不给默认身份干扰
    let out = s
        .cmd()
        .args(["--format", "json", "whoami"])
        .env("TEAM_TOKEN", &token)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(at(&v, &["data", "agent", "name"]).as_str().unwrap(), "frontend");

    // 假 token 直接拒绝
    let out = s
        .cmd()
        .args(["--format", "json", "whoami"])
        .env("TEAM_TOKEN", "deadbeef".repeat(8))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "AUTH_FAILED");
}

#[test]
fn schema_is_at_latest_and_migrations_are_idempotent() {
    let s = Sandbox::new("schema");
    s.join("backend", "backend");
    let v = s.json("backend", &["schema"]);
    let latest = at(&v, &["data", "schema_version"]).as_u64().unwrap();
    assert!(latest >= 3, "至少应到 v3（参与者表），实际 v{latest}");

    let out = s.raw(&["init"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let v = s.json("backend", &["schema"]);
    assert_eq!(at(&v, &["data", "schema_version"]).as_u64().unwrap(), latest);
}