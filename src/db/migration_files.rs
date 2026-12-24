//! The names of new migrations: `lynrs make:migration`, `lynrs make:crud` and Studio all name them here.

use std::path::Path;

use crate::dates::{civil_from_days, days_from_civil};

/// `2026_12_24_231527`, in UTC: later than every name that is there, so that they run in the order in which they were made.
pub(crate) fn stamp(names: impl IntoIterator<Item = String>, now: u64) -> String {
    let newest = names.into_iter().filter_map(|n| seconds_of(&n)).max();
    let at = newest.map_or(now, |n| now.max(n + 1));
    let (year, month, day) = civil_from_days((at / 86400) as i64);
    let of_day = at % 86400;
    format!("{:04}_{:02}_{:02}_{:02}{:02}{:02}", year, month, day, of_day / 3600, of_day / 60 % 60, of_day % 60)
}

/// The stamp of a new migration in this folder.
pub(crate) fn next(folder: &Path) -> String {
    let names = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    stamp(names, crate::http::middleware::now_unix())
}

/// When a migration was made, by its name.
fn seconds_of(name: &str) -> Option<u64> {
    let stamp = name.get(..17).filter(|_| name[17..].starts_with(['_', '.']))?;
    let number = |from: usize, to: usize| stamp[from..to].bytes().all(|b| b.is_ascii_digit()).then(|| stamp[from..to].parse::<u32>().ok()).flatten();
    if [4, 7, 10].iter().any(|i| stamp.as_bytes()[*i] != b'_') {
        return None;
    }
    let (month, day) = (number(5, 7).filter(|m| (1..=12).contains(m))?, number(8, 10).filter(|d| (1..=31).contains(d))?);
    let days = u64::try_from(days_from_civil(number(0, 4)? as i32, month, day)).ok()?;
    Some(days * 86400 + u64::from(number(11, 13)?) * 3600 + u64::from(number(13, 15)?) * 60 + u64::from(number(15, 17)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_name_comes_after_all_that_are_there() {
        let now = 1_798_154_127; // 2026-12-24 23:15:27
        let of = |names: &[&str]| stamp(names.iter().map(|n| n.to_string()), now);
        assert_eq!(of(&[]), "2026_12_24_231527");
        assert_eq!(of(&["001_create_users.sql", "1797537598_orders.sql", "20260101_000000_teas.sql", ".gitkeep", "größe größe größe.sql", "2026_13_24_231527_no.sql", "2026_12_24_2315x7_no.sql"]), "2026_12_24_231527");
        assert_eq!(of(&["2026_12_24_231526_teas.sql"]), "2026_12_24_231527");
        assert_eq!(of(&["2026_12_24_231527_teas.sql", "2026_01_01_000000_cups.sql"]), "2026_12_24_231528");
        assert_eq!(of(&["2027_12_31_235959_later.sql"]), "2028_01_01_000000");
        assert!(["001_a.sql", "1797537598_a.sql", "20260101_000000_a.sql"].iter().all(|old| *old < of(&[]).as_str()));
    }
}
