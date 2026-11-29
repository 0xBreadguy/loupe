//! Windows, on `windows-sys`. Each function answers what its `unix.rs` counterpart answers on
//! Linux, from the Windows source of the same fact; where the two systems differ, the comment
//! says how the difference is mapped. Microsoft's documentation is the reference for every call.
use super::{LocalTime, ProcStat, ProcessAlive, mktime_with, utc_seconds, utc_time};
use std::{
    ffi::{OsStr, c_void},
    io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{OnceLock, atomic::AtomicI64},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, SYSTEMTIME, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_BASIC_INFO,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FileBasicInfo, FileIdInfo,
        FileStandardInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, OPEN_EXISTING,
    },
    System::{
        Console::{CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE},
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        },
        Threading::{
            GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, OpenProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        },
        Time::{
            DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, GetTimeZoneInformationForYear,
            SystemTimeToTzSpecificLocalTime, TIME_ZONE_ID_INVALID, TIME_ZONE_INFORMATION,
        },
    },
};

// ── Handles ─────────────────────────────────────────────────────────────────────────────────

/// A handle this module opened, closed when dropped.
struct Owned(HANDLE);
// SAFETY: a kernel handle is a process-wide value; nothing here relies on thread affinity.
unsafe impl Send for Owned {}
// SAFETY: as above; the functions called on it are thread-safe.
unsafe impl Sync for Owned {}
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle was returned open by the call that made this value, and is closed
        // only here.
        unsafe { CloseHandle(self.0) };
    }
}
impl Owned {
    fn new(handle: HANDLE) -> io::Result<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

/// 100-nanosecond intervals between 1601-01-01 (the `FILETIME` epoch) and 1970-01-01.
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

fn filetime(time: FILETIME) -> i64 {
    (i64::from(time.dwHighDateTime) << 32) | i64::from(time.dwLowDateTime)
}

// ── Local time ──────────────────────────────────────────────────────────────────────────────
//
// Linux asks the C library, which follows `TZ` when it is set and the system's zone when not.
// Windows has two sources, used the same way:
//
// - `TZ` set to a zone name (`Europe/Paris`, with or without glibc's leading `:`): the zone of
//   that name in the ICU library Windows ships as `icu.dll` (Windows 10 1903 and later). These
//   are the tz database's zones and rules, as on Linux. Node on Windows also reads `TZ` this way,
//   and the program's checks pin the zone with it. A name ICU does not know is UTC, as glibc
//   treats a name it cannot find; an empty `TZ` is UTC, as in glibc. POSIX rule strings such as
//   `CET-1CEST,M3.5.0,M10.5.0/3` are not parsed: ICU knows the common ones by name only.
// - otherwise, or where `icu.dll` is missing: the zone set in Windows, with its year-by-year
//   rules (`GetDynamicTimeZoneInformation`, `GetTimeZoneInformationForYear`) applied by
//   `SystemTimeToTzSpecificLocalTime`, honoring "adjust for daylight saving time automatically".
//
// Like glibc, which reads the zone once, the zone is decided at the first call. The inverse,
// local time to epoch seconds, is glibc's own `mktime` search (`super::mktime_with`), so a time
// that falls in a change of clocks resolves as it does on Linux.

enum Zone {
    Utc,
    Icu(icu::Zone),
    System(SystemZone),
}

fn zone() -> &'static Zone {
    static ZONE: OnceLock<Zone> = OnceLock::new();
    ZONE.get_or_init(|| Zone::from_tz(std::env::var_os("TZ").as_deref()))
}

impl Zone {
    fn from_tz(tz: Option<&OsStr>) -> Self {
        let Some(tz) = tz else { return Self::system() };
        if tz.is_empty() {
            return Self::Utc;
        }
        let name = tz.to_string_lossy();
        let name = name.strip_prefix(':').unwrap_or(&name);
        if name.is_empty() {
            return Self::system();
        }
        icu::Zone::open(name).map_or_else(Self::system, Self::Icu)
    }

    fn system() -> Self {
        SystemZone::current().map_or(Self::Utc, Self::System)
    }

