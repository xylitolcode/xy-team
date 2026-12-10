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
    format!("team-collab-{tag}-{nanos}")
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
        assert!(self.raw(&["join", "--name", name, "--role", role]).status.success());
    }

    fn task(&self, agent: &str, title: &str, role: Option<&str>) -> String {
        let mut args = vec!["task", "create", title];
        if let Some(r) = role {
            args.push("--role");
            args.push(r);
        }
        let v = self.json(agent, &args);
        v["data"]["task"]["code"].as_str().unwrap().to_string()
    }

    fn notify_count(&self, agent: &str) -> i64 {
        let conn = rusqlite::Connection::open(
            self.root.join(".agent-team").join("state").join("team.db"),
        )
        .unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM notifications n JOIN agents a ON a.id = n.recipient WHERE a.name = ?1",
            rusqlite::params![agent],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn tasks_md(&self) -> String {
        std::fs::read_to_string(self.root.join("TASKS.md")).unwrap_or_default()
    }

    fn readme_md(&self) -> String {
        std::fs::read_to_string(self.root.join(".agent-team").join("README.md")).unwrap_or_default()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn participant_joins_and_gets_task_notifications() {
    let s = Sandbox::new("join");
    s.join("human", "human");
    s.join("backend", "backend");
    s.join("qa", "reviewer");

    let code = s.task("human", "实现登录 API", Some("backend"));
    s.json("backend", &["task", "claim", &code]);

    // 后来者加入
    let v = s.json("qa", &["task", "join", &code, "--role", "test"]);
    let participants = v["data"]["task"]["participants"].as_array().unwrap();
    assert_eq!(participants.len(), 1);
    assert_eq!(participants[0]["name"].as_str().unwrap(), "qa");
    assert_eq!(participants[0]["role"].as_str().unwrap(), "test");

    // 负责人推进状态，参与者收到同一条通知
    let before = s.notify_count("qa");
    s.json("backend", &["task", "start", &code]);
    assert!(s.notify_count("qa") > before, "参与者应收到状态变化通知");

    // 参与者看得见，但推不动负责人的状态
    let (_, err) = s.fail("qa", &["task", "submit", &code]);
    assert_eq!(err["error"]["code"].as_str().unwrap(), "PERMISSION_DENIED");

    // inbox 里单列“参与中”
    let inbox = s.json("qa", &["inbox"]);
    let participating = inbox["data"]["participating_tasks"].as_array().unwrap();
    assert_eq!(participating.len(), 1);
    assert_eq!(participating[0]["code"].as_str().unwrap(), code);

    // list --participating 同样能查到
    let listed = s.json("qa", &["task", "list", "--participating"]);
    assert_eq!(listed["data"]["tasks"].as_array().unwrap().len(), 1);
}

#[test]
fn join_rejects_owner_finished_and_duplicates() {
    let s = Sandbox::new("join-rules");
    s.join("human", "human");
    s.join("backend", "backend");
    s.join("qa", "reviewer");

    let code = s.task("human", "跑流程", Some("backend"));
    s.json("backend", &["task", "claim", &code]);

    // 负责人不用再"加入"
    let (_, err) = s.fail("backend", &["task", "join", &code]);
    assert_eq!(err["error"]["code"].as_str().unwrap(), "USAGE_ERROR");

    // 重复加入是幂等的，不报错也不产生第二个参与者
    s.json("qa", &["task", "join", &code]);
    let v = s.json("qa", &["task", "join", &code]);
    assert_eq!(v["data"]["task"]["participants"].as_array().unwrap().len(), 1);

    // 完成之后不能再加入
    s.json("backend", &["task", "start", &code]);
    s.json("backend", &["task", "submit", &code]);
    s.json("human", &["task", "complete", &code]);
    let (_, err) = s.fail("qa", &["task", "join", &code]);
    assert_eq!(err["error"]["code"].as_str().unwrap(), "TASK_STATE_INVALID");
}

#[test]
fn leave_is_self_service_and_owner_can_remove_others() {
    let s = Sandbox::new("leave");
    s.join("human", "human");
    s.join("backend", "backend");
    s.join("qa", "tester");
    s.join("design", "designer");

    let code = s.task("human", "接口联调", Some("backend"));
    s.json("qa", &["task", "join", &code]);
    s.json("design", &["task", "join", &code]);

    // 普通参与者不能踢别人
    let (_, err) = s.fail("qa", &["task", "leave", &code, "--member", "design"]);
    assert_eq!(err["error"]["code"].as_str().unwrap(), "PERMISSION_DENIED");

    // 自己退
    let v = s.json("qa", &["task", "leave", &code]);
    assert_eq!(v["data"]["task"]["participants"].as_array().unwrap().len(), 1);

    // 创建者踢人
    let v = s.json("human", &["task", "leave", &code, "--member", "design"]);
    assert_eq!(v["data"]["task"]["participants"].as_array().unwrap().len(), 0);
}

#[test]
fn alias_and_platform_are_separate_identities() {
    let s = Sandbox::new("identity");
    let out = s.raw(&["join", "--name", "老金", "--platform", "doubao", "--role", "backend"]);
    assert!(out.status.success(), "{}", stderr(&out));

    let who = s.json("老金", &["whoami"]);
    assert_eq!(who["data"]["agent"]["name"].as_str().unwrap(), "老金");
    assert_eq!(who["data"]["agent"]["platform"].as_str().unwrap(), "doubao");

    // 补记/纠正平台不算换人
    let v = s.json("老金", &["join", "--name", "老金", "--platform", "claude-code"]);
    assert_eq!(v["data"]["agent"]["platform"].as_str().unwrap(), "claude-code");

    // 同一个角色可以由不同平台的人分担
    let out = s.raw(&["join", "--name", "小美", "--platform", "claude-code", "--role", "backend"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let agents = s.json("老金", &["agents"]);
    let list = agents["data"]["agents"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    let meimei = list
        .iter()
        .find(|a| a["name"].as_str() == Some("小美"))
        .expect("找不到小美");
    assert_eq!(meimei["platform"].as_str().unwrap(), "claude-code");

    // 平台标识有格式要求
    let (_, err) = s.fail("老金", &["join", "--name", "阿黄", "--platform", "Some Platform"]);
    assert_eq!(err["error"]["code"].as_str().unwrap(), "USAGE_ERROR");
}

#[test]
fn tasks_md_and_agent_readme_are_generated() {
    let s = Sandbox::new("docs");
    s.join("human", "human");
    s.join("backend", "backend");

    let code = s.task("human", "写登录页", Some("backend"));
    s.json("backend", &["task", "claim", &code]);
    s.json("backend", &["task", "start", &code]);

    let board = s.tasks_md();
    assert!(board.contains("任务看板"), "看板标题丢了:\n{board}");
    assert!(board.contains("请勿手改"), "缺少不许手改的提示");
    assert!(board.contains(&code), "看板里没有任务 {code}");
    assert!(board.contains("写登录页"), "看板里没有任务标题");
    assert!(board.contains("🚀 进行中"), "缺少进行中分组");
    assert!(board.contains("team render"), "缺少重算提示");

    let readme = s.readme_md();
    assert!(readme.starts_with("<!-- team-cli-docs"), "README 缺少版本标记");
    assert!(readme.contains("状态机"), "README 应讲状态机");
    assert!(readme.contains("参与者"), "README 应讲参与者");
    assert!(readme.contains("doubao"), "README 应讲平台标识");

    // 手改看板会被下一次写命令覆盖
    std::fs::write(s.root.join("TASKS.md"), "被我手改了").unwrap();
    s.json("human", &["task", "create", "再来一个"]);
    assert!(!s.tasks_md().contains("被我手改了"), "写命令应重写看板");

    // render --check 认得上一次生成的结果
    let check = s.json("human", &["render", "--check"]);
    assert!(check["data"]["up_to_date"].as_bool().unwrap());
}

#[test]
fn render_is_idempotent_for_readme() {
    let s = Sandbox::new("docs-idem");
    s.join("human", "human");
    s.task("human", "随手一条", None);

    let first = s.readme_md();
    assert!(s.raw(&["render"]).status.success());
    assert_eq!(first, s.readme_md(), "README 没有变化时不该重写");
}
