//! The platform boundary. Everything in this crate that depends on the operating system
//! lives behind this module: local time, the parent process, other processes' liveness and
//! ancestry, the terminal's size, opening a link, the focused T3 window, file identity, and
//! handing freed heap back.
//!
//! `unix.rs` is Linux and macOS (and the other Unixes), on libc. `windows.rs` is Windows, on
//! `windows-sys`, and only builds for Windows; its tests run there (or under wine, see
//! `checks/windows/env.sh`). The pure parts both share live here so every host tests them:
//! the UTC calendar arithmetic, glibc's `mktime` search, and the Windows home lookup.
//!
//! Nothing outside this module may call `libc` or `windows-sys` for these. Linux behavior is
//! the reference.
use std::ffi::OsString;
#[cfg(any(windows, test))]
use std::sync::atomic::{AtomicI64, Ordering};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// Calendar fields for epoch seconds in some zone: the fields of `struct tm` the program reads.
///
/// `year` is the full year, `month0` runs 0 to 11, `day` from 1. `Default` is all zero, which
/// is what the program shows when a conversion fails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    pub month0: i32,
    pub day: i32,
    pub hour: i32,
    pub minute: i32,
    pub second: i32,
}

/// Liveness of a recorded process id: `kill(pid, 0)` on Unix, `OpenProcess` and the exit code
/// on Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessAlive {
    Alive,
    Stopped,
    Unknown,
}

/// Non-secret metadata about a process: `/proc/<pid>/stat` on Linux, a Toolhelp snapshot and
/// `GetProcessTimes` on Windows. Never reads `environ` or `cmdline`.
///
/// `comm` is the executable's name: Linux's kernel name (at most 15 bytes), Windows' image file
/// name without its `.exe`. `started_ms` is the start in epoch milliseconds.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcStat {
    pub comm: String,
    pub ppid: u32,
    pub started_ms: Option<f64>,
}

/// The user's home directory, found the way the original finds it (Node's `os.homedir()`).
///
/// Unix: `HOME` whenever it is set, even to nothing; with no `HOME` at all, the home folder in
/// the account's passwd entry, so a process started with a bare environment still finds
/// `~/.t3`. Windows: `USERPROFILE`, then `HOMEDRIVE` joined with `HOMEPATH`; neither is expected
/// to be set on Unix. The Windows lookup is a pure function over a variable reader so it can be
/// tested on any host.
///
/// Where there is no passwd entry either, Node throws and the original never starts; this
/// returns `None` and paths under the home folder become relative.
pub fn home_dir() -> Option<OsString> {
    #[cfg(unix)]
    {
        home_or(std::env::var_os("HOME"), unix::passwd_home)
    }
    #[cfg(not(unix))]
    {
        windows_home_from(&|name| std::env::var_os(name))
    }
}

/// Windows has no `HOME`: `USERPROFILE` first, then `HOMEDRIVE` joined with `HOMEPATH`, as
/// libuv's `uv_os_homedir` does for Node. Empty values count as unset.
#[cfg(any(windows, test))]
pub(crate) fn windows_home_from(var: &dyn Fn(&str) -> Option<OsString>) -> Option<OsString> {
    let non_empty = |name: &str| var(name).filter(|value| !value.is_empty());
    if let Some(profile) = non_empty("USERPROFILE") {
        return Some(profile);
    }
    let mut joined = non_empty("HOMEDRIVE")?;
    joined.push(non_empty("HOMEPATH")?);
    Some(joined)
}

/// `HOME` wins whenever the variable exists, empty included. The account record is asked only
/// when there is no variable.
#[cfg(any(unix, test))]
pub(crate) fn home_or(
    variable: Option<OsString>,
    account: impl FnOnce() -> Option<OsString>,
) -> Option<OsString> {
    variable.or_else(account)
}

#[cfg(any(windows, test))]
/// Seconds since the epoch for a UTC calendar time. Out-of-range days and hours roll over.
/// (Hinnant's days-from-civil.)
pub(crate) fn utc_seconds(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468 + day - 1;
    days * 86400 + hour * 3600 + minute * 60 + second
}

#[cfg(any(windows, test))]
/// The UTC calendar time for seconds since the epoch. (Hinnant's civil-from-days.)
pub(crate) fn utc_time(seconds: i64) -> LocalTime {
    let days = seconds.div_euclid(86400);
    let rest = seconds.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    LocalTime {
        year: year as i32,
        month0: (month - 1) as i32,
        day: day as i32,
        hour: (rest / 3600) as i32,
        minute: (rest % 3600 / 60) as i32,
        second: (rest % 60) as i32,
    }
}

