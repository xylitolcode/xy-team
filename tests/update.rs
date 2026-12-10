use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_team")
}

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("team-update-{tag}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .args(args)
        .current_dir(dir)
        .output()
        .expect("team 运行失败")
}

fn check_json(dir: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["--format", "json", "update", "check"];
    args.extend_from_slice(extra);
    let out = run(dir, &args);
    assert!(
        out.status.success(),
        "update check 失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let payload: Value = serde_json::from_slice(&out.stdout).expect("stdout 不是合法 JSON");
    assert_eq!(payload["ok"], true);
    payload["data"].clone()
}

#[test]
fn version_flag_carries_protocol() {
    let out = run(&std::env::temp_dir(), &["--version"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    let version = env!("CARGO_PKG_VERSION");
    assert!(
        text.contains(&format!("{version} (protocol 1)")),
        "版本行应同时带协议版本，实际: {text}"
    );
}

#[test]
fn check_reports_running_copy_first() {
    let dir = tmp_dir("running");
    let data = check_json(&dir, &[]);

    assert_eq!(data["current"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(data["current"]["protocol_version"], "1");

    let copies = data["copies"].as_array().expect("copies 应为数组");
    assert!(!copies.is_empty(), "至少要列出当前运行的副本");
    assert_eq!(copies[0]["state"], "running");
    assert_eq!(copies[0]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(data["update_available"], false);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn check_sees_extra_path_given_by_user() {
    let dir = tmp_dir("extra");
    // 拷一份别的名字的二进制：不是 team，版本认不出来，但必须被列出来
    let other = dir.join("team-copy.exe");
    std::fs::copy(bin(), &other).unwrap();

    let data = check_json(&dir, &["--path", other.to_str().unwrap()]);
    let copies = data["copies"].as_array().unwrap();
    assert!(
        copies.iter().any(|c| c["path"]
            .as_str()
            .unwrap_or("")
            .contains("team-copy.exe")),
        "用户传入的路径应该出现在列表里: {data}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn manifest_declares_newer_version() {
    let dir = tmp_dir("manifest");
    let manifest = dir.join("latest.json");
    let payload = serde_json::json!({
        "version": "9.9.9",
        "notes": "测试用",
        "assets": [{
            "target": "x86_64-pc-windows-msvc",
            "url": "https://example.invalid/team-v9.9.9.zip",
            "sha256": "00",
            "size": 1
        }]
    });
    std::fs::write(&manifest, payload.to_string()).unwrap();

    let data = check_json(&dir, &["--manifest", manifest.to_str().unwrap()]);
    assert_eq!(data["latest"], "9.9.9");
    assert_eq!(data["update_available"], true);
    assert_eq!(data["manifest"]["version"], "9.9.9");
    assert_eq!(
        data["manifest"]["assets"][0]["target"],
        "x86_64-pc-windows-msvc"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn manifest_same_version_means_up_to_date() {
    let dir = tmp_dir("same");
    let manifest = dir.join("latest.json");
    let payload = serde_json::json!({ "version": env!("CARGO_PKG_VERSION"), "assets": [] });
    std::fs::write(&manifest, payload.to_string()).unwrap();

    let data = check_json(&dir, &["--manifest", manifest.to_str().unwrap()]);
    assert_eq!(data["update_available"], false);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn broken_manifest_is_rejected() {
    let dir = tmp_dir("broken");
    let manifest = dir.join("latest.json");
    std::fs::write(&manifest, "{ not json").unwrap();

    let out = run(
        &dir,
        &["--format", "json", "update", "check", "--manifest", manifest.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(1));
    let err: Value = serde_json::from_slice(&out.stderr).expect("stderr 应为 JSON");
    assert_eq!(err["error"]["code"], "CONFIG_INVALID");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn missing_manifest_path_is_io_error() {
    let dir = tmp_dir("missing");
    let out = run(
        &dir,
        &["--format", "json", "update", "check", "--manifest", "nope/latest.json"],
    );
    assert_eq!(out.status.code(), Some(1));
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["code"], "IO_ERROR");

    std::fs::remove_dir_all(&dir).ok();
}
// ---------------------------------------------------------------- apply

fn sha256_of(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).unwrap();
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// 造一个"已安装"的副本，返回它的可执行文件路径
fn staged_install(tag: &str) -> (PathBuf, PathBuf) {
    let dir = tmp_dir(tag);
    let exe = dir.join(if cfg!(windows) { "team.exe" } else { "team" });
    std::fs::copy(bin(), &exe).unwrap();
    (dir, exe)
}

fn write_manifest(dir: &Path, version: &str, url: &str, sha: Option<&str>) -> PathBuf {
    let path = dir.join("latest.json");
    let asset = serde_json::json!({
        "target": TARGET,
        "url": url,
        "sha256": sha,
    });
    let payload = serde_json::json!({ "version": version, "assets": [asset] });
    std::fs::write(&path, payload.to_string()).unwrap();
    path
}

/// 测试里跑的是刚拷出来的副本，替换它不会动到 cargo 的产物
fn run_copy(exe: &Path, args: &[&str]) -> Output {
    Command::new(exe).args(args).output().expect("副本运行失败")
}

static TARGET: &str = if cfg!(all(windows, target_arch = "x86_64")) {
    "x86_64-pc-windows-msvc"
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    "x86_64-unknown-linux-gnu"
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    "x86_64-apple-darwin"
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "aarch64-apple-darwin"
} else {
    "unknown"
};

#[test]
fn apply_says_up_to_date_when_versions_match() {
    let (dir, exe) = staged_install("apply-same");
    let manifest = write_manifest(&dir, env!("CARGO_PKG_VERSION"), bin(), None);

    let out = run_copy(&exe, &["--format", "json", "update", "apply", "--manifest", manifest.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(payload["data"]["updated"], false);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn apply_dry_run_leaves_the_binary_alone() {
    let (dir, exe) = staged_install("apply-dry");
    let before = std::fs::read(&exe).unwrap();
    let manifest = write_manifest(&dir, "9.9.9", bin(), Some(&sha256_of(Path::new(bin()))));

    let out = run_copy(
        &exe,
        &["--format", "json", "update", "apply", "--manifest", manifest.to_str().unwrap(), "--dry-run"],
    );
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(payload["data"]["dry_run"], true);
    assert_eq!(payload["data"]["updated"], false);
    assert_eq!(std::fs::read(&exe).unwrap(), before, "试运行不该碰文件");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn apply_rejects_bad_checksum() {
    let (dir, exe) = staged_install("apply-sha");
    let before = std::fs::read(&exe).unwrap();
    let manifest = write_manifest(
        &dir,
        "9.9.9",
        bin(),
        Some("0000000000000000000000000000000000000000000000000000000000000000"),
    );

    let out = run_copy(&exe, &["--format", "json", "update", "apply", "--manifest", manifest.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["code"], "UPDATE_FAILED");
    assert!(err["error"]["message"].as_str().unwrap().contains("校验和"));
    assert_eq!(std::fs::read(&exe).unwrap(), before, "校验失败不能动原文件");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn apply_missing_target_is_refused() {
    let (dir, exe) = staged_install("apply-target");
    let path = dir.join("latest.json");
    let payload = serde_json::json!({
        "version": "9.9.9",
        "assets": [{ "target": "riscv64-unknown-none", "url": bin() }]
    });
    std::fs::write(&path, payload.to_string()).unwrap();

    let out = run_copy(&exe, &["--format", "json", "update", "apply", "--manifest", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["code"], "UPDATE_FAILED");
    assert!(err["error"]["message"].as_str().unwrap().contains("没有"));

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn apply_swaps_the_running_binary() {
    let (dir, exe) = staged_install("apply-swap");
    let sha = sha256_of(Path::new(bin()));
    let manifest = write_manifest(&dir, "9.9.9", bin(), Some(&sha));

    let out = run_copy(&exe, &["--format", "json", "update", "apply", "--manifest", manifest.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(payload["data"]["updated"], true);
    assert_eq!(payload["data"]["to"], "9.9.9");

    // 换完还能跑，说明文件是完整可执行的
    let check = run_copy(&exe, &["--version"]);
    assert!(check.status.success(), "替换后的二进制跑不起来");

    // Windows 上旧文件运行时删不掉，会留成 .old-<时间戳>，下次 update 再清
    #[cfg(windows)]
    {
        let stale: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".old-"))
            .collect();
        assert!(!stale.is_empty(), "应该留下备份文件");
    }

    std::fs::remove_dir_all(&dir).ok();
}
