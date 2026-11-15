//! The kit's clock: `kit_now`, `kit_stamp`, `log`'s time and the `kit_clock` windows, from an epoch
//! second so tests can pin any moment. America/New_York is computed with the US rule in force
//! since 2007 (daylight time from the second Sunday of March 02:00 to the first Sunday of
//! November 02:00, local), the rule the host's tzdata applies to every date the kit runs on.

/// A UTC civil time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// Days since 1970-01-01 to a proleptic Gregorian date (H. Hinnant's algorithm).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A date to days since 1970-01-01.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// UTC civil time of an epoch second.
pub fn civil(epoch: i64) -> Civil {
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Civil {
        year,
        month,
        day,
        hour: (secs / 3600) as u32,
        minute: (secs % 3600 / 60) as u32,
        second: (secs % 60) as u32,
    }
}

/// `date -u +%Y-%m-%dT%H:%M:%SZ`
pub fn kit_now(epoch: i64) -> String {
    let c = civil(epoch);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        c.year, c.month, c.day, c.hour, c.minute, c.second
    )
}

/// `date -u +%Y%m%dT%H%M%SZ`
pub fn kit_stamp(epoch: i64) -> String {
    let c = civil(epoch);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        c.year, c.month, c.day, c.hour, c.minute, c.second
    )
}

/// `date -u +%H:%M:%SZ` (the `log` prefix and `stamp.sh --check`'s `%TZ`).
pub fn hms(epoch: i64) -> String {
    let c = civil(epoch);
    format!("{:02}:{:02}:{:02}Z", c.hour, c.minute, c.second)
}

/// `date -u +%F`
pub fn ymd(epoch: i64) -> String {
    let c = civil(epoch);
    format!("{:04}-{:02}-{:02}", c.year, c.month, c.day)
}

/// The day of the month of the n-th Sunday (n >= 1) of a month.
fn nth_sunday(year: i64, month: u32, n: u32) -> u32 {
    // 1970-01-01 was a Thursday: weekday 0 = Sunday.
    let first = days_from_civil(year, month, 1);
    let wd = (first + 4).rem_euclid(7) as u32;
    1 + (7 - wd) % 7 + 7 * (n - 1)
}

/// The UTC offset of America/New_York at an epoch second, in seconds (-14400 or -18000).
pub fn new_york_offset(epoch: i64) -> i64 {
    let year = civil(epoch).year;
    // 02:00 EST = 07:00Z on the second Sunday of March; 02:00 EDT = 06:00Z on the first Sunday of November.
    let start = days_from_civil(year, 3, nth_sunday(year, 3, 2)) * 86_400 + 7 * 3600;
    let end = days_from_civil(year, 11, nth_sunday(year, 11, 1)) * 86_400 + 6 * 3600;
    if (start..end).contains(&epoch) {
        -4 * 3600
    } else {
        -5 * 3600
    }
}

/// `TZ=America/New_York date +%H%M` as a number (HHMM).
pub fn new_york_hhmm(epoch: i64) -> u32 {
    let c = civil(epoch + new_york_offset(epoch));
    c.hour * 100 + c.minute
}

/// `date -u +%H%M` as a number.
pub fn utc_hhmm(epoch: i64) -> u32 {
    let c = civil(epoch);
    c.hour * 100 + c.minute
}

/// Which kind of kit step asks `kit_clock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Forward,
    Rollback,
}

/// `kit_clock <forward|rollback>` with `KIT_PREFIX` = `prefix` (the shell's default is `kit`): no
/// step inside 04:00-04:30 America/New_York; forward steps also never 08:00-09:30Z. The error is
/// the line the shell prints. (The shell reads two clocks a moment apart; this reads one.)
pub fn kit_clock(epoch: i64, step: Step, prefix: &str) -> Result<(), String> {
    let hm = new_york_hhmm(epoch);
    if (400..430).contains(&hm) {
        return Err(format!("{prefix}_error=window_new_york_{hm:04}"));
    }
    if step == Step::Rollback {
        return Ok(());
    }
    let u = utc_hhmm(epoch);
    if (800..930).contains(&u) {
        return Err(format!("{prefix}_error=window_utc_{u:04}"));
    }
    Ok(())
}

/// The current epoch second (a clock before 1970 reads as 0).
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(kit_now(0), "1970-01-01T00:00:00Z");
        assert_eq!(kit_now(1_794_731_400), "2026-11-15T08:30:00Z");
        assert_eq!(kit_stamp(1_794_731_400), "20261115T083000Z");
        assert_eq!(hms(1_794_731_401), "08:30:01Z");
        for d in [-800_000, -1, 0, 1, 59, 60, 18_000, 20_773, 2_000_000] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
    }

    #[test]
    fn new_york_rule() {
        // 2026: daylight 2026-03-08 07:00Z .. 2026-11-01 06:00Z
        let s = days_from_civil(2026, 3, 8) * 86_400 + 7 * 3600;
        let e = days_from_civil(2026, 11, 1) * 86_400 + 6 * 3600;
        assert_eq!(new_york_offset(s - 1), -18_000);
        assert_eq!(new_york_offset(s), -14_400);
        assert_eq!(new_york_offset(e - 1), -14_400);
        assert_eq!(new_york_offset(e), -18_000);
    }

    #[test]
    fn windows() {
        // 2026-11-15 09:10Z = 04:10 EST
        let t = days_from_civil(2026, 11, 15) * 86_400 + 9 * 3600 + 600;
        assert_eq!(kit_clock(t, Step::Rollback, "kit"), Err("kit_error=window_new_york_0410".into()));
        // 08:05Z = 03:05 EST: forward refused (UTC window), rollback allowed
        let t = days_from_civil(2026, 11, 15) * 86_400 + 8 * 3600 + 300;
        assert_eq!(kit_clock(t, Step::Forward, "switch"), Err("switch_error=window_utc_0805".into()));
        assert_eq!(kit_clock(t, Step::Rollback, "switch"), Ok(()));
        let t = days_from_civil(2026, 11, 15) * 86_400 + 9 * 3600 + 30 * 60;
        assert_eq!(kit_clock(t, Step::Forward, "kit"), Ok(()));
    }
}
