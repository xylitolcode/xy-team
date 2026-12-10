use std::time::{SystemTime, UNIX_EPOCH};

/// 当前 UTC Unix 秒
pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 把绝对路径转成相对项目根的、正斜杠分隔的展示串
pub fn display_relative(root: &std::path::Path, path: &std::path::Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

/// 时间戳转“多久以前”，给终端列表用
pub fn ago(ts: i64) -> String {
    let delta = now_ts() - ts;
    if delta < 0 {
        return "刚刚".to_string();
    }
    match delta {
        0..=59 => format!("{delta}s 前"),
        60..=3599 => format!("{}m 前", delta / 60),
        3600..=86399 => format!("{}h 前", delta / 3600),
        _ => format!("{}d 前", delta / 86400),
    }
}