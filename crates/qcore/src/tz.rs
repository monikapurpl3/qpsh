//! Calendar math and time zones: the TZ variable (a POSIX rule or the name
//! of a zone) or Windows' own zone.

#![allow(non_snake_case)]

mod win {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct SYSTEMTIME {
        pub wYear: u16,
        pub wMonth: u16,
        pub wDayOfWeek: u16,
        pub wDay: u16,
        pub wHour: u16,
        pub wMinute: u16,
        pub wSecond: u16,
        pub wMilliseconds: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct TIME_ZONE_INFORMATION {
        pub Bias: i32,
        pub StandardName: [u16; 32],
        pub StandardDate: SYSTEMTIME,
        pub StandardBias: i32,
        pub DaylightName: [u16; 32],
        pub DaylightDate: SYSTEMTIME,
        pub DaylightBias: i32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(tz: *mut TIME_ZONE_INFORMATION) -> u32;
        pub fn SystemTimeToTzSpecificLocalTime(tz: *const TIME_ZONE_INFORMATION, utc: *const SYSTEMTIME, local: *mut SYSTEMTIME) -> i32;
        pub fn LoadLibraryExW(name: *const u16, file: *mut core::ffi::c_void, flags: u32) -> *mut core::ffi::c_void;
        pub fn GetProcAddress(dll: *mut core::ffi::c_void, name: *const u8) -> *const core::ffi::c_void;
    }

    pub fn from_wide(b: &[u16]) -> String {
        String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())])
    }

    pub fn time_zone() -> TIME_ZONE_INFORMATION {
        // SAFETY: a plain struct, filled in by the call.
        unsafe {
            let mut tz: TIME_ZONE_INFORMATION = std::mem::zeroed();
            GetTimeZoneInformation(&mut tz);
            tz
        }
    }
}

/// Broken-down time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tm {
    pub year: i64,
    /// 1..=12
    pub mon: u32,
    /// 1..=31
    pub mday: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
    pub nsec: u32,
    /// 0 = Sunday
    pub wday: u32,
    /// 0-based day of year
    pub yday: u32,
    /// Seconds east of UTC.
    pub off: i32,
    pub zone: String,
    pub isdst: bool,
    /// Seconds since the epoch (UTC).
    pub epoch: i64,
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Inverse of [`days_from_civil`].
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
    }
}

/// Break down `secs + off` as a civil time (no zone lookup).
pub fn breakdown(secs: i64, nsec: u32, off: i32, zone: &str, isdst: bool) -> Tm {
    let local = secs + off as i64;
    let days = local.div_euclid(86400);
    let rem = local.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let yday = (days - days_from_civil(y, 1, 1)) as u32;
    Tm {
        year: y,
        mon: m,
        mday: d,
        hour: (rem / 3600) as u32,
        min: ((rem % 3600) / 60) as u32,
        sec: (rem % 60) as u32,
        nsec,
        wday: (days + 4).rem_euclid(7) as u32,
        yday,
        off,
        zone: zone.to_string(),
        isdst,
        epoch: secs,
    }
}

// ---------------------------------------------------------------------------
// Zones
// ---------------------------------------------------------------------------

/// A POSIX DST transition rule `Mm.w.d/time`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub month: u32,
    pub week: u32,
    pub wday: u32,
    /// Seconds after local midnight.
    pub time: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Zone {
    Utc,
    /// POSIX TZ string: std name, std offset (seconds east), optional DST.
    Posix { std_name: String, std_off: i32, dst: Option<(String, i32, Rule, Rule)> },
    /// A zone by its name (Asia/Tokyo): the rule it has now, and Windows'
    /// table for what it had before.
    Named(String, Box<Zone>),
    /// Windows' configured local zone.
    Local,
}

/// Zone selected by the `TZ` variable of an environment (Windows' local
/// zone when unset).
pub fn zone_from_env(env: &[(String, String)]) -> Zone {
    match env.iter().rev().find(|(k, _)| k == "TZ") {
        Some((_, v)) => zone_of(v),
        None => Zone::Local,
    }
}

/// The zone a value of TZ stands for: UTC for one that makes no sense, under
/// the name it starts with (as glibc).
pub fn zone_of(tz: &str) -> Zone {
    parse_tz(tz).unwrap_or_else(|| {
        let n = tz.bytes().take_while(|c| c.is_ascii_alphabetic()).count();
        Zone::Posix { std_name: tz[..if n < 3 { 0 } else { n }].to_string(), std_off: 0, dst: None }
    })
}