    /// Seconds east of UTC and whether daylight saving time is in effect, at `t`.
    fn offset_at(&self, t: i64) -> Option<(i64, bool)> {
        match self {
            Self::Utc => Some((0, false)),
            Self::Icu(zone) => zone.offset_at(t),
            Self::System(zone) => zone.offset_at(t),
        }
    }
}

/// Calendar fields for epoch seconds in the process's local zone (see the notes above).
pub fn local_time(epoch_seconds: i64) -> Option<LocalTime> {
    let (east, _) = zone().offset_at(epoch_seconds)?;
    Some(utc_time(epoch_seconds + east))
}

/// Seconds since the epoch for a civil time in the process's local zone: glibc's `mktime` with
/// the daylight-saving flag left to the search, over this zone. Fields past their range roll over.
/// A time the search cannot place is `-1`, as `mktime` returns.
pub fn local_to_epoch(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> Option<i64> {
    // glibc's guess at the offset carried from one call to the next (`localtime_offset`).
    static GUESS: AtomicI64 = AtomicI64::new(0);
    i32::try_from(year - 1900).ok()?;
    let zone = zone();
    Some(mktime_with((year, month, day, hour, minute, second), &|t| zone.offset_at(t), &GUESS).unwrap_or(-1))
}

fn system_time(seconds: i64) -> Option<SYSTEMTIME> {
    let fields = utc_time(seconds);
    // SYSTEMTIME runs from 1601 to 30827.
    if !(1601..=30827).contains(&fields.year) {
        return None;
    }
    Some(SYSTEMTIME {
        wYear: fields.year as u16,
        wMonth: (fields.month0 + 1) as u16,
        // 1970-01-01 was a Thursday; Sunday is 0.
        wDayOfWeek: (seconds.div_euclid(86_400) + 4).rem_euclid(7) as u16,
        wDay: fields.day as u16,
        wHour: fields.hour as u16,
        wMinute: fields.minute as u16,
        wSecond: fields.second as u16,
        wMilliseconds: 0,
    })
}

fn seconds_of(time: &SYSTEMTIME) -> i64 {
    utc_seconds(
        i64::from(time.wYear),
        i64::from(time.wMonth),
        i64::from(time.wDay),
        i64::from(time.wHour),
        i64::from(time.wMinute),
        i64::from(time.wSecond),
    )
}

/// The zone set in Windows, with each year's rules read once.
struct SystemZone {
    dynamic: DYNAMIC_TIME_ZONE_INFORMATION,
    years: std::sync::Mutex<Vec<(u16, TIME_ZONE_INFORMATION)>>,
}
// SAFETY: both structures are plain data (numbers and fixed arrays of UTF-16 units).
unsafe impl Send for SystemZone {}
// SAFETY: as above; the cache is behind a mutex.
unsafe impl Sync for SystemZone {}

impl SystemZone {
    fn current() -> Option<Self> {
        // SAFETY: an all-zero DYNAMIC_TIME_ZONE_INFORMATION is valid; the call fills it.
        let mut dynamic: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `dynamic` is a live, correctly sized out-parameter.
        if unsafe { GetDynamicTimeZoneInformation(&mut dynamic) } == TIME_ZONE_ID_INVALID {
            return None;
        }
        Some(Self { dynamic, years: std::sync::Mutex::new(Vec::new()) })
    }

    fn year(&self, year: u16) -> Option<TIME_ZONE_INFORMATION> {
        let mut years = self.years.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, info)) = years.iter().find(|(y, _)| *y == year) {
            return Some(*info);
        }
        // SAFETY: an all-zero TIME_ZONE_INFORMATION is valid; the call fills it.
        let mut info: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: both pointers are live and correctly sized for the call.
        if unsafe { GetTimeZoneInformationForYear(year, &self.dynamic, &mut info) } == 0 {
            return None;
        }
        if years.len() >= 64 {
            years.clear();
        }
        years.push((year, info));
        Some(info)
    }

    fn offset_at(&self, t: i64) -> Option<(i64, bool)> {
        let utc = system_time(t)?;
        let info = self.year(utc.wYear)?;
        let standard = -i64::from(info.Bias + info.StandardBias) * 60;
        // "Adjust for daylight saving time automatically" turned off: standard time all year.
        if self.dynamic.DynamicDaylightTimeDisabled {
            return Some((standard, false));
        }
        // SAFETY: an all-zero SYSTEMTIME is valid; the call fills it.
        let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
        // SAFETY: the three pointers are live and correctly sized.
        if unsafe { SystemTimeToTzSpecificLocalTime(&info, &utc, &mut local) } == 0 {
            return None;
        }
        let east = seconds_of(&local) - seconds_of(&utc);
        Some((east, info.DaylightDate.wMonth != 0 && east != standard))
    }
}

