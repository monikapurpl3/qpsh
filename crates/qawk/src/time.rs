//! systime / strftime / mktime, in the zone TZ names or Windows' own.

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
        gmtoff: off,
        zone: String::new(),
    }
}

pub fn localtime(t: i64, utc: bool, tz: Option<&str>) -> Tm {
    use qcore::tz::{zone_info, zone_of, Zone};
    let t = t.clamp(-LIMIT, LIMIT);
    let zone = match tz {
        _ if utc => Zone::Utc,
        Some(tz) => zone_of(tz),
        None => Zone::Local,
    };
    let (off, _, name) = zone_info(t, &zone);
    Tm { zone: name, ..breakdown(t, off as i64) }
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