fn parse_tz_name(s: &[u8], i: &mut usize) -> Option<String> {
    if *i < s.len() && s[*i] == b'<' {
        let st = *i + 1;
        let e = st + s[st..].iter().position(|&c| c == b'>')?;
        *i = e + 1;
        return Some(String::from_utf8_lossy(&s[st..e]).into_owned());
    }
    let st = *i;
    while *i < s.len() && s[*i].is_ascii_alphabetic() {
        *i += 1;
    }
    if *i - st < 3 {
        return None;
    }
    Some(String::from_utf8_lossy(&s[st..*i]).into_owned())
}

/// Parse `[+-]hh[:mm[:ss]]` into seconds.
fn parse_tz_off(s: &[u8], i: &mut usize) -> Option<i32> {
    let mut sign = 1;
    if *i < s.len() && (s[*i] == b'+' || s[*i] == b'-') {
        if s[*i] == b'-' {
            sign = -1;
        }
        *i += 1;
    }
    let mut parts = [0i32; 3];
    for (k, p) in parts.iter_mut().enumerate() {
        let st = *i;
        while *i < s.len() && s[*i].is_ascii_digit() {
            *p = *p * 10 + (s[*i] - b'0') as i32;
            *i += 1;
        }
        if *i == st {
            if k == 0 {
                return None;
            }
            break;
        }
        if k < 2 && *i < s.len() && s[*i] == b':' {
            *i += 1;
        } else {
            break;
        }
    }
    Some(sign * (parts[0] * 3600 + parts[1] * 60 + parts[2]))
}

fn parse_rule(s: &[u8], i: &mut usize) -> Option<Rule> {
    if *i >= s.len() || s[*i] != b'M' {
        return None;
    }
    *i += 1;
    let mut nums = [0u32; 3];
    for (k, n) in nums.iter_mut().enumerate() {
        let st = *i;
        while *i < s.len() && s[*i].is_ascii_digit() {
            *n = *n * 10 + (s[*i] - b'0') as u32;
            *i += 1;
        }
        if *i == st {
            return None;
        }
        if k < 2 {
            if *i >= s.len() || s[*i] != b'.' {
                return None;
            }
            *i += 1;
        }
    }
    let mut time = 7200;
    if *i < s.len() && s[*i] == b'/' {
        *i += 1;
        time = parse_tz_off(s, i)?;
    }
    if !(1..=12).contains(&nums[0]) || !(1..=5).contains(&nums[1]) || nums[2] > 6 {
        return None;
    }
    Some(Rule { month: nums[0], week: nums[1], wday: nums[2], time })
}

/// The zones by name, each line a POSIX rule and the zones that have it now:
/// from the IANA time zone database 2026f (public domain).
const NAMES: &str = include_str!("tz.txt");

/// The rule and the name as the database has it (Windows' file systems, and
/// so many a script here, ignore case).
fn rule_of(name: &str) -> Option<(&'static str, &'static str)> {
    NAMES.lines().find_map(|l| {
        let mut w = l.split(' ');
        let rule = w.next()?;
        w.find(|n| n.eq_ignore_ascii_case(name)).map(|n| (rule, n))
    })
}

/// The first second the rules in tz.txt are sure to be right for: 2026.
const RULES_FROM: i64 = 1_767_225_600;

