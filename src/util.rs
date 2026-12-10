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

/// 终端显示宽度：CJK / emoji 占两格，ASCII 占一格
pub fn display_width(text: &str) -> usize {
    text.chars()
        .map(|c| if c.is_ascii() { 1 } else { 2 })
        .sum()
}

/// 按显示宽度左侧补空格，中英混排才能对齐
pub fn pad_to(text: &str, width: usize) -> String {
    let current = display_width(text);
    if current >= width {
        return text.to_string();
    }
    format!("{text}{}", " ".repeat(width - current))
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

/// Unix 秒 → `2026-12-10 12:03 UTC`。不引时区库，生成的文档统一标 UTC。
pub fn fmt_utc(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60
    )
}

/// Howard Hinnant 的 civil_from_days
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as i64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}