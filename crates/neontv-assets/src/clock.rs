//! strftime-style formatting of the local time (the subset the clock needs).

use std::time::{SystemTime, UNIX_EPOCH};

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Broken-down local time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tm {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub weekday: u32,
    pub yearday: u32,
}

pub fn local(t: SystemTime) -> Tm {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as libc::time_t;
    // SAFETY: localtime_r writes into the provided struct only.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&secs, &mut tm);
    }
    Tm {
        year: tm.tm_year + 1900,
        month: (tm.tm_mon + 1) as u32,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
        second: tm.tm_sec as u32,
        weekday: tm.tm_wday as u32,
        yearday: (tm.tm_yday + 1) as u32,
    }
}

/// Format with `%H %M %S %I %p %a %A %b %B %d %e %m %y %Y %j %%`.
/// `blink_off` replaces the `:` between hours and minutes with a space.
pub fn format(fmt: &str, tm: &Tm, blink_off: bool) -> String {
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(if blink_off && c == ':' { ' ' } else { c });
            continue;
        }
        let Some(spec) = chars.next() else { break };
        let h12 = if tm.hour.is_multiple_of(12) { 12 } else { tm.hour % 12 };
        match spec {
            'H' => out.push_str(&format!("{:02}", tm.hour)),
            'M' => out.push_str(&format!("{:02}", tm.minute)),
            'S' => out.push_str(&format!("{:02}", tm.second)),
            'I' => out.push_str(&format!("{h12:02}")),
            'l' => out.push_str(&format!("{h12}")),
            'p' => out.push_str(if tm.hour < 12 { "AM" } else { "PM" }),
            'a' => out.push_str(&DAYS[tm.weekday as usize % 7][..3]),
            'A' => out.push_str(DAYS[tm.weekday as usize % 7]),
            'b' => out.push_str(&MONTHS[(tm.month as usize + 11) % 12][..3]),
            'B' => out.push_str(MONTHS[(tm.month as usize + 11) % 12]),
            'd' => out.push_str(&format!("{:02}", tm.day)),
            'e' => out.push_str(&format!("{:>2}", tm.day)),
            'm' => out.push_str(&format!("{:02}", tm.month)),
            'y' => out.push_str(&format!("{:02}", tm.year % 100)),
            'Y' => out.push_str(&tm.year.to_string()),
            'j' => out.push_str(&format!("{:03}", tm.yearday)),
            '%' => out.push('%'),
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
pub fn day_number(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of a day number.
pub fn from_day_number(n: i64) -> (i32, u32, u32) {
    let z = n + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as i32;
    (y, m, d)
}

/// Day of the week (0 = Sunday).
pub fn weekday(year: i32, month: u32, day: u32) -> u32 {
    (day_number(year, month, day) + 4).rem_euclid(7) as u32
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    (day_number(ny, nm, 1) - day_number(year, month, 1)) as u32
}

/// `YYYY-MM-DD`.
pub fn day_key(year: i32, month: u32, day: u32) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

/// Today (local time) as `YYYY-MM-DD`.
pub fn today() -> String {
    let t = local(SystemTime::now());
    day_key(t.year, t.month, t.day)
}

/// The local day of a time as `YYYY-MM-DD`.
pub fn day_of(t: SystemTime) -> String {
    let t = local(t);
    day_key(t.year, t.month, t.day)
}

/// Parse `YYYY-MM-DD` (a valid date).
pub fn parse_day(s: &str) -> Option<(i32, u32, u32)> {
    let mut it = s.trim().splitn(3, '-');
    let y: i32 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    ((1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m)).then_some((y, m, d))
}

/// Parse `YYYY-MM`.
pub fn parse_month(s: &str) -> Option<(i32, u32)> {
    let (y, m) = s.trim().split_once('-')?;
    let (y, m): (i32, u32) = (y.parse().ok()?, m.parse().ok()?);
    (1..=12).contains(&m).then_some((y, m))
}

/// A day name and date for headings ("Wednesday 2 December 2026").
pub fn long_day(year: i32, month: u32, day: u32) -> String {
    format!("{} {day} {} {year}", DAYS[weekday(year, month, day) as usize], MONTHS[(month as usize + 11) % 12])
}

/// The month's name.
pub fn month_name(month: u32) -> &'static str {
    MONTHS[(month as usize + 11) % 12]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let tm = Tm { year: 2026, month: 12, day: 2, hour: 21, minute: 5, second: 9, weekday: 3, yearday: 336 };
        assert_eq!(format("%H:%M", &tm, false), "21:05");
        assert_eq!(format("%H:%M", &tm, true), "21 05");
        assert_eq!(format("%a %d/%m", &tm, false), "Wed 02/12");
        assert_eq!(format("%I:%M %p, %B %e %Y (%j) %%", &tm, false), "09:05 PM, December  2 2026 (336) %");
        assert_eq!(format("%q", &tm, false), "%q");
        let now = local(SystemTime::now());
        assert!(now.year >= 2024 && (1..=12).contains(&now.month));
    }

    #[test]
    fn calendar() {
        assert_eq!(day_number(1970, 1, 1), 0);
        assert_eq!(from_day_number(day_number(2026, 12, 2)), (2026, 12, 2));
        assert_eq!(from_day_number(day_number(2000, 2, 29) + 1), (2000, 3, 1));
        assert_eq!(weekday(2026, 12, 2), 3, "a Wednesday");
        assert_eq!(weekday(1970, 1, 1), 4);
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(2026, 12), 31);
        assert_eq!(parse_day("2026-12-02"), Some((2026, 12, 2)));
        assert_eq!(parse_day("2026-02-30"), None);
        assert_eq!(parse_month("2026-13"), None);
        assert_eq!(long_day(2026, 12, 2), "Wednesday 2 December 2026");
        assert_eq!(today().len(), 10);
    }
}
