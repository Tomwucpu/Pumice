//! 侧栏文件库卡片的相对时间本地化格式化。

use std::time::{SystemTime, UNIX_EPOCH};

/// 将文件时间戳格式化为自然中文相对时间（如「刚刚」「5 分钟前」「昨天」「12/01」）。
/// 超过 7 天后按 Unix UTC 时间戳换算公历日期展示。
pub fn format_relative_time(time: SystemTime, now: SystemTime) -> String {
    let Ok(delta) = now.duration_since(time) else {
        return "刚刚".to_owned();
    };
    let secs = delta.as_secs();
    if secs < 60 {
        return "刚刚".to_owned();
    }
    if secs < 3600 {
        return format!("{} 分钟前", secs / 60);
    }
    if secs < 86_400 {
        return format!("{} 小时前", secs / 3600);
    }
    if secs < 172_800 {
        return "昨天".to_owned();
    }
    if secs < 7 * 86_400 {
        return format!("{} 天前", secs / 86_400);
    }
    let (y, m, d) = utc_date_from_system_time(time);
    let (ny, _, _) = utc_date_from_system_time(now);
    if y == ny {
        format!("{m:02}/{d:02}")
    } else {
        format!("{y}/{m:02}/{d:02}")
    }
}

fn utc_date_from_system_time(time: SystemTime) -> (i64, u32, u32) {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let days = secs.div_euclid(86_400);
    civil_from_days(days)
}

/// Howard Hinnant 公历日期转换算法（自 1970-01-01 起的天数 -> `(年, 月, 日)`）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn relative_time_formats_chinese_buckets() {
        let now = UNIX_EPOCH + Duration::from_secs(1_760_000_000);
        assert_eq!(format_relative_time(now - Duration::from_secs(15), now), "刚刚");
        assert_eq!(
            format_relative_time(now - Duration::from_secs(5 * 60), now),
            "5 分钟前"
        );
        assert_eq!(
            format_relative_time(now - Duration::from_secs(3 * 3600), now),
            "3 小时前"
        );
        assert_eq!(
            format_relative_time(now - Duration::from_secs(30 * 3600), now),
            "昨天"
        );
        assert_eq!(
            format_relative_time(now - Duration::from_secs(4 * 86_400), now),
            "4 天前"
        );
    }

    #[test]
    fn old_timestamps_format_calendar_dates() {
        // 1_760_000_000 对应 UTC 2025/10/09。
        let now = UNIX_EPOCH + Duration::from_secs(1_760_000_000);
        // 超过一年前的日期带年份，同年内只显示月/日。
        let older_year = now - Duration::from_secs(400 * 86_400);
        assert_eq!(format_relative_time(older_year, now), "2024/09/04");

        let same_year = now - Duration::from_secs(20 * 86_400);
        assert_eq!(format_relative_time(same_year, now), "09/19");

        // 闰年闰日（2024-02-29 00:00:00 UTC = 1_709_164_800）校验 civil_from_days 闰年边界。
        let leap_day = UNIX_EPOCH + Duration::from_secs(1_709_164_800);
        assert_eq!(format_relative_time(leap_day, now), "2024/02/29");
    }
}
