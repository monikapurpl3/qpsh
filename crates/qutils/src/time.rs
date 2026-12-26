//! GNU compatible `strftime`; calendar math and time zones are qcore's.

pub use qcore::tz::*;

/// Current time (secs, nsecs).
pub fn now() -> (i64, u32) {
    crate::meta::systime_unix(std::time::SystemTime::now())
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
