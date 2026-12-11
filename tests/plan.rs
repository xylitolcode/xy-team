use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

/// 每个用例一个独立沙盒：独立项目目录 + 独立凭证根，互不串味
struct Sandbox {
    root: PathBuf,
    home: PathBuf,
}

fn unique(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("team-plan-{tag}-{nanos}")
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

    fn ok(&self, agent: &str, args: &[&str]) -> Value {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        serde_json::from_slice(&out.stdout).expect("stdout 不是合法 JSON")
    }

    /// 期望失败，返回错误码
    fn err(&self, agent: &str, args: &[&str]) -> String {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(!out.status.success(), "命令 {args:?} 本该失败却成功了: {}", stdout(&out));
        let v: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
        v["error"]["code"].as_str().unwrap_or("<none>").to_string()
    }

    fn join(&self, name: &str, role: &str) {
        assert!(
            self.raw(&["join", "--name", name, "--role", role]).status.success(),
            "join {name} 失败"
        );
    }

    fn task(&self, agent: &str, title: &str, extra: &[&str]) -> String {
        let mut args = vec!["task", "create", title];
        args.extend_from_slice(extra);
        self.ok(agent, &args)["data"]["task"]["code"].as_str().unwrap().to_string()
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn join_works_without_a_prior_identity_even_with_request_id() {
    let s = Sandbox::new("join");

    // 带 --request-id 的 join 曾经要求先有身份：幂等层在派发前先认证，
    // 于是"先有身份才能建身份"。现在必须能跑通。
    let out = s.raw(&[
        "--format", "json", "join", "--name", "老金", "--role", "backend", "--request-id", "j-1",
    ]);
    assert!(out.status.success(), "join 不该要求身份: {}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["agent"]["name"], "老金");

    // 同一个 request-id 重放：命中幂等，不重复建身份
    let out = s.raw(&[
        "--format", "json", "join", "--name", "老金", "--role", "backend", "--request-id", "j-1",
    ]);
    assert!(out.status.success(), "replay 失败: {}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["replayed"], true);

    // join 之后仍然是"没有默认身份"：whoami 依然要显式指定
    assert!(!s.raw(&["whoami"]).status.success());
}

#[test]
fn access_lists_identity_matrix() {
    let s = Sandbox::new("access");
    let out = s.raw(&["--format", "json", "access"]);
    assert!(out.status.success(), "access 失败: {}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = v["data"]["commands"].as_array().unwrap();
    let find = |name: &str| {
        rows.iter()
            .find(|row| row["command"] == name)
            .map(|row| row["identity"].as_str().unwrap().to_string())
            .unwrap_or_else(|| panic!("矩阵里没有 {name}"))
    };
    assert_eq!(find("team join"), "not-needed");
    assert_eq!(find("team init"), "not-needed");
    assert_eq!(find("team pit.list"), "optional");
    assert_eq!(find("team pit.add"), "required");
    assert_eq!(find("team task.create"), "required");
    assert_eq!(find("team task.list"), "optional");
}

#[test]
fn milestone_lock_stops_new_tasks_and_subtasks() {
    let s = Sandbox::new("milestone");
    s.join("老金", "backend");

    let ms = s.ok("老金", &["milestone", "create", "支付对账", "--due", "2026-12-31"]);
    let code = ms["data"]["milestone"]["code"].as_str().unwrap().to_string();

    let parent = s.task("老金", "对账卡", &["--milestone", &code]);
    assert_eq!(s.ok("老金", &["task", "show", &parent])["data"]["task"]["milestone_code"], code);

    // 子任务继承父任务的里程碑
    let child = s.task("老金", "补迁移脚本", &["--parent", &parent]);
    assert_eq!(
        s.ok("老金", &["task", "show", &child])["data"]["task"]["milestone_code"],
        code
    );

    s.ok("老金", &["milestone", "lock", &code, "--reason", "范围冻结"]);

    // 锁了以后：同一个里程碑下建新卡、给已有任务挂子任务都必须被挡
    assert_eq!(
        s.err("老金", &["task", "create", "再拆一张", "--milestone", &code]),
        "MILESTONE_LOCKED"
    );
    assert_eq!(
        s.err("老金", &["task", "create", "偷偷挂", "--parent", &parent]),
        "MILESTONE_LOCKED"
    );

    // 撤销锁定后恢复正常
    s.ok("老金", &["milestone", "unlock", &code]);
    s.task("老金", "解锁后可以建", &["--milestone", &code]);
}

#[test]
fn parent_cannot_complete_while_subtasks_are_open() {
    let s = Sandbox::new("subtask");
    s.join("老金", "backend");

    let parent = s.task("老金", "总账改造", &["--review", "self"]);
    let child = s.task("老金", "补脚本", &["--parent", &parent]);

    s.ok("老金", &["task", "claim", &parent]);
    s.ok("老金", &["task", "start", &parent]);
    s.ok("老金", &["task", "submit", &parent]);
    assert_eq!(s.err("老金", &["task", "complete", &parent]), "TASK_STATE_INVALID");

    // 子树能看出还差一个
    let tree = s.ok("老金", &["task", "tree", &parent]);
    assert_eq!(tree["data"]["subtasks"], 1);
    assert_eq!(tree["data"]["open_subtasks"], 1);

    // 子任务收尾后父任务才能收
    s.ok("老金", &["task", "claim", &child]);
    s.ok("老金", &["task", "start", &child]);
    s.ok("老金", &["task", "submit", &child]);
    s.ok("老金", &["task", "complete", &child]);
    let done = s.ok("老金", &["task", "complete", &parent]);
    assert_eq!(done["data"]["task"]["status"], "completed");
    assert_eq!(done["data"]["task"]["completed_by_name"], "老金");
}

#[test]
fn self_review_lets_the_worker_close_its_own_task() {
    let s = Sandbox::new("self-review");
    s.join("老金", "backend");
    s.join("阿毛", "frontend");

    // cross（默认）：卡是别人建的，负责人自己不能收尾，会一直卡在"等人来审"
    let cross = s.task("阿毛", "跨人验收的卡", &[]);
    s.ok("老金", &["task", "claim", &cross]);
    s.ok("老金", &["task", "start", &cross]);
    s.ok("老金", &["task", "submit", &cross]);
    assert_eq!(s.err("老金", &["task", "complete", &cross]), "PERMISSION_DENIED");
    // 换个人来验收就通了
    s.ok("阿毛", &["task", "complete", &cross]);

    // self：负责人自己验收，不再需要用户当传话筒
    let own = s.task("老金", "独立任务的卡", &["--review", "self"]);
    s.ok("老金", &["task", "claim", &own]);
    s.ok("老金", &["task", "start", &own]);
    s.ok("老金", &["task", "submit", &own]);
    s.ok("老金", &["task", "review", &own]);
    let done = s.ok("老金", &["task", "complete", &own]);
    assert_eq!(done["data"]["task"]["status"], "completed");

    // auto：提交直接完成
    let auto = s.task("老金", "改一行文案", &["--review", "auto"]);
    s.ok("老金", &["task", "claim", &auto]);
    s.ok("老金", &["task", "start", &auto]);
    let submitted = s.ok("老金", &["task", "submit", &auto]);
    assert_eq!(submitted["data"]["task"]["status"], "completed");

    // 非法取值直接拒
    assert_eq!(
        s.err("老金", &["task", "create", "瞎写", "--review", "maybe"]),
        "USAGE_ERROR"
    );
}

#[test]
fn pits_are_readable_anonymously_but_written_with_an_identity() {
    let s = Sandbox::new("pit");
    s.join("老金", "backend");

    // 写要身份
    let out = s.raw(&["--format", "json", "pit", "add", "没身份也敢记", "--body", "x"]);
    assert!(!out.status.success(), "匿名不该能写坑");
    let v: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
    assert_eq!(v["error"]["code"], "AUTH_FAILED");

    let pit = s.ok("老金", &["pit", "add", "WAL 在共享盘锁不住", "--body", "现象：锁不住。绕法：放本地盘。"]);
    let code = pit["data"]["pit"]["code"].as_str().unwrap().to_string();
    assert_eq!(pit["data"]["pit"]["status"], "open");
    assert_eq!(pit["data"]["pit"]["created_by_name"], "老金");

    // 读不要身份：新来的 Agent 还没 join 就能先看坑
    let out = s.raw(&["--format", "json", "pit", "list"]);
    assert!(out.status.success(), "匿名读坑失败: {}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["pits"][0]["code"], code);

    // 填坑要署名
    let resolved = s.ok("老金", &["pit", "resolve", &code]);
    assert_eq!(resolved["data"]["pit"]["status"], "resolved");
    assert_eq!(resolved["data"]["pit"]["resolved_by_name"], "老金");

    // 收件箱里能看到未填的坑
    s.ok("老金", &["pit", "reopen", &code]);
    let inbox = s.ok("老金", &["inbox"]);
    assert_eq!(inbox["data"]["open_pits"][0]["code"], code);
}

#[test]
fn pit_body_has_a_hard_character_limit() {
    let s = Sandbox::new("pit-limit");
    s.join("老金", "backend");

    let too_long = "坑".repeat(301);
    let out = s.raw(&["--agent", "老金", "--format", "json", "pit", "add", "太长", "--body", &too_long]);
    assert!(!out.status.success(), "超长正文应该被拒");
    let v: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
    assert_eq!(v["error"]["code"], "USAGE_ERROR");
    assert_eq!(v["error"]["details"]["limit"], 300);
    assert!(stderr(&out).contains("砍掉 1 字"), "报错该说清超了多少: {}", stderr(&out));

    // 上限可以在 config.toml 里调（init 生成的配置里已经有 [limits] 段）
    let config = s.root.join(".agent-team").join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("pit_max_chars"), "init 该把上限写进配置: {text}");
    std::fs::write(&config, text.replace("pit_max_chars = 300", "pit_max_chars = 100")).unwrap();

    let out = s.raw(&["--agent", "老金", "--format", "json", "pit", "add", "还是太长", "--body", &"坑".repeat(120)]);
    assert!(!out.status.success(), "收紧上限后应该被拒");
    let v: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
    assert_eq!(v["error"]["details"]["limit"], 100);

    s.ok("老金", &["pit", "add", "刚好八十", "--body", &"坑".repeat(80)]);
}