/// The parts of ICU's C API this needs, loaded from the system's `icu.dll` when it is there.
/// Loaded by name at run time rather than imported, so a Windows without it still starts.
mod icu {
    use std::{cell::RefCell, ffi::c_void};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

    type Calendar = c_void;
    type Open = unsafe extern "C" fn(*const u16, i32, *const u8, i32, *mut i32) -> *mut Calendar;
    type Close = unsafe extern "C" fn(*mut Calendar);
    type SetMillis = unsafe extern "C" fn(*mut Calendar, f64, *mut i32);
    type Get = unsafe extern "C" fn(*const Calendar, i32, *mut i32) -> i32;

    /// `UCAL_GREGORIAN`, `UCAL_ZONE_OFFSET` and `UCAL_DST_OFFSET` from ICU's `ucal.h`.
    const GREGORIAN: i32 = 1;
    const ZONE_OFFSET: i32 = 15;
    const DST_OFFSET: i32 = 16;

    struct Api {
        open: Open,
        close: Close,
        set_millis: SetMillis,
        get: Get,
    }

    fn api() -> Option<&'static Api> {
        static API: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();
        API.get_or_init(|| {
            let name: Vec<u16> = "icu.dll\0".encode_utf16().collect();
            // SAFETY: a NUL-terminated name; the search is limited to System32.
            let module = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            if module.is_null() {
                return None;
            }
            // The module stays loaded for the life of the process.
            let find = |symbol: &[u8]| {
                // SAFETY: `symbol` is NUL-terminated and `module` is loaded.
                unsafe { GetProcAddress(module, symbol.as_ptr()) }
            };
            // SAFETY: each pointer is ICU's exported function of that name, whose C signature
            // (ICU's ucal.h) is the type it is cast to.
            unsafe {
                Some(Api {
                    open: std::mem::transmute::<unsafe extern "system" fn() -> isize, Open>(find(b"ucal_open\0")?),
                    close: std::mem::transmute::<unsafe extern "system" fn() -> isize, Close>(find(b"ucal_close\0")?),
                    set_millis: std::mem::transmute::<unsafe extern "system" fn() -> isize, SetMillis>(
                        find(b"ucal_setMillis\0")?,
                    ),
                    get: std::mem::transmute::<unsafe extern "system" fn() -> isize, Get>(find(b"ucal_get\0")?),
                })
            }
        })
        .as_ref()
    }

    /// One calendar per thread for the zone in use: ICU calendars are not thread-safe.
    struct Open1 {
        id: Vec<u16>,
        calendar: *mut Calendar,
    }
    impl Drop for Open1 {
        fn drop(&mut self) {
            if let Some(api) = api() {
                // SAFETY: the calendar came from ucal_open and is closed only here.
                unsafe { (api.close)(self.calendar) };
            }
        }
    }
    thread_local! {
        static CALENDAR: RefCell<Option<Open1>> = const { RefCell::new(None) };
    }

    /// A tz database zone, by name.
    pub(super) struct Zone {
        id: Vec<u16>,
    }

    impl Zone {
        /// `None` when ICU is not available.
        pub(super) fn open(name: &str) -> Option<Self> {
            api()?;
            let zone = Self { id: name.encode_utf16().collect() };
            zone.offset_at(0)?;
            Some(zone)
        }

        pub(super) fn offset_at(&self, t: i64) -> Option<(i64, bool)> {
            let api = api()?;
            CALENDAR.with(|cell| {
                let mut cell = cell.borrow_mut();
                if cell.as_ref().is_none_or(|open| open.id != self.id) {
                    *cell = None;
                    let mut status = 0;
                    // SAFETY: the id pointer and length describe a live UTF-16 buffer; a null
                    // locale is ICU's default locale.
                    let calendar = unsafe {
                        (api.open)(self.id.as_ptr(), self.id.len() as i32, std::ptr::null(), GREGORIAN, &mut status)
                    };
                    if calendar.is_null() || status > 0 {
                        return None;
                    }
                    *cell = Some(Open1 { id: self.id.clone(), calendar });
                }
                let calendar = cell.as_ref()?.calendar;
                let mut status = 0;
                // SAFETY: `calendar` is live on this thread; ICU reports failures in `status`
                // (positive values are errors).
                let (zone, dst) = unsafe {
                    (api.set_millis)(calendar, t as f64 * 1000.0, &mut status);
                    let zone = (api.get)(calendar, ZONE_OFFSET, &mut status);
                    let dst = (api.get)(calendar, DST_OFFSET, &mut status);
                    (zone, dst)
                };
                (status <= 0).then(|| ((i64::from(zone) + i64::from(dst)).div_euclid(1000), dst != 0))
            })
        }
    }
}

