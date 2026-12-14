//! Calendar math, time zones (TZ env var or Windows local zone) and a GNU
//! compatible `strftime`.

use crate::win;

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

/// Current time (secs, nsecs).
pub fn now() -> (i64, u32) {
    crate::meta::systime_unix(std::time::SystemTime::now())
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
    /// Windows' configured local zone.
    Local,
}

/// Zone selected by the `TZ` variable of an environment (Windows local
/// zone when unset or unparsable).
pub fn zone_from_env(env: &[(String, String)]) -> Zone {
    match env.iter().rev().find(|(k, _)| k == "TZ") {
        Some((_, v)) => parse_tz(v).unwrap_or(Zone::Local),
        None => Zone::Local,
    }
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

/// Parse a POSIX TZ string such as `UTC0`, `EST5EDT`,
/// `CET-1CEST,M3.5.0,M10.5.0/3`.
pub fn parse_tz(v: &str) -> Option<Zone> {
    let v = v.strip_prefix(':').unwrap_or(v);
    match v {
        "" | "UTC" | "GMT" | "Z" | "UCT" | "Etc/UTC" | "Etc/GMT" | "Universal" | "Zulu" => return Some(Zone::Utc),
        _ => {}
    }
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

fn win_tz() -> &'static (win::TIME_ZONE_INFORMATION, u32) {
    static TZ: std::sync::OnceLock<(win::TIME_ZONE_INFORMATION, u32)> = std::sync::OnceLock::new();
    TZ.get_or_init(win::time_zone)
}

/// UTC offset (seconds east) and DST flag of the Windows local zone at `secs`.
fn win_offset(secs: i64) -> (i32, bool) {
    let (tz, _) = win_tz();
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
        Zone::Local => {
            let (off, isdst) = win_offset(secs);
            let (tz, _) = win_tz();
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
        Zone::Posix { .. } | Zone::Local => {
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

// ---------------------------------------------------------------------------
// strftime
// ---------------------------------------------------------------------------

pub const WDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
pub const MONTHS: [&str; 12] = [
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

/// ISO 8601 (year, week).
pub fn iso_week(tm: &Tm) -> (i64, u32) {
    let wday = (tm.wday + 6) % 7; // Monday = 0
    let yday = tm.yday as i64;
    // Thursday of this week.
    let thursday = yday - wday as i64 + 3;
    let y = tm.year;
    let ylen = if is_leap(y) { 366 } else { 365 };
    if thursday < 0 {
        let py = y - 1;
        let plen = if is_leap(py) { 366 } else { 365 };
        let t = thursday + plen;
        return (py, (t / 7 + 1) as u32);
    }
    if thursday >= ylen {
        return (y + 1, ((thursday - ylen) / 7 + 1) as u32);
    }
    (y, (thursday / 7 + 1) as u32)
}

fn fmt_off(off: i32, colons: usize) -> String {
    let sign = if off < 0 { '-' } else { '+' };
    let a = off.unsigned_abs();
    let (h, m, s) = (a / 3600, (a / 60) % 60, a % 60);
    match colons {
        0 => format!("{sign}{h:02}{m:02}"),
        1 => format!("{sign}{h:02}:{m:02}"),
        2 => format!("{sign}{h:02}:{m:02}:{s:02}"),
        _ => {
            if s != 0 {
                format!("{sign}{h:02}:{m:02}:{s:02}")
            } else if m != 0 {
                format!("{sign}{h:02}:{m:02}")
            } else {
                format!("{sign}{h:02}")
            }
        }
    }
}

/// GNU `strftime` with flags (`-_0^#`), widths, `%N` precision and the
/// `%:z` family.
pub fn strftime(fmt: &str, tm: &Tm) -> String {
    let mut out = String::with_capacity(fmt.len() + 16);
    let b = fmt.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            let st = i;
            while i < b.len() && b[i] != b'%' {
                i += 1;
            }
            out.push_str(&fmt[st..i]);
            continue;
        }
        let start = i;
        i += 1;
        let mut pad: Option<u8> = None; // b'-', b'_', b'0'
        let mut upper = false;
        let mut swap = false;
        while i < b.len() && matches!(b[i], b'-' | b'_' | b'0' | b'^' | b'#') {
            match b[i] {
                b'^' => upper = true,
                b'#' => swap = true,
                c => pad = Some(c),
            }
            i += 1;
        }
        let mut width: Option<usize> = None;
        while i < b.len() && b[i].is_ascii_digit() {
            width = Some(width.unwrap_or(0) * 10 + (b[i] - b'0') as usize);
            i += 1;
        }
        let mut colons = 0;
        while i < b.len() && b[i] == b':' {
            colons += 1;
            i += 1;
        }
        while i < b.len() && (b[i] == b'E' || b[i] == b'O') {
            i += 1;
        }
        if i >= b.len() {
            out.push_str(&fmt[start..]);
            break;
        }
        let c = b[i] as char;
        i += 1;
        // (text, is_numeric, default pad char, default width)
        let num = |v: i64, w: usize, p: u8| -> (String, bool, u8, usize) { (v.to_string(), true, p, w) };
        let txt = |s: String| -> (String, bool, u8, usize) { (s, false, b' ', 0) };
        let h12 = if tm.hour % 12 == 0 { 12 } else { tm.hour % 12 };
        let (s, numeric, defpad, defw) = match c {
            'a' => txt(WDAYS[tm.wday as usize % 7][..3].to_string()),
            'A' => txt(WDAYS[tm.wday as usize % 7].to_string()),
            'b' | 'h' => txt(MONTHS[(tm.mon as usize + 11) % 12][..3].to_string()),
            'B' => txt(MONTHS[(tm.mon as usize + 11) % 12].to_string()),
            'c' => txt(strftime("%a %b %e %H:%M:%S %Y", tm)),
            'C' => num(tm.year.div_euclid(100), 2, b'0'),
            'd' => num(tm.mday as i64, 2, b'0'),
            'D' => txt(strftime("%m/%d/%y", tm)),
            'e' => num(tm.mday as i64, 2, b' '),
            'F' => txt(format!("{}-{:02}-{:02}", pad_year(tm.year), tm.mon, tm.mday)),
            'g' => num(iso_week(tm).0.rem_euclid(100), 2, b'0'),
            'G' => num(iso_week(tm).0, 0, b'0'),
            'H' => num(tm.hour as i64, 2, b'0'),
            'I' => num(h12 as i64, 2, b'0'),
            'j' => num(tm.yday as i64 + 1, 3, b'0'),
            'k' => num(tm.hour as i64, 2, b' '),
            'l' => num(h12 as i64, 2, b' '),
            'm' => num(tm.mon as i64, 2, b'0'),
            'M' => num(tm.min as i64, 2, b'0'),
            'n' => txt("\n".into()),
            't' => txt("\t".into()),
            'N' => {
                let digits = format!("{:09}", tm.nsec);
                let w = width.unwrap_or(9).clamp(1, 9);
                width = None;
                txt(digits[..w].to_string())
            }
            'p' => {
                let s = if tm.hour < 12 { "AM" } else { "PM" };
                if swap {
                    swap = false;
                    txt(s.to_ascii_lowercase())
                } else {
                    txt(s.into())
                }
            }
            'P' => txt(if tm.hour < 12 { "am" } else { "pm" }.into()),
            'q' => num(((tm.mon - 1) / 3 + 1) as i64, 1, b'0'),
            'r' => txt(strftime("%I:%M:%S %p", tm)),
            'R' => txt(strftime("%H:%M", tm)),
            's' => num(tm.epoch, 1, b'0'),
            'S' => num(tm.sec as i64, 2, b'0'),
            'T' => txt(strftime("%H:%M:%S", tm)),
            'u' => num(if tm.wday == 0 { 7 } else { tm.wday as i64 }, 1, b'0'),
            'U' => num(((tm.yday + 7 - tm.wday) / 7) as i64, 2, b'0'),
            'V' => num(iso_week(tm).1 as i64, 2, b'0'),
            'w' => num(tm.wday as i64, 1, b'0'),
            'W' => num(((tm.yday + 7 - (tm.wday + 6) % 7) / 7) as i64, 2, b'0'),
            'x' => txt(strftime("%m/%d/%y", tm)),
            'X' => txt(strftime("%H:%M:%S", tm)),
            'y' => num(tm.year.rem_euclid(100), 2, b'0'),
            'Y' => num(tm.year, 1, b'0'),
            'z' => txt(fmt_off(tm.off, colons)),
            'Z' => {
                if swap {
                    swap = false;
                    txt(tm.zone.to_ascii_lowercase())
                } else {
                    txt(tm.zone.clone())
                }
            }
            '%' => txt("%".into()),
            _ => {
                out.push_str(&fmt[start..i]);
                continue;
            }
        };
        let mut s = s;
        if upper || swap {
            s = s.to_uppercase();
        }
        let padc = match pad {
            Some(b'_') => Some(b' '),
            Some(b'0') => Some(b'0'),
            Some(b'-') => None,
            _ => Some(defpad),
        };
        let w = match pad {
            Some(b'-') => 0,
            _ => width.unwrap_or(defw),
        };
        let (neg, digits) = if numeric && s.starts_with('-') { (true, &s[1..]) } else { (false, &s[..]) };
        let len = digits.len() + neg as usize;
        if len < w {
            let fill = w - len;
            let pc = padc.unwrap_or(b' ') as char;
            if numeric && pc == '0' {
                if neg {
                    out.push('-');
                }
                out.extend(std::iter::repeat_n('0', fill));
                out.push_str(digits);
            } else {
                out.extend(std::iter::repeat_n(pc, fill));
                out.push_str(&s);
            }
        } else if numeric && padc.is_none() {
            // `%-d`: strip leading zeros/spaces (already unpadded).
            out.push_str(&s);
        } else {
            out.push_str(&s);
        }
    }
    out
}

fn pad_year(y: i64) -> String {
    if (0..10000).contains(&y) { format!("{y:04}") } else { y.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        assert_eq!(civil_from_days(11017), (2000, 3, 1));
        for d in [-800000i64, -1, 0, 59, 365, 10000, 20000, 2932896] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
    }

    #[test]
    fn fmt_utc() {
        let tm = to_tm(1_700_000_000, 123_456_789, &Zone::Utc);
        assert_eq!(strftime("%Y-%m-%d %H:%M:%S %Z %z", &tm), "2023-11-14 22:13:20 UTC +0000");
        assert_eq!(strftime("%a %A %b %B %e %j %u %w", &tm), "Tue Tuesday Nov November 14 318 2 2");
        assert_eq!(strftime("%s %N %3N %:z %::z %:::z", &tm), "1700000000 123456789 123 +00:00 +00:00:00 +00");
        assert_eq!(strftime("%-d|%_m|%5Y|%^a|%#Z|%%|%q", &tm), "14|11|02023|TUE|utc|%|4");
        assert_eq!(strftime("%I %l %p %P %r", &tm), "10 10 PM pm 10:13:20 PM");
        assert_eq!(strftime("%G-W%V-%u %U %W %C %y %D %F %T", &tm), "2023-W46-2 46 46 20 23 11/14/23 2023-11-14 22:13:20");
        assert_eq!(strftime("%c", &tm), "Tue Nov 14 22:13:20 2023");
        let tm = to_tm(0, 0, &Zone::Utc);
        assert_eq!(strftime("%c|%k|%e", &tm), "Thu Jan  1 00:00:00 1970| 0| 1");
        // ISO week edge: 2021-01-03 is in 2020-W53.
        let s = days_from_civil(2021, 1, 3) * 86400;
        assert_eq!(strftime("%G %V", &to_tm(s, 0, &Zone::Utc)), "2020 53");
    }

    #[test]
    fn posix_tz() {
        let z = parse_tz("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        // 2024-07-01 12:00 UTC → 14:00 CEST
        let t = days_from_civil(2024, 7, 1) * 86400 + 12 * 3600;
        let tm = to_tm(t, 0, &z);
        assert_eq!(strftime("%H:%M %Z %z", &tm), "14:00 CEST +0200");
        let t = days_from_civil(2024, 1, 15) * 86400 + 12 * 3600;
        assert_eq!(strftime("%H:%M %Z %z", &to_tm(t, 0, &z)), "13:00 CET +0100");
        assert_eq!(local_to_epoch(2024, 1, 15, 13, 0, 0, &z), t);
        let z = parse_tz("EST5EDT").unwrap();
        let t = days_from_civil(2024, 7, 1) * 86400 + 12 * 3600;
        assert_eq!(strftime("%H %Z", &to_tm(t, 0, &z)), "08 EDT");
        assert_eq!(parse_tz("UTC0"), Some(Zone::Utc));
        let z = parse_tz("<+0530>-5:30").unwrap();
        assert_eq!(strftime("%z %Z", &to_tm(0, 0, &z)), "+0530 +0530");
    }
}
