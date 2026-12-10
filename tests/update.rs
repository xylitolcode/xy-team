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