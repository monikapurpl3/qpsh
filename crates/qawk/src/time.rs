//! systime / strftime / mktime. Local time comes from the Windows time
//! zone rules (SystemTimeToTzSpecificLocalTime); `TZ=UTC...` or a simple
//! POSIX offset like `TZ=EST5` overrides it.

const LIMIT: i64 = 1 << 45;

pub fn now() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

#[derive(Clone, Debug)]
pub struct Tm {
    pub year: i64,
    pub mon: i64,
    pub mday: i64,
    pub hour: i64,
    pub min: i64,
    pub sec: i64,
    pub wday: i64,
    pub yday: i64,
    pub isdst: bool,
    pub gmtoff: i64,
    pub zone: String,
}

fn breakdown(t: i64, off: i64) -> Tm {
    let lt = t.clamp(-LIMIT, LIMIT) + off;
    let days = lt.div_euclid(86400);
    let secs = lt.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    Tm {
        year: y,
        mon: m,
        mday: d,
        hour: secs / 3600,
        min: secs / 60 % 60,
        sec: secs % 60,
        wday: (days + 4).rem_euclid(7),
        yday: days - days_from_civil(y, 1, 1),
        isdst: false,
        gmtoff: off,
        zone: String::new(),
    }
}

enum Zone {
    Utc,
    Fixed(i64, String),
    System,
}

fn parse_tz(tz: Option<&str>) -> Zone {
    let Some(tz) = tz else { return Zone::System };
    let tz = tz.trim_start_matches(':');
    if tz.is_empty() {
        return Zone::Utc;
    }
    let upper = tz.to_ascii_uppercase();
    if matches!(upper.as_str(), "UTC" | "UTC0" | "GMT" | "GMT0" | "UCT" | "Z" | "ZULU" | "UTC+0" | "UTC-0") {
        return Zone::Utc;
    }
    // NAME[+-]hh[:mm[:ss]] with no DST part
    let b = tz.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_alphabetic() {
        i += 1;
    }
    if i < 3 || i == b.len() {
        return Zone::System;
    }
    let name = tz[..i].to_string();
    let mut sign = 1;
    if b[i] == b'+' || b[i] == b'-' {
        if b[i] == b'-' {
            sign = -1;
        }
        i += 1;
    }
    let rest = &tz[i..];
    let mut parts = rest.split(':');
    let mut secs = 0i64;
    for (k, mult) in [3600i64, 60, 1].iter().enumerate() {
        match parts.next() {
            Some(p) if !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()) => secs += p.parse::<i64>().unwrap_or(0) * mult,
            Some(_) => return Zone::System,
            None => {
                if k == 0 {
                    return Zone::System;
                }
                break;
            }
        }
    }
    if parts.next().is_some() {
        return Zone::System;
    }
    // POSIX offsets are west-positive
    Zone::Fixed(-sign * secs, name)
}

#[cfg(windows)]
mod sys {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct SystemTime {
        pub year: u16,
        pub month: u16,
        pub dow: u16,
        pub day: u16,
        pub hour: u16,
        pub minute: u16,
        pub second: u16,
        pub ms: u16,
    }
    #[repr(C)]
    pub struct TimeZoneInformation {
        pub bias: i32,
        pub standard_name: [u16; 32],
        pub standard_date: SystemTime,
        pub standard_bias: i32,
        pub daylight_name: [u16; 32],
        pub daylight_date: SystemTime,
        pub daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetTimeZoneInformation(tzi: *mut TimeZoneInformation) -> u32;
        pub fn SystemTimeToTzSpecificLocalTime(tz: *const TimeZoneInformation, utc: *const SystemTime, local: *mut SystemTime) -> i32;
    }

    fn wname(w: &[u16]) -> String {
        let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
        String::from_utf16_lossy(&w[..n])
    }