// ── Processes ───────────────────────────────────────────────────────────────────────────────

/// Every process in one Toolhelp snapshot: (id, parent id, image file name).
fn processes() -> Vec<(u32, u32, String)> {
    // SAFETY: a process snapshot takes no other input.
    let Ok(snapshot) = Owned::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // SAFETY: an all-zero PROCESSENTRY32W is valid once dwSize is set.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: `entry` is live and sized; the snapshot handle is open.
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while more {
        let name = &entry.szExeFile;
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        out.push((entry.th32ProcessID, entry.th32ParentProcessID, String::from_utf16_lossy(&name[..len])));
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    out
}

/// A process's creation time in epoch milliseconds, or the error that kept it from being read.
fn created_ms(process: HANDLE) -> Option<f64> {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the handle is open with query rights; the four out-parameters are live.
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some((filetime(created) - FILETIME_UNIX_EPOCH) as f64 / 10_000.0)
}

fn open_process(pid: u32, access: u32) -> Result<Owned, u32> {
    // SAFETY: OpenProcess takes plain values and returns null on failure.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if handle.is_null() {
        // SAFETY: reads this thread's last error, set by the failed call.
        Err(unsafe { GetLastError() })
    } else {
        Ok(Owned(handle))
    }
}

/// Whether the parent a process recorded is gone: the id names no process, a process that has
/// exited (its object lives on while anyone holds a handle to it), or a process started after
/// `child_ms`. Windows keeps a process's parent id after the parent exits and may give the id to
/// a new process; Linux reparents an orphan instead, so its parent id is then 1. `None` when it
/// cannot be told.
fn parent_gone(ppid: u32, child_ms: Option<f64>) -> Option<bool> {
    match open_process(ppid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE) {
        // SAFETY: the handle is open with SYNCHRONIZE; a zero timeout only polls.
        Ok(parent) if unsafe { WaitForSingleObject(parent.0, 0) } == WAIT_OBJECT_0 => Some(true),
        Ok(parent) => Some(created_ms(parent.0)? > child_ms?),
        Err(ERROR_INVALID_PARAMETER) => Some(true),
        Err(_) => None,
    }
}

/// The parent's process id while the parent runs, and 0 once it has exited.
///
/// On Linux `getppid()` changes to 1 (or a subreaper) when the parent exits, and the status
/// watcher ends when it sees the change. Windows never changes a process's recorded parent, so
/// this opens the parent once, checking it started before this process (its id may already be
/// another's), and reports 0 when that process has ended. A parent that cannot be opened is
/// reported by its id for good, and the watcher's loop then ends when its writes fail.
pub fn parent_pid() -> i32 {
    static PARENT: OnceLock<Option<(u32, Option<Owned>)>> = OnceLock::new();
    let parent = PARENT.get_or_init(|| {
        // SAFETY: takes no arguments and cannot fail.
        let me = unsafe { GetCurrentProcessId() };
        let ppid = processes().into_iter().find(|(pid, ..)| *pid == me)?.1;
        // SAFETY: the pseudo-handle of this process needs no closing.
        let mine = created_ms(unsafe { GetCurrentProcess() });
        match open_process(ppid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE) {
            Ok(handle) => {
                let started = created_ms(handle.0);
                if matches!((started, mine), (Some(started), Some(mine)) if started > mine) {
                    return None;
                }
                Some((ppid, Some(handle)))
            }
            Err(ERROR_INVALID_PARAMETER) => None,
            Err(_) => Some((ppid, None)),
        }
    });
    match parent {
        Some((pid, None)) => *pid as i32,
        // SAFETY: the handle is open with SYNCHRONIZE; a zero timeout only polls.
        Some((pid, Some(handle))) if unsafe { WaitForSingleObject(handle.0, 0) } == WAIT_TIMEOUT => *pid as i32,
        _ => 0,
    }
}

