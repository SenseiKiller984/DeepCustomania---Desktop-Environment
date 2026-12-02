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
}