    /// (offset seconds east of UTC, is_dst, zone name) at UTC time `t`.
    pub fn local_offset(t: i64) -> Option<(i64, bool, String)> {
        let t = t.clamp(-super::LIMIT, super::LIMIT);
        let (y, m, d) = super::civil_from_days(t.div_euclid(86400));
        if !(1601..=30827).contains(&y) {
            return None;
        }
        let s = t.rem_euclid(86400);
        let utc = SystemTime {
            year: y as u16,
            month: m as u16,
            dow: 0,
            day: d as u16,
            hour: (s / 3600) as u16,
            minute: (s / 60 % 60) as u16,
            second: (s % 60) as u16,
            ms: 0,
        };
        let mut tzi = TimeZoneInformation {
            bias: 0,
            standard_name: [0; 32],
            standard_date: SystemTime::default(),
            standard_bias: 0,
            daylight_name: [0; 32],
            daylight_date: SystemTime::default(),
            daylight_bias: 0,
        };
        let mut local = SystemTime::default();
        // SAFETY: valid pointers to properly laid-out structs.
        let ok = unsafe {
            GetTimeZoneInformation(&mut tzi);
            SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local)
        };
        if ok == 0 {
            return None;
        }
        let lt = super::days_from_civil(local.year as i64, local.month as i64, local.day as i64) * 86400
            + local.hour as i64 * 3600
            + local.minute as i64 * 60
            + local.second as i64;
        let off = lt - (t - t.rem_euclid(1));
        let std_off = -(tzi.bias as i64 + tzi.standard_bias as i64) * 60;
        let dst = off != std_off && tzi.daylight_date.month != 0;
        let name = if dst { wname(&tzi.daylight_name) } else { wname(&tzi.standard_name) };
        Some((off, dst, name))
    }
}

#[cfg(not(windows))]
mod sys {
    pub fn local_offset(_t: i64) -> Option<(i64, bool, String)> {
        None
    }
}

pub fn localtime(t: i64, utc: bool, tz: Option<&str>) -> Tm {
    let zone = if utc { Zone::Utc } else { parse_tz(tz) };
    match zone {
        Zone::Utc => {
            let mut tm = breakdown(t, 0);
            tm.zone = "UTC".into();
            tm
        }
        Zone::Fixed(off, name) => {
            let mut tm = breakdown(t, off);
            tm.zone = name;
            tm
        }
        Zone::System => match sys::local_offset(t) {
            Some((off, dst, name)) => {
                let mut tm = breakdown(t, off);
                tm.isdst = dst;
                tm.zone = name;
                tm
            }
            None => {
                let mut tm = breakdown(t, 0);
                tm.zone = "UTC".into();
                tm
            }
        },
    }
}

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// ISO 8601 (year, week).
fn iso_week(tm: &Tm) -> (i64, i64) {
    let wday = (tm.wday + 6) % 7; // Monday = 0
    let mut year = tm.year;
    let mut week = (tm.yday - wday + 10) / 7;
    if week < 1 {
        year -= 1;
        let pyday = tm.yday + if is_leap(year) { 366 } else { 365 };
        week = (pyday - wday + 10) / 7;
    } else {
        let ylen = if is_leap(year) { 366 } else { 365 };
        if week == 53 && (tm.yday - wday + 3) >= ylen {
            year += 1;
            week = 1;
        }
    }
    (year, week)
}

pub fn strftime(fmt: &[u8], t: i64, utc: bool, tz: Option<&str>) -> Vec<u8> {
    let tm = localtime(t, utc, tz);
    let mut out = Vec::new();
    format_tm(&mut out, fmt, &tm, t);
    out
}

