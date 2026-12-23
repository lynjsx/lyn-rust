//! Days and times without a library: a day is its number since 1970-01-01, or its text `2026-12-18`; a time is seconds
//! since 1970, in UTC.

use std::time::{SystemTime, UNIX_EPOCH};

/// The seconds since 1970.
pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(1_760_000_000)
}

/// Converts Unix day number (days since 1970-01-01) to `(year, month 1..12, day 1..31)`.
pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if m <= 2 { y + 1 } else { y };
    (yr as i32, m as u32, d as u32)
}

/// Converts `(year, month 1..12, day 1..31)` to Unix day number.
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

pub fn today_days() -> i64 {
    now_ts().div_euclid(86_400)
}

pub fn format_days_ymd(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02}", y, m, d)
}

pub fn parse_ymd_days(ymd: &str) -> Option<i64> {
    let mut parts = ymd.trim().split('-');
    let y: i32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

pub fn today_ymd() -> String {
    format_days_ymd(today_days())
}

pub fn add_days_ymd(ymd: &str, delta: i64) -> String {
    let base = parse_ymd_days(ymd).unwrap_or_else(today_days);
    format_days_ymd(base + delta)
}

/// Day of week: 0 = Monday .. 6 = Sunday.
pub fn weekday_mon0(days: i64) -> usize {
    // 1970-01-01 was Thursday (index 3 when Mon=0)
    (days + 3).rem_euclid(7) as usize
}

pub fn monday_of_ymd(ymd: Option<&str>) -> String {
    let d = ymd.and_then(parse_ymd_days).unwrap_or_else(today_days);
    let dow = weekday_mon0(d) as i64;
    format_days_ymd(d - dow)
}

pub fn month_short(m: u32) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "Jan",
    }
}

pub fn dow_short(mon0: usize) -> &'static str {
    match mon0 {
        0 => "Mon",
        1 => "Tue",
        2 => "Wed",
        3 => "Thu",
        4 => "Fri",
        5 => "Sat",
        _ => "Sun",
    }
}

pub fn format_week_label(monday_ymd: &str) -> String {
    let d0 = parse_ymd_days(monday_ymd).unwrap_or_else(today_days);
    let d6 = d0 + 6;
    let (y0, m0, day0) = civil_from_days(d0);
    let (y6, m6, day6) = civil_from_days(d6);
    if m0 == m6 && y0 == y6 {
        format!("{} {} – {}, {}", month_short(m0), day0, day6, y0)
    } else {
        format!("{} {} – {} {}, {}", month_short(m0), day0, month_short(m6), day6, y6)
    }
}

pub fn format_ts_short(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (_, m, d) = civil_from_days(days);
    let hh = secs / 3600;
    let mm = (secs % 3600) / 60;
    format!("{} {:02}, {:02}:{:02}", month_short(m), d, hh, mm)
}

pub fn format_ts_iso(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = secs / 3600;
    let mm = (secs % 3600) / 60;
    let ss = secs % 60;
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, hh, mm, ss)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_their_texts() {
        for (text, day) in [("1970-01-01", 0), ("1969-12-31", -1), ("2000-02-29", 11_016), ("2026-12-18", 20_805)] {
            assert_eq!((parse_ymd_days(text), format_days_ymd(day)), (Some(day), text.to_string()));
        }
        assert_eq!(add_days_ymd("2024-02-28", 2), "2024-03-01");
        assert_eq!(monday_of_ymd(Some("2026-12-18")), "2026-12-14");
        assert_eq!(format_ts_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(parse_ymd_days("2026-13-01"), None);
    }

    #[test]
    fn weeks_and_times_as_people_read_them() {
        for (monday, label) in [("2026-12-14", "Dec 14 – 20, 2026"), ("2026-11-30", "Nov 30 – Dec 6, 2026"), ("2026-12-28", "Dec 28 – Jan 3, 2027"), ("2024-02-26", "Feb 26 – Mar 3, 2024")] {
            assert_eq!(format_week_label(monday), label);
        }
        let months: Vec<String> = (1..=12).map(|m| format_ts_short(days_from_civil(2026, m, 5) * 86_400 + 9 * 3600 + 7 * 60)).collect();
        assert_eq!(months.join("; "), "Jan 05, 09:07; Feb 05, 09:07; Mar 05, 09:07; Apr 05, 09:07; May 05, 09:07; Jun 05, 09:07; Jul 05, 09:07; Aug 05, 09:07; Sep 05, 09:07; Oct 05, 09:07; Nov 05, 09:07; Dec 05, 09:07");
        assert_eq!((format_ts_short(-1), format_ts_iso(-1)), ("Dec 31, 23:59".into(), "1969-12-31T23:59:59Z".into()));
        let days: Vec<&str> = (0..7).map(|d| dow_short(weekday_mon0(parse_ymd_days("2026-12-14").unwrap() + d))).collect();
        assert_eq!(days, ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]);
        assert_eq!((monday_of_ymd(None), add_days_ymd("no day", 0)), (monday_of_ymd(Some(&today_ymd())), today_ymd()));
    }
}
