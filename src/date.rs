//! Dates as helia's entries write them (`YYYY-MM-DD`). Today's date is the local time
//! zone's, through `edom_api::time::local_date` (spec R99).

/// Whether `text` is a valid Gregorian date `YYYY-MM-DD` (spec R58): month 01 to 12, the
/// day within the month, February 29 only in a leap year.
pub(crate) fn valid_date(text: &str) -> bool {
    let b = text.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        let part = &text[range];
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let (Some(year), Some(month), Some(day)) = (number(0..4), number(5..7), number(8..10)) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/helia#R58
    #[test]
    fn only_real_dates_are_dates() {
        for good in [
            "2026-11-21",
            "2000-02-29",
            "2024-02-29",
            "1999-12-31",
            "2026-01-01",
        ] {
            assert!(valid_date(good), "{good}");
        }
        for bad in [
            "",
            "2026-1-21",
            "2026-13-01",
            "2026-00-10",
            "2026-02-29",
            "1900-02-29",
            "2026-04-31",
            "2026-11-00",
            "tomorrow",
            "2026/11/21",
            "+026-11-21",
            "2026-11-21 ",
            "２026-11-21",
        ] {
            assert!(!valid_date(bad), "{bad}");
        }
    }
}