/// Offset and DST flag of a named zone in the past, from the ICU that is part
/// of Windows 10 and later.
fn past_offset(secs: i64, name: &str) -> Option<(i32, bool)> {
    use core::ffi::c_void;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Open = unsafe extern "C" fn(*const u16, i32, *const u8, i32, *mut i32) -> *mut c_void;
    type Set = unsafe extern "C" fn(*mut c_void, f64, *mut i32);
    type Get = unsafe extern "C" fn(*const c_void, i32, *mut i32) -> i32;
    static ICU: OnceLock<Option<(Open, Set, Get)>> = OnceLock::new();
    static OPEN: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
    let (open, set, get) = (*ICU.get_or_init(|| {
        let dll: Vec<u16> = "icu.dll\0".encode_utf16().collect();
        // SAFETY: NUL-terminated names; the types are those of ICU's ucal.h.
        unsafe {
            let h = win::LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if h.is_null() {
                return None;
            }
            let f = |n: &[u8]| Some(win::GetProcAddress(h, n.as_ptr())).filter(|p| !p.is_null());
            Some((
                std::mem::transmute::<*const c_void, Open>(f(b"ucal_open\0")?),
                std::mem::transmute::<*const c_void, Set>(f(b"ucal_setMillis\0")?),
                std::mem::transmute::<*const c_void, Get>(f(b"ucal_get\0")?),
            ))
        }
    }))?;
    let mut calendars = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    let calendars = calendars.get_or_insert_default();
    let mut err = 0i32;
    let cal = match calendars.get(name) {
        Some(&c) => c,
        None => {
            let id: Vec<u16> = name.encode_utf16().collect();
            // SAFETY: a counted name; the calendar is kept for the next time.
            let c = unsafe { open(id.as_ptr(), id.len() as i32, b"en\0".as_ptr(), 1, &mut err) } as usize;
            if err > 0 || c == 0 {
                return None;
            }
            calendars.insert(name.to_string(), c);
            c
        }
    } as *mut c_void;
    const ZONE_OFFSET: i32 = 15;
    const DST_OFFSET: i32 = 16;
    // SAFETY: an open calendar, used by one thread at a time.
    let (zone, dst) = unsafe {
        set(cal, secs as f64 * 1000.0, &mut err);
        (get(cal, ZONE_OFFSET, &mut err), get(cal, DST_OFFSET, &mut err))
    };
    (err <= 0).then_some(((zone + dst) / 1000, dst != 0))
}

/// Parse a POSIX TZ string such as `UTC0`, `EST5EDT`,
/// `CET-1CEST,M3.5.0,M10.5.0/3`.
pub fn parse_tz(v: &str) -> Option<Zone> {
    let v = v.strip_prefix(':').unwrap_or(v);
    match v {
        "" | "UTC" | "Z" | "UCT" | "Etc/UTC" | "Universal" | "Zulu" => return Some(Zone::Utc),
        _ => {}
    }
    if let Some((rule, name)) = rule_of(v) {
        return parse_rules(rule).map(|z| if matches!(z, Zone::Utc) { z } else { Zone::Named(name.to_string(), Box::new(z)) });
    }
    parse_rules(v)
}

/// The POSIX form, `CET-1CEST,M3.5.0,M10.5.0/3`.
fn parse_rules(v: &str) -> Option<Zone> {
    let s = v.as_bytes();
    let mut i = 0;
    let std_name = parse_tz_name(s, &mut i)?;
    let std_off = -parse_tz_off(s, &mut i)?;
    if i == s.len() {
        if std_off == 0 && (std_name == "UTC" || std_name == "GMT") {
            return Some(Zone::Utc);
        }
        return Some(Zone::Posix { std_name, std_off, dst: None });
    }
    let dst_name = parse_tz_name(s, &mut i)?;
    let mut dst_off = std_off + 3600;
    if i < s.len() && s[i] != b',' {
        dst_off = -parse_tz_off(s, &mut i)?;
    }
    let (r1, r2) = if i < s.len() {
        if s[i] != b',' {
            return None;
        }
        i += 1;
        let a = parse_rule(s, &mut i)?;
        if i >= s.len() || s[i] != b',' {
            return None;
        }
        i += 1;
        let b = parse_rule(s, &mut i)?;
        if i != s.len() {
            return None;
        }
        (a, b)
    } else {
        (Rule { month: 3, week: 2, wday: 0, time: 7200 }, Rule { month: 11, week: 1, wday: 0, time: 7200 })
    };
    Some(Zone::Posix { std_name, std_off, dst: Some((dst_name, dst_off, r1, r2)) })
}

/// Local-time seconds (since epoch, as if UTC) of a rule's transition in
/// year `y`.
fn rule_local(y: i64, r: &Rule) -> i64 {
    let first = days_from_civil(y, r.month, 1);
    let wd_first = (first + 4).rem_euclid(7) as u32;
    let mut day = 1 + (r.wday + 7 - wd_first) % 7 + (r.week - 1) * 7;
    let dim = days_in_month(y, r.month);
    while day > dim {
        day -= 7;
    }
    (first + day as i64 - 1) * 86400 + r.time as i64
}