fn format_tm(out: &mut Vec<u8>, fmt: &[u8], tm: &Tm, t: i64) {
    use std::io::Write;
    let mut i = 0;
    while i < fmt.len() {
        let c = fmt[i];
        if c != b'%' || i + 1 >= fmt.len() {
            out.push(c);
            i += 1;
            continue;
        }
        i += 1;
        // skip E/O modifiers
        while i < fmt.len() && (fmt[i] == b'E' || fmt[i] == b'O') {
            i += 1;
        }
        let Some(&d) = fmt.get(i) else { break };
        i += 1;
        let h12 = if tm.hour % 12 == 0 { 12 } else { tm.hour % 12 };
        let _ = match d {
            b'a' => write!(out, "{}", &DAYS[tm.wday as usize][..3]),
            b'A' => write!(out, "{}", DAYS[tm.wday as usize]),
            b'b' | b'h' => write!(out, "{}", &MONTHS[(tm.mon - 1) as usize][..3]),
            b'B' => write!(out, "{}", MONTHS[(tm.mon - 1) as usize]),
            b'c' => {
                format_tm(out, b"%a %b %e %H:%M:%S %Y", tm, t);
                Ok(())
            }
            b'C' => write!(out, "{:02}", tm.year.div_euclid(100)),
            b'd' => write!(out, "{:02}", tm.mday),
            b'D' | b'x' => write!(out, "{:02}/{:02}/{:02}", tm.mon, tm.mday, tm.year.rem_euclid(100)),
            b'e' => write!(out, "{:2}", tm.mday),
            b'F' => write!(out, "{}-{:02}-{:02}", tm.year, tm.mon, tm.mday),
            b'g' => write!(out, "{:02}", iso_week(tm).0.rem_euclid(100)),
            b'G' => write!(out, "{}", iso_week(tm).0),
            b'H' => write!(out, "{:02}", tm.hour),
            b'I' => write!(out, "{:02}", h12),
            b'j' => write!(out, "{:03}", tm.yday + 1),
            b'k' => write!(out, "{:2}", tm.hour),
            b'l' => write!(out, "{:2}", h12),
            b'm' => write!(out, "{:02}", tm.mon),
            b'M' => write!(out, "{:02}", tm.min),
            b'n' => write!(out, "\n"),
            b'p' => write!(out, "{}", if tm.hour < 12 { "AM" } else { "PM" }),
            b'P' => write!(out, "{}", if tm.hour < 12 { "am" } else { "pm" }),
            b'r' => write!(out, "{:02}:{:02}:{:02} {}", h12, tm.min, tm.sec, if tm.hour < 12 { "AM" } else { "PM" }),
            b'R' => write!(out, "{:02}:{:02}", tm.hour, tm.min),
            b's' => write!(out, "{t}"),
            b'S' => write!(out, "{:02}", tm.sec),
            b't' => write!(out, "\t"),
            b'T' | b'X' => write!(out, "{:02}:{:02}:{:02}", tm.hour, tm.min, tm.sec),
            b'u' => write!(out, "{}", if tm.wday == 0 { 7 } else { tm.wday }),
            b'U' => write!(out, "{:02}", (tm.yday + 7 - tm.wday) / 7),
            b'V' => write!(out, "{:02}", iso_week(tm).1),
            b'w' => write!(out, "{}", tm.wday),
            b'W' => write!(out, "{:02}", (tm.yday + 7 - (tm.wday + 6) % 7) / 7),
            b'y' => write!(out, "{:02}", tm.year.rem_euclid(100)),
            b'Y' => write!(out, "{}", tm.year),
            b'z' => {
                let o = tm.gmtoff;
                let a = o.abs();
                write!(out, "{}{:02}{:02}", if o < 0 { '-' } else { '+' }, a / 3600, a / 60 % 60)
            }
            b'Z' => write!(out, "{}", tm.zone),
            b'%' => write!(out, "%"),
            other => {
                out.push(b'%');
                out.push(other);
                Ok(())
            }
        };
    }
}

/// mktime("YYYY MM DD HH MM SS [DST]") in local time (or UTC).
pub fn mktime(spec: &[u8], utc: bool, tz: Option<&str>) -> i64 {
    let s = String::from_utf8_lossy(spec);
    let nums: Vec<i64> = s.split_whitespace().map_while(|w| w.parse::<i64>().ok()).collect();
    if nums.len() < 6 {
        return -1;
    }
    let c = |v: i64| v.clamp(-(1 << 30), 1 << 30);
    let (y, mo, d, h, mi, se) = (c(nums[0]), c(nums[1]), c(nums[2]), c(nums[3]), c(nums[4]), c(nums[5]));
    let y2 = y + (mo - 1).div_euclid(12);
    let m2 = (mo - 1).rem_euclid(12) + 1;
    let naive = (days_from_civil(y2, m2, 1) + d - 1) * 86400 + h * 3600 + mi * 60 + se;
    if utc {
        return naive;
    }
    let off1 = localtime(naive, false, tz).gmtoff;
    let t = naive - off1;
    let off2 = localtime(t, false, tz).gmtoff;
    naive - off2
}