/// Whether `pid` is alive, mapping `kill(pid, 0)`: a process that exists but may not be opened
/// (another user's, or a protected one: `ERROR_ACCESS_DENIED`) is alive, as `EPERM` is on Unix;
/// an id no process has (`ERROR_INVALID_PARAMETER`) is stopped, as `ESRCH` is. An open process
/// is alive until its handle is signaled; this waits on the handle rather than reading the exit
/// code, because a process that exits with 259 would read as `STILL_ACTIVE` (see
/// `GetExitCodeProcess`). Id 0 is the idle process, never a recorded one.
pub fn process_alive(pid: u32) -> ProcessAlive {
    if pid == 0 {
        return ProcessAlive::Stopped;
    }
    match open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE) {
        // SAFETY: the handle is open with SYNCHRONIZE; a zero timeout only polls.
        Ok(handle) => match unsafe { WaitForSingleObject(handle.0, 0) } {
            WAIT_TIMEOUT => ProcessAlive::Alive,
            WAIT_OBJECT_0 => ProcessAlive::Stopped,
            _ => ProcessAlive::Unknown,
        },
        Err(ERROR_ACCESS_DENIED) => ProcessAlive::Alive,
        Err(ERROR_INVALID_PARAMETER) => ProcessAlive::Stopped,
        Err(_) => ProcessAlive::Unknown,
    }
}

/// The image name as a command name: `bash.exe` is `bash`, so names compare as on Linux.
fn command_name(image: &str) -> String {
    match image.len().checked_sub(4) {
        Some(cut) if image.is_char_boundary(cut) && image[cut..].eq_ignore_ascii_case(".exe") => image[..cut].to_owned(),
        _ => image.to_owned(),
    }
}

fn stat_in(all: &[(u32, u32, String)], pid: u32) -> Option<ProcStat> {
    if pid == 0 {
        return None;
    }
    let (_, ppid, image) = all.iter().find(|(id, ..)| *id == pid)?;
    let started_ms = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok().and_then(|h| created_ms(h.0));
    let ppid = if *ppid != 0 && parent_gone(*ppid, started_ms) == Some(true) { 0 } else { *ppid };
    Some(ProcStat { comm: command_name(image), ppid, started_ms })
}

/// The executable's name (without `.exe`), the parent's id and the start time of `pid`, from a
/// Toolhelp snapshot and `GetProcessTimes`. The name is not cut to 15 bytes as Linux's is. A
/// parent that has exited, or whose id now names a newer process, is reported as 0, where
/// Linux would report the process it was reparented to. The start time is missing for a process
/// this user may not query. Never reads another process's memory or command line.
pub fn process_stat(pid: u32) -> Option<ProcStat> {
    stat_in(&processes(), pid)
}

/// Ancestor ids of this process, nearest first, up to 16, from one snapshot. The walk stops at a
/// parent that has exited or whose id was reused (a parent always starts before its child).
pub fn loupe_ancestors() -> Vec<u32> {
    // SAFETY: takes no arguments and cannot fail.
    let me = unsafe { GetCurrentProcessId() };
    let all = processes();
    let mut out = Vec::new();
    let Some(mut cur) = stat_in(&all, me).map(|stat| stat.ppid) else {
        return out;
    };
    for _ in 0..16 {
        if cur <= 1 || out.contains(&cur) {
            break;
        }
        out.push(cur);
        match stat_in(&all, cur) {
            Some(stat) if stat.ppid > 1 => cur = stat.ppid,
            _ => break,
        }
    }
    out
}

