//! RFC 3339 UTC 时间格式化（纯函数，不依赖 chrono）。

/// 由「1970-01-01 起的天数」反推公历日期（Howard Hinnant 算法）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Unix 秒 -> `YYYY-MM-DDTHH:MM:SSZ`。
pub fn unix_secs_to_rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// Unix 毫秒 -> RFC 3339 UTC（有非零毫秒时保留毫秒精度）。
pub fn unix_millis_to_rfc3339(ms: u64) -> String {
    let base = unix_secs_to_rfc3339(ms / 1000);
    let rem = ms % 1000;
    if rem == 0 {
        base
    } else {
        format!("{}.{rem:03}Z", base.trim_end_matches('Z'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_and_known_dates() {
        assert_eq!(unix_secs_to_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(unix_secs_to_rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(unix_secs_to_rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(unix_secs_to_rfc3339(1_790_910_245), "2026-10-02T03:04:05Z");
        assert_eq!(unix_secs_to_rfc3339(1_767_225_600), "2026-01-01T00:00:00Z");
        assert_eq!(unix_millis_to_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            unix_millis_to_rfc3339(1_790_910_245_123),
            "2026-10-02T03:04:05.123Z"
        );
    }

    #[test]
    fn leap_day_and_year_boundary() {
        // 2024-03-01 00:00:00 UTC = 1709251200
        assert_eq!(unix_secs_to_rfc3339(1_709_251_200), "2024-03-01T00:00:00Z");
        assert_eq!(unix_secs_to_rfc3339(1_709_164_800), "2024-02-29T00:00:00Z");
    }
}