/// The offset of local time from UTC at one instant, in seconds east, and whether daylight
/// saving time is in effect then: what `localtime_r` reports as `tm_gmtoff` and `tm_isdst`.
#[cfg(any(windows, test))]
pub(crate) type OffsetAt<'a> = &'a dyn Fn(i64) -> Option<(i64, bool)>;

/// glibc's `mktime` with `tm_isdst = -1`, over any zone that can say its offset at an instant.
///
/// This is gnulib's `__mktime_internal` (`lib/mktime.c`, which glibc's `time/mktime.c` is),
/// step for step: guess the instant with the offset the previous call found (`guess`, glibc's
/// static `localtime_offset`, which starts at zero), and correct the guess by the error in the
/// local time it gives, at most six times. A local time that happens twice (the hour after
/// clocks go back) is therefore whichever of the two the search reaches first from the last
/// call's offset, as on Linux. A local time that never happens (clocks go forward) makes the
/// search swing between two instants; glibc then takes the one whose local time is in daylight
/// saving time when the other is not, which reads `02:30` on the night clocks go to summer time
/// as `03:30`. Seconds outside 0 to 59 are clamped for the search and added back after, as glibc
/// does for leap seconds. Out-of-range days, hours and months roll over.
#[cfg(any(windows, test))]
pub(crate) fn mktime_with(
    fields: (i64, i64, i64, i64, i64, i64),
    offset_at: OffsetAt<'_>,
    guess: &AtomicI64,
) -> Option<i64> {
    let (year, month, day, hour, minute, second) = fields;
    let clamped = second.clamp(0, 59);
    let wanted = utc_seconds(year, month, day, hour, minute, clamped);
    // `guess` holds glibc's offset: UTC minus local, so the negative of `tm_gmtoff`.
    let t0 = wanted + guess.load(Ordering::Relaxed);
    let (mut t, mut t1, mut t2) = (t0, t0, t0);
    let mut dst2 = false;
    let mut remaining = 6;
    loop {
        let (east, dst) = offset_at(t)?;
        let dt = wanted - (t + east);
        if dt == 0 {
            break;
        }
        if t == t1 && t != t2 && (!dst2 || dst) {
            break;
        }
        remaining -= 1;
        if remaining == 0 {
            return None;
        }
        (t1, t2, t, dst2) = (t2, t, t + dt, dst);
    }
    guess.store(t - wanted, Ordering::Relaxed);
    Some(t + (second - clamped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn gm(seconds: i64) -> LocalTime {
        let t = seconds as libc::time_t;
        // SAFETY: both pointers are live and correctly sized; gmtime_r fills `tm`.
        let tm = unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            assert!(!libc::gmtime_r(&t, &mut tm).is_null());
            tm
        };
        LocalTime {
            year: tm.tm_year + 1900,
            month0: tm.tm_mon,
            day: tm.tm_mday,
            hour: tm.tm_hour,
            minute: tm.tm_min,
            second: tm.tm_sec,
        }
    }

    /// The UTC arithmetic Windows falls back on matches the C library over a wide range,
    /// including negative seconds, leap days and century years.
    #[cfg(unix)]
    #[test]
    fn utc_arithmetic_matches_the_c_library() {
        let mut seconds = -5_000_000_000i64;
        while seconds < 8_000_000_000 {
            let got = utc_time(seconds);
            assert_eq!(got, gm(seconds), "utc_time({seconds})");
            let back = utc_seconds(
                i64::from(got.year),
                i64::from(got.month0) + 1,
                i64::from(got.day),
                i64::from(got.hour),
                i64::from(got.minute),
                i64::from(got.second),
            );
            assert_eq!(back, seconds, "round trip {seconds}");
            seconds += 604_803;
        }
        for edge in [0, -1, 86_399, 86_400, 951_782_399, 951_782_400, 1_709_251_199, 1_709_251_200] {
            assert_eq!(utc_time(edge), gm(edge), "edge {edge}");
        }
    }

    #[test]
    fn utc_seconds_rolls_over_out_of_range_fields() {
        assert_eq!(utc_seconds(1970, 1, 1, 0, 0, 0), 0);
        assert_eq!(utc_seconds(1970, 1, 1, 24, 0, 0), 86_400);
        assert_eq!(utc_seconds(1970, 1, 32, 0, 0, 0), 31 * 86_400);
    }

    /// A zone with one offset before `change` and another after, each with its DST flag.
    fn zone(rules: &'static [(i64, i64, bool)]) -> impl Fn(i64) -> Option<(i64, bool)> {
        move |t| {
            let mut found = (rules[0].1, rules[0].2);
            for &(from, east, dst) in rules {
                if t >= from {
                    found = (east, dst);
                }
            }
            Some(found)
        }
    }

    /// America/Los_Angeles in 2026: PDT from 03-08 10:00Z, PST again from 11-01 09:00Z.
    const LOS_ANGELES: &[(i64, i64, bool)] =
        &[(i64::MIN, -8 * 3600, false), (1_772_964_000, -7 * 3600, true), (1_793_523_600, -8 * 3600, false)];
    /// Australia/Lord_Howe in 2026: +11 DST, +10:30 from 04-04 15:00Z, +11 from 10-03 15:30Z.
    const LORD_HOWE: &[(i64, i64, bool)] =
        &[(i64::MIN, 11 * 3600, true), (1_775_314_800, 37_800, false), (1_791_041_400, 11 * 3600, true)];

    /// Each expected value is what glibc 2.42's `mktime` returned for the same calls in the
    /// same order, in one process with `TZ` set to the zone (`checks` has no fixture for this;
    /// the sequences are short enough to read here).
    #[test]
    fn mktime_search_resolves_gaps_and_overlaps_like_glibc() {
        let la = zone(LOS_ANGELES);
        let run = |calls: &[(i64, i64, i64, i64, i64)], offset: &dyn Fn(i64) -> Option<(i64, bool)>| {
            let guess = AtomicI64::new(0);
            calls
                .iter()
                .map(|&(y, mo, d, h, mi)| mktime_with((y, mo, d, h, mi, 0), offset, &guess).unwrap())
                .collect::<Vec<_>>()
        };
        // The hour after clocks go back: the first search from offset zero lands on PDT; after a
        // winter time, the search starts from PST's offset and stays there.
        assert_eq!(run(&[(2026, 11, 1, 1, 30)], &la), [1_793_521_800]);
        assert_eq!(run(&[(2026, 7, 1, 0, 0), (2026, 11, 1, 1, 30)], &la), [1_782_889_200, 1_793_521_800]);
        assert_eq!(run(&[(2026, 12, 1, 0, 0), (2026, 11, 1, 1, 30)], &la), [1_796_112_000, 1_793_525_400]);
        // The hour clocks skip: 02:30 is read with the offset before the change, whatever came
        // before.
        assert_eq!(run(&[(2026, 3, 8, 2, 30)], &la), [1_772_965_800]);
        assert_eq!(run(&[(2026, 7, 1, 0, 0), (2026, 3, 8, 2, 30)], &la), [1_782_889_200, 1_772_965_800]);
        assert_eq!(run(&[(2026, 12, 1, 0, 0), (2026, 3, 8, 2, 30)], &la), [1_796_112_000, 1_772_965_800]);
        // Half-hour changes, the other way round (summer time in the southern winter's off).
        let lh = zone(LORD_HOWE);
        assert_eq!(run(&[(2026, 4, 5, 1, 45), (2026, 10, 4, 2, 15)], &lh), [1_775_315_700, 1_791_042_300]);
        // A fixed zone needs no search, and fields past their range roll over.
        let kolkata = zone(&[(i64::MIN, 19_800, false)]);
        assert_eq!(run(&[(2026, 3, 8, 2, 30)], &kolkata), [1_772_917_200]);
        assert_eq!(run(&[(2026, 2, 29, 24, 0)], &kolkata), [utc_seconds(2026, 3, 2, 0, 0, 0) - 19_800]);
        // Seconds outside 0..59 are clamped for the search and added back.
        let guess = AtomicI64::new(0);
        assert_eq!(mktime_with((2026, 3, 8, 2, 30, 75), &la, &guess), Some(1_772_965_800 + 75));
        assert_eq!(mktime_with((2026, 3, 8, 2, 30, -5), &la, &guess), Some(1_772_965_800 - 5));
        // A zone that cannot answer fails the call.
        assert_eq!(mktime_with((2026, 1, 1, 0, 0, 0), &|_| None, &guess), None);
    }

    /// The search against the C library in this process's zone, in the same order so both
    /// carry the same guess from call to call. In the gates' UTC this is trivial; run it with
    /// `TZ=America/Los_Angeles`, `TZ=Australia/Lord_Howe`, `TZ=Europe/Dublin` or
    /// `TZ=Pacific/Apia` to cover changes in both directions, negative DST and a skipped day,
    /// and select only this test: glibc's guess is one static for the whole process, and other
    /// tests calling `mktime` at the same time in another zone would move it under this one.
    #[cfg(unix)]
    #[test]
    fn mktime_search_matches_the_c_library_in_this_zone() {
        let offset = |t: i64| {
            let t = t as libc::time_t;
            // SAFETY: both pointers are live and correctly sized; localtime_r fills `tm`.
            unsafe {
                let mut tm: libc::tm = std::mem::zeroed();
                (!libc::localtime_r(&t, &mut tm).is_null()).then(|| (tm.tm_gmtoff as i64, tm.tm_isdst > 0))
            }
        };
        let guess = AtomicI64::new(0);
        let mktime = |y: i64, mo: i64, d: i64, h: i64, mi: i64| {
            // SAFETY: an all-zero `tm` is valid; mktime normalizes it in place.
            unsafe {
                let mut tm: libc::tm = std::mem::zeroed();
                tm.tm_year = (y - 1900) as i32;
                tm.tm_mon = (mo - 1) as i32;
                tm.tm_mday = d as i32;
                tm.tm_hour = h as i32;
                tm.tm_min = mi as i32;
                tm.tm_isdst = -1;
                i64::from(libc::mktime(&mut tm))
            }
        };
        // Both guesses start from one ordinary time's offset.
        assert_eq!(mktime_with((2011, 1, 1, 12, 0, 0), &offset, &guess), Some(mktime(2011, 1, 1, 12, 0)));
        // Every half hour across two years, plus 15-minute steps around midnight and 02:00.
        let mut checked = 0;
        for day in 0..731i64 {
            for quarter in 0..96i64 {
                if quarter % 2 == 1 && !(quarter < 12 || quarter > 88) {
                    continue;
                }
                let (y, mo, d) = (2011, 1, 1 + day);
                let (h, mi) = (quarter / 4, quarter % 4 * 15);
                let ours = mktime_with((y, mo, d, h, mi, 0), &offset, &guess);
                assert_eq!(ours, Some(mktime(y, mo, d, h, mi)), "{y}-{mo}-{d} {h}:{mi}");
                checked += 1;
            }
        }
        assert!(checked > 40_000);
    }

    /// `os.homedir()`'s order: the variable whenever it exists, the account record otherwise.
    #[test]
    fn home_is_the_variable_even_when_empty_then_the_account() {
        use std::ffi::OsStr;
        let account = || Some(OsString::from("/account"));
        assert_eq!(home_or(Some("/var".into()), account).as_deref(), Some(OsStr::new("/var")));
        assert_eq!(home_or(Some("".into()), account).as_deref(), Some(OsStr::new("")));
        assert_eq!(home_or(None, account).as_deref(), Some(OsStr::new("/account")));
        assert_eq!(home_or(None, || None), None);
        let asked = std::cell::Cell::new(false);
        home_or(Some("/var".into()), || {
            asked.set(true);
            None
        });
        assert!(!asked.get(), "the account record is not read when HOME is set");
    }

    /// The passwd lookup answers with this account's folder. Checked against `/etc/passwd`
    /// where the account is listed there; an account served from elsewhere only has to be
    /// absolute.
    #[cfg(unix)]
    #[test]
    fn passwd_home_is_this_accounts_folder() {
        let found = unix::passwd_home().expect("this account has a passwd entry");
        let found = found.to_str().expect("a UTF-8 home folder on the test host").to_owned();
        assert!(found.starts_with('/'), "{found}");
        // SAFETY: geteuid takes no arguments and cannot fail.
        let uid = unsafe { libc::geteuid() }.to_string();
        let listed = std::fs::read_to_string("/etc/passwd").ok().and_then(|text| {
            text.lines()
                .map(|line| line.split(':').collect::<Vec<_>>())
                .find(|fields| fields.len() >= 6 && fields[2] == uid)
                .map(|fields| fields[5].to_owned())
        });
        if let Some(listed) = listed {
            assert_eq!(found, listed);
        }
    }

    #[test]
    fn windows_home_is_userprofile_then_drive_and_path() {
        use std::ffi::OsStr;
        let pick = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(*value))
            }
        };
        let both = pick(&[("USERPROFILE", r"C:\Users\a"), ("HOMEDRIVE", "D:"), ("HOMEPATH", r"\b")]);
        assert_eq!(windows_home_from(&both).as_deref(), Some(OsStr::new(r"C:\Users\a")));
        let drive = pick(&[("HOMEDRIVE", "D:"), ("HOMEPATH", r"\b")]);
        assert_eq!(windows_home_from(&drive).as_deref(), Some(OsStr::new(r"D:\b")));
        let empty = pick(&[("USERPROFILE", ""), ("HOMEDRIVE", "D:")]);
        assert_eq!(windows_home_from(&empty), None);
        assert_eq!(windows_home_from(&pick(&[])), None);
    }
}