// ── The terminal, links and memory ──────────────────────────────────────────────────────────

/// The console's visible columns and rows, when standard output is a console. Linux asks the
/// terminal behind standard output (`TIOCGWINSZ`); this asks the console screen buffer behind it
/// for its window, which is what Windows Terminal and conhost size to the view. Output to a pipe
/// or a file has neither.
pub fn terminal_size() -> (Option<usize>, Option<usize>) {
    // SAFETY: GetStdHandle takes a constant; the returned handle is not owned.
    let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    // SAFETY: all-zero is a valid CONSOLE_SCREEN_BUFFER_INFO; the call fills it.
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is live; a handle that is not a console makes the call fail.
    let ok = !out.is_null() && out != INVALID_HANDLE_VALUE && unsafe { GetConsoleScreenBufferInfo(out, &mut info) } != 0;
    let known = |cells: i32| (ok && cells > 0).then_some(cells as usize);
    let window = info.srWindow;
    (
        known(i32::from(window.Right) - i32::from(window.Left) + 1),
        known(i32::from(window.Bottom) - i32::from(window.Top) + 1),
    )
}

/// Ask Windows to open a link with its registered handler (`ShellExecuteExW`, verb `open`), as
/// `xdg-open` does on Linux. The shell runs on a thread of its own with COM initialized, as
/// Microsoft asks for `ShellExecuteEx`, and with `SEE_MASK_FLAG_NO_UI` so a missing handler is an
/// error here rather than a dialog. The caller waits at most two seconds: a handler still starting
/// then is left to start, as Linux leaves `xdg-open` running. No handler is the error.
/// Whether the link's scheme has a registered URL handler: a `HKEY_CLASSES_ROOT\<scheme>` key
/// with a `URL Protocol` value, the registration Windows' shell looks for ("Registering an
/// Application to a URI Scheme", Microsoft's documentation). Read-only.
pub(crate) fn url_handler_registered(url: &str) -> bool {
    use windows_sys::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_QUERY_VALUE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW};
    let Some((scheme, _)) = url.split_once(':') else { return false };
    if scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
        return false;
    }
    let name = wide(OsStr::new(scheme));
    let value: Vec<u16> = "URL Protocol\0".encode_utf16().collect();
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: the strings are NUL-terminated and outlive the calls; the key is closed below.
    unsafe {
        if RegOpenKeyExW(HKEY_CLASSES_ROOT, name.as_ptr(), 0, KEY_QUERY_VALUE, &mut key) != 0 {
            return false;
        }
        let found = RegQueryValueExW(key, value.as_ptr(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == 0;
        RegCloseKey(key);
        found
    }
}

/// `ERROR_NO_ASSOCIATION`: no program is registered for the link.
pub(crate) const ERROR_NO_ASSOCIATION: u32 = 1155;

pub fn open_url(url: &str) -> io::Result<()> {
    // With no handler the shell would open its "pick an app" dialog and report success; Linux's
    // xdg-open fails instead, and the dashboard shows that as a note. Fail the same way.
    if !url_handler_registered(url) {
        return Err(io::Error::from_raw_os_error(ERROR_NO_ASSOCIATION as i32));
    }
    use windows_sys::Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize},
        UI::{
            Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    };
    let file = wide(OsStr::new(url));
    let (done, result) = std::sync::mpsc::channel();
    std::thread::Builder::new().name("t3-open-link".into()).spawn(move || {
        // SAFETY: initializes COM for this thread only; balanced below when it succeeded.
        let com = unsafe { CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        // SAFETY: an all-zero SHELLEXECUTEINFOW is valid once cbSize is set.
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.nShow = SW_SHOWNORMAL;
        // SAFETY: `info` and the two strings it points to outlive the call.
        let outcome = if unsafe { ShellExecuteExW(&mut info) } != 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
        if com >= 0 {
            // SAFETY: balances the successful CoInitializeEx above on this thread.
            unsafe { CoUninitialize() };
        }
        let _ = done.send(outcome);
    })?;
    match result.recv_timeout(std::time::Duration::from_secs(2)) {
        Ok(outcome) => outcome,
        Err(_) => Ok(()),
    }
}

/// Nothing to hand back. glibc keeps freed memory in its arenas until `malloc_trim`; the
/// Windows heap Rust allocates from (`HeapAlloc` on the process heap) decommits free blocks past
/// its decommit thresholds as they are freed, and gives blocks over its large-allocation size
/// (which a full read's buffers are) straight back to the system on `HeapFree`. `HeapCompact`
/// only coalesces and is not needed for that (see `HeapCompact` and `HeapFree` in Microsoft's
/// documentation).
pub fn release_memory() {}

// ── Files ───────────────────────────────────────────────────────────────────────────────────

/// What names one file on Windows: the volume's serial number and the file's id on it. Two paths
/// with the same key are the same file, as two with the same device and inode are on Unix.
/// From `FILE_ID_INFO` (128-bit ids, which ReFS needs), or from `BY_HANDLE_FILE_INFORMATION` on a
/// file system that does not give it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileKey {
    pub volume: u64,
    pub file: u128,
}

