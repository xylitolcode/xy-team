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

/// 时间跨度的人话：`12m` / `3h` / `2d`。只给数字加单位，不带方向。
pub fn span(secs: i64) -> String {
    match secs {
        ..=59 => format!("{}s", secs.max(0)),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

/// 距某个未来时刻还有多久：`还剩 12m` / `已过期 3m`。
/// 租约展示用——到期时间不翻译成人话，Agent 就得自己做减法。
pub fn left(ts: i64) -> String {
    let delta = ts - now_ts();
    if delta <= 0 {
        format!("已过期 {}", span(-delta))
    } else {
        format!("还剩 {}", span(delta))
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

/// civil_from_days 的反函数：Howard Hinnant 的 days_from_civil
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 日期输入：`2026-12-31` 或 Unix 秒。统一折算成 UTC 当天 00:00 的秒
pub fn parse_date(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    if let Ok(secs) = trimmed.parse::<i64>() {
        return Some(secs);
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    let year: i64 = parts[0].parse().ok()?;
    let month: u32 = parts[1].parse().ok()?;
    let day: u32 = parts[2].parse().ok()?;
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400)
}

#[cfg(test)]
mod tests {
    #[test]
    fn date_round_trips_through_civil_conversion() {
        assert_eq!(super::parse_date("1970-01-01"), Some(0));
        let ts = super::parse_date("2026-12-11").unwrap();
        assert_eq!(super::fmt_utc(ts), "2026-12-11 00:00 UTC");
        assert_eq!(super::parse_date(&ts.to_string()), Some(ts));
        assert_eq!(super::parse_date("2026-13-01"), None);
        assert_eq!(super::parse_date("不是日期"), None);
    }
}