fn posix_offset(secs: i64, std_off: i32, dst: &Option<(String, i32, Rule, Rule)>) -> (i32, bool) {
    let Some((_, dst_off, r1, r2)) = dst else { return (std_off, false) };
    let (y, _, _) = civil_from_days((secs + std_off as i64).div_euclid(86400));
    // Transition instants in UTC.
    let start = rule_local(y, r1) - std_off as i64;
    let end = rule_local(y, r2) - *dst_off as i64;
    let in_dst = if start < end { secs >= start && secs < end } else { !(secs >= end && secs < start) };
    if in_dst { (*dst_off, true) } else { (std_off, false) }
}

/// Map Windows zone names to common abbreviations.
fn win_abbrev(std_name: &str, dst: bool) -> Option<&'static str> {
    const T: &[(&str, &str, &str)] = &[
        ("UTC", "UTC", "UTC"),
        ("Coordinated Universal Time", "UTC", "UTC"),
        ("GMT Standard Time", "GMT", "BST"),
        ("Greenwich Standard Time", "GMT", "GMT"),
        ("W. Europe Standard Time", "CET", "CEST"),
        ("Central Europe Standard Time", "CET", "CEST"),
        ("Central European Standard Time", "CET", "CEST"),
        ("Romance Standard Time", "CET", "CEST"),
        ("E. Europe Standard Time", "EET", "EEST"),
        ("FLE Standard Time", "EET", "EEST"),
        ("GTB Standard Time", "EET", "EEST"),
        ("Russian Standard Time", "MSK", "MSK"),
        ("Eastern Standard Time", "EST", "EDT"),
        ("Central Standard Time", "CST", "CDT"),
        ("Mountain Standard Time", "MST", "MDT"),
        ("US Mountain Standard Time", "MST", "MST"),
        ("Pacific Standard Time", "PST", "PDT"),
        ("Alaskan Standard Time", "AKST", "AKDT"),
        ("Hawaiian Standard Time", "HST", "HST"),
        ("Atlantic Standard Time", "AST", "ADT"),
        ("Newfoundland Standard Time", "NST", "NDT"),
        ("Tokyo Standard Time", "JST", "JST"),
        ("Korea Standard Time", "KST", "KST"),
        ("China Standard Time", "CST", "CST"),
        ("Taipei Standard Time", "CST", "CST"),
        ("Singapore Standard Time", "+08", "+08"),
        ("India Standard Time", "IST", "IST"),
        ("Israel Standard Time", "IST", "IDT"),
        ("AUS Eastern Standard Time", "AEST", "AEDT"),
        ("E. Australia Standard Time", "AEST", "AEST"),
        ("Cen. Australia Standard Time", "ACST", "ACDT"),
        ("W. Australia Standard Time", "AWST", "AWST"),
        ("New Zealand Standard Time", "NZST", "NZDT"),
        ("South Africa Standard Time", "SAST", "SAST"),
    ];
    T.iter().find(|(n, _, _)| *n == std_name).map(|(_, s, d)| if dst { *d } else { *s })
}

/// Numeric zone abbreviation as GNU prints for unnamed zones (`+03`,
/// `-0330`).
pub fn numeric_abbrev(off: i32) -> String {
    let sign = if off < 0 { '-' } else { '+' };
    let a = off.unsigned_abs();
    if a % 3600 == 0 { format!("{sign}{:02}", a / 3600) } else { format!("{sign}{:02}{:02}", a / 3600, (a / 60) % 60) }
}

fn systemtime_of(secs: i64) -> Option<win::SYSTEMTIME> {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    if !(1601..=30000).contains(&y) {
        return None;
    }
    Some(win::SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        wDayOfWeek: ((days + 4).rem_euclid(7)) as u16,
        wDay: d as u16,
        wHour: (rem / 3600) as u16,
        wMinute: ((rem % 3600) / 60) as u16,
        wSecond: (rem % 60) as u16,
        wMilliseconds: 0,
    })
}

fn epoch_of_systemtime(st: &win::SYSTEMTIME) -> i64 {
    days_from_civil(st.wYear as i64, st.wMonth as u32, st.wDay as u32) * 86400
        + st.wHour as i64 * 3600
        + st.wMinute as i64 * 60
        + st.wSecond as i64
}

fn win_tz() -> &'static win::TIME_ZONE_INFORMATION {
    static TZ: std::sync::OnceLock<win::TIME_ZONE_INFORMATION> = std::sync::OnceLock::new();
    TZ.get_or_init(win::time_zone)
}