/// A file's key, size, and last write and change times (100-ns `FILETIME` units), the fields a
/// Unix `stat` gives as device, inode, size, `mtime` and `ctime`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub key: FileKey,
    pub size: u64,
    pub modified: i64,
    pub changed: i64,
    pub directory: bool,
}

/// The key of the file an open handle refers to.
///
/// # Safety
/// `handle` must be an open file handle for the duration of the call.
pub unsafe fn handle_key(handle: HANDLE) -> io::Result<FileKey> {
    // SAFETY: all-zero is valid for both structures; each call fills its own.
    let mut id: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the caller keeps `handle` open; `id` is live and its size is passed.
    let ok = unsafe {
        GetFileInformationByHandleEx(handle, FileIdInfo, (&mut id as *mut FILE_ID_INFO).cast::<c_void>(), std::mem::size_of::<FILE_ID_INFO>() as u32)
    } != 0;
    if ok {
        return Ok(FileKey { volume: id.VolumeSerialNumber, file: u128::from_le_bytes(id.FileId.Identifier) });
    }
    // SAFETY: as above.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(FileKey {
        volume: u64::from(info.dwVolumeSerialNumber),
        file: (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow),
    })
}

/// [`FileStamp`] for the file at `path`, following links as `stat` does. The file is opened only
/// to read its attributes, sharing read, write and delete, so nothing else is kept from writing,
/// renaming or deleting it meanwhile.
pub fn file_stamp(path: &Path) -> io::Result<FileStamp> {
    let name = wide(path.as_os_str());
    // SAFETY: a NUL-terminated name; the remaining arguments are plain values.
    let file = Owned::new(unsafe {
        CreateFileW(
            name.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    })?;
    // SAFETY: `file` is open until the end of this function.
    let key = unsafe { handle_key(file.0) }?;
    // SAFETY: all-zero is valid for both structures; each call fills its own.
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let mut standard: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open; each buffer is live and its size passed.
    let ok = unsafe {
        GetFileInformationByHandleEx(file.0, FileBasicInfo, (&mut basic as *mut FILE_BASIC_INFO).cast::<c_void>(), std::mem::size_of::<FILE_BASIC_INFO>() as u32) != 0
            && GetFileInformationByHandleEx(file.0, FileStandardInfo, (&mut standard as *mut FILE_STANDARD_INFO).cast::<c_void>(), std::mem::size_of::<FILE_STANDARD_INFO>() as u32) != 0
    };
    if !ok {
        return Err(io::Error::last_os_error());
    }
    Ok(FileStamp {
        key,
        size: standard.EndOfFile as u64,
        modified: basic.LastWriteTime,
        changed: basic.ChangeTime,
        directory: standard.Directory || basic.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
    })
}

/// The name SQLite's Windows VFS gives a database opened by `path`, which is also what it names
/// the `-wal` and `-shm` files after: `winFullPathname` is `GetFullPathNameW`, which makes the path
/// absolute without resolving links, and that is what `std::path::absolute` does on Windows.
pub fn sqlite_path(path: &Path) -> io::Result<PathBuf> {
    std::path::absolute(path)
}

mod focus;
pub use focus::FocusWatcher;

#[cfg(test)]
mod tests;
