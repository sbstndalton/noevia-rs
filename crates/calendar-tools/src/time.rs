//! Calendar dates and UTC times, without a clock: what the tools read from their arguments and
//! write into request bodies and iCalendar objects. Years run from 0001 to 9999.

const SECS_PER_DAY: i64 = 86_400;

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (the civil-from-days algorithm, run
/// backwards).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let month = i64::from(month);
    let day = i64::from(day);
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The proleptic Gregorian date of a day count since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

/// A run of ASCII digits as a number; `None` for anything else (signs and white space included).
fn digits(text: Option<&str>) -> Option<i64> {
    let text = text?;
    if text.is_empty() || text.len() > 9 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// A calendar date (no time, no zone).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    days: i64,
}

impl Date {
    /// The date `year-month-day`, when it exists and the year is 0001 to 9999.
    pub fn from_ymd(year: i64, month: u32, day: u32) -> Option<Self> {
        if !(1..=9999).contains(&year) || !(1..=days_in_month(year, month)).contains(&day) {
            return None;
        }
        Some(Self {
            days: days_from_civil(year, month, day),
        })
    }

    fn from_days(days: i64) -> Option<Self> {
        let (year, _, _) = civil_from_days(days);
        (1..=9999).contains(&year).then_some(Self { days })
    }

    /// `YYYY-MM-DD`, exactly.
    pub fn parse(text: &str) -> Option<Self> {
        let b = text.as_bytes();
        if b.len() != 10 || b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
            return None;
        }
        let year = digits(text.get(0..4))?;
        let month = u32::try_from(digits(text.get(5..7))?).ok()?;
        let day = u32::try_from(digits(text.get(8..10))?).ok()?;
        Self::from_ymd(year, month, day)
    }

    /// `(year, month, day)`.
    pub fn ymd(self) -> (i64, u32, u32) {
        civil_from_days(self.days)
    }

    /// The day after this one, when it is still within year 9999.
    pub fn following(self) -> Option<Self> {
        Self::from_days(self.days + 1)
    }

    /// Whole days from `self` to `later` (negative when `later` is earlier).
    pub fn days_until(self, later: Self) -> i64 {
        later.days - self.days
    }

    /// Midnight UTC at the start of this date.
    pub fn start(self) -> Utc {
        Utc {
            secs: self.days * SECS_PER_DAY,
        }
    }

    /// The iCalendar DATE form, `YYYYMMDD`.
    pub fn ical(self) -> String {
        let (y, m, d) = self.ymd();
        format!("{y:04}{m:02}{d:02}")
    }

    /// `YYYY-MM-DD`.
    pub fn iso(self) -> String {
        let (y, m, d) = self.ymd();
        format!("{y:04}-{m:02}-{d:02}")
    }
}

/// A UTC time, to the second.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Utc {
    secs: i64,
}

impl Utc {
    /// Seconds since 1970-01-01T00:00:00Z, when the year is 0001 to 9999.
    pub fn from_unix(secs: i64) -> Option<Self> {
        let date = Date::from_days(secs.div_euclid(SECS_PER_DAY))?;
        Some(Self {
            secs: date.days * SECS_PER_DAY + secs.rem_euclid(SECS_PER_DAY),
        })
    }

    /// Seconds since 1970-01-01T00:00:00Z.
    pub fn unix(self) -> i64 {
        self.secs
    }

    /// An RFC 3339 date-time with a zone (`Z` or `±HH:MM`), e.g. `2026-11-16T09:00:00+01:00`.
    /// Fractions of a second are dropped; a leap second counts as second 59. A time without a
    /// zone is refused.
    pub fn parse_rfc3339(text: &str) -> Option<Self> {
        let b = text.as_bytes();
        if b.len() < 20 || b.len() > 40 {
            return None;
        }
        let date = Date::parse(text.get(0..10)?)?;
        if !matches!(b.get(10), Some(b'T' | b't'))
            || b.get(13) != Some(&b':')
            || b.get(16) != Some(&b':')
        {
            return None;
        }
        let hour = digits(text.get(11..13))?;
        let minute = digits(text.get(14..16))?;
        let second = digits(text.get(17..19))?;
        if hour > 23 || minute > 59 || second > 60 {
            return None;
        }
        let mut rest = text.get(19..)?;
        if let Some(fraction) = rest.strip_prefix('.') {
            let n = fraction.bytes().take_while(u8::is_ascii_digit).count();
            if n == 0 || n > 9 {
                return None;
            }
            rest = fraction.get(n..)?;
        }
        let offset = match rest {
            "Z" | "z" => 0,
            _ => {
                let sign = match rest.as_bytes().first() {
                    Some(b'+') => 1,
                    Some(b'-') => -1,
                    _ => return None,
                };
                if rest.len() != 6 || rest.as_bytes().get(3) != Some(&b':') {
                    return None;
                }
                let oh = digits(rest.get(1..3))?;
                let om = digits(rest.get(4..6))?;
                if oh > 23 || om > 59 {
                    return None;
                }
                sign * (oh * 3600 + om * 60)
            }
        };
        let local = date.days * SECS_PER_DAY + hour * 3600 + minute * 60 + second.min(59);
        Self::from_unix(local - offset)
    }

    fn parts(self) -> (i64, u32, u32, i64, i64, i64) {
        let (y, m, d) = civil_from_days(self.secs.div_euclid(SECS_PER_DAY));
        let rem = self.secs.rem_euclid(SECS_PER_DAY);
        (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
    }

    /// The iCalendar UTC DATE-TIME form, `YYYYMMDDTHHMMSSZ` (also CalDAV's time-range form).
    pub fn ical(self) -> String {
        let (y, m, d, hh, mm, ss) = self.parts();
        format!("{y:04}{m:02}{d:02}T{hh:02}{mm:02}{ss:02}Z")
    }

    /// `YYYY-MM-DDTHH:MM:SSZ`.
    pub fn iso(self) -> String {
        let (y, m, d, hh, mm, ss) = self.parts();
        format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
    }
}

/// A tool argument that is either a date or a time: `YYYY-MM-DD` or an RFC 3339 date-time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    Date(Date),
    Time(Utc),
}

impl Moment {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.len() == 10 {
            Date::parse(text).map(Self::Date)
        } else {
            Utc::parse_rfc3339(text).map(Self::Time)
        }
    }

    /// The instant it starts at (a date: its midnight UTC).
    pub fn start(self) -> Utc {
        match self {
            Self::Date(date) => date.start(),
            Self::Time(time) => time,
        }
    }
}

/// An iCalendar DATE or DATE-TIME value as a person reads it: `YYYYMMDD` as `YYYY-MM-DD`,
/// `YYYYMMDDTHHMMSS[Z]` as `YYYY-MM-DDTHH:MM:SS[Z]`. Anything else is `None` (shown as written).
pub fn shown_ical(value: &str) -> Option<String> {
    let v = value.trim();
    let b = v.as_bytes();
    let all_digits = |range: std::ops::Range<usize>| {
        v.get(range)
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
    };
    if !all_digits(0..8) {
        return None;
    }
    let date = format!("{}-{}-{}", v.get(0..4)?, v.get(4..6)?, v.get(6..8)?);
    match b.len() {
        8 => Some(date),
        15 | 16 if b.get(8) == Some(&b'T') && all_digits(9..15) => {
            let zone = match b.get(15) {
                None => "",
                Some(b'Z' | b'z') => "Z",
                Some(_) => return None,
            };
            Some(format!(
                "{date}T{}:{}:{}{zone}",
                v.get(9..11)?,
                v.get(11..13)?,
                v.get(13..15)?
            ))
        }
        _ => None,
    }
}