/// UTC offset (seconds east) and DST flag of the Windows local zone at `secs`.
fn win_offset(secs: i64) -> (i32, bool) {
    let tz = win_tz();
    let fallback = -(tz.Bias * 60);
    let Some(st) = systemtime_of(secs) else { return (fallback, false) };
    let mut local = win::SYSTEMTIME::default();
    // SAFETY: valid in/out structs; NULL tz means "current zone".
    let ok = unsafe { win::SystemTimeToTzSpecificLocalTime(std::ptr::null(), &st, &mut local) };
    if ok == 0 {
        return (fallback, false);
    }
    let off = (epoch_of_systemtime(&local) - secs) as i32;
    let dst = tz.DaylightDate.wMonth != 0 && tz.DaylightBias != 0 && off == -(tz.Bias + tz.DaylightBias) * 60;
    (off, dst)
}

/// Offset, DST flag and abbreviation for an instant in a zone.
pub fn zone_info(secs: i64, zone: &Zone) -> (i32, bool, String) {
    match zone {
        Zone::Utc => (0, false, "UTC".to_string()),
        Zone::Posix { std_name, std_off, dst } => {
            let (off, isdst) = posix_offset(secs, *std_off, dst);
            let name = if isdst { dst.as_ref().map(|d| d.0.clone()).unwrap_or_default() } else { std_name.clone() };
            (off, isdst, name)
        }
        Zone::Named(name, now) => {
            let rule = zone_info(secs, now);
            let Some((off, isdst)) = (secs < RULES_FROM).then(|| past_offset(secs, name)).flatten() else { return rule };
            if (off, isdst) == (rule.0, rule.1) {
                return rule;
            }
            // Its names for the two are those of today.
            let abbr = match &**now {
                Zone::Posix { std_name, std_off, .. } if off == *std_off && !isdst => std_name.clone(),
                Zone::Posix { dst: Some((n, o, ..)), .. } if off == *o && isdst => n.clone(),
                _ => numeric_abbrev(off),
            };
            (off, isdst, abbr)
        }
        Zone::Local => {
            let (off, isdst) = win_offset(secs);
            let tz = win_tz();
            let sname = win::from_wide(&tz.StandardName);
            let name = win_abbrev(&sname, isdst).map(|s| s.to_string()).unwrap_or_else(|| numeric_abbrev(off));
            (off, isdst, name)
        }
    }
}

/// Break down an instant in a zone.
pub fn to_tm(secs: i64, nsec: u32, zone: &Zone) -> Tm {
    let (off, isdst, name) = zone_info(secs, zone);
    breakdown(secs, nsec, off, &name, isdst)
}

/// Convert a local civil time in `zone` to epoch seconds. Out-of-range
/// fields are normalised (month 13 → next January, etc.).
pub fn local_to_epoch(y: i64, mon: i64, d: i64, h: i64, mi: i64, s: i64, zone: &Zone) -> i64 {
    // Normalise month.
    let m0 = mon - 1;
    let y = y + m0.div_euclid(12);
    let m = (m0.rem_euclid(12) + 1) as u32;
    let local = (days_from_civil(y, m, 1) + d - 1) * 86400 + h * 3600 + mi * 60 + s;
    match zone {
        Zone::Utc => local,
        Zone::Posix { .. } | Zone::Named(..) | Zone::Local => {
            // Iterate: guess offset at local-as-UTC, refine once.
            let (o1, _, _) = zone_info(local, zone);
            let guess = local - o1 as i64;
            let (o2, _, _) = zone_info(guess, zone);
            if o2 == o1 {
                guess
            } else {
                let g2 = local - o2 as i64;
                let (o3, _, _) = zone_info(g2, zone);
                if o3 == o2 { g2 } else { guess }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_has_a_rule() {
        let mut n = 0;
        for l in NAMES.lines().filter(|l| !l.starts_with('#')) {
            let (rule, names) = l.split_once(' ').unwrap();
            assert!(parse_tz(rule).is_some(), "{rule}");
            for name in names.split(' ') {
                assert!(parse_tz(name).is_some(), "{name}");
                n += 1;
            }
        }
        assert!(n > 500);
        let noon = days_from_civil(2026, 7, 1) * 86400 + 12 * 3600;
        assert_eq!(to_tm(noon, 0, &zone_of("Japan")).hour, 21);
        assert_eq!(to_tm(noon, 0, &zone_of("Europe/Zagreb")).hour, 14);
    }
}
