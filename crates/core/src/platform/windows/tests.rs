//! The Windows platform functions, run on Windows or under wine (`checks/windows/env.sh`).
use super::*;
use std::{ffi::OsString, sync::mpsc, time::Duration};

const LOS_ANGELES_SPRING: i64 = 1_772_964_000; // 2026-03-08 10:00Z, PST to PDT
const LOS_ANGELES_FALL: i64 = 1_793_523_600; // 2026-11-01 09:00Z, PDT to PST

fn icu(name: &str) -> Zone {
    let zone = Zone::from_tz(Some(OsStr::new(name)));
    assert!(matches!(zone, Zone::Icu(_)), "{name}: icu.dll is part of Windows 10 1903 and later, and of wine");
    zone
}

fn mktime(zone: &Zone, calls: &[(i64, i64, i64, i64, i64)]) -> Vec<i64> {
    let guess = AtomicI64::new(0);
    calls
        .iter()
        .map(|&(y, mo, d, h, mi)| mktime_with((y, mo, d, h, mi, 0), &|t| zone.offset_at(t), &guess).unwrap())
        .collect()
}

/// `TZ` names a tz database zone: offsets and DST flags across both changes of a year.
#[test]
fn tz_zones_follow_the_tz_database() {
    let la = icu("America/Los_Angeles");
    assert_eq!(la.offset_at(LOS_ANGELES_SPRING - 1), Some((-8 * 3600, false)));
    assert_eq!(la.offset_at(LOS_ANGELES_SPRING), Some((-7 * 3600, true)));
    assert_eq!(la.offset_at(LOS_ANGELES_FALL - 1), Some((-7 * 3600, true)));
    assert_eq!(la.offset_at(LOS_ANGELES_FALL), Some((-8 * 3600, false)));
    // glibc's leading colon names the same zone.
    assert_eq!(icu(":America/Los_Angeles").offset_at(LOS_ANGELES_SPRING), Some((-7 * 3600, true)));
    assert_eq!(icu("Asia/Kolkata").offset_at(LOS_ANGELES_SPRING), Some((19_800, false)));
    // A half-hour change: Lord Howe's summer +11, winter +10:30.
    let lord_howe = icu("Australia/Lord_Howe");
    assert_eq!(lord_howe.offset_at(1_775_314_799), Some((11 * 3600, true)));
    assert_eq!(lord_howe.offset_at(1_775_314_800), Some((37_800, false)));
    // A name nobody knows is UTC, as in glibc, and so is an empty TZ.
    assert_eq!(Zone::from_tz(Some(OsStr::new("Nowhere/Never"))).offset_at(LOS_ANGELES_SPRING), Some((0, false)));
    assert!(matches!(Zone::from_tz(Some(OsStr::new(""))), Zone::Utc));
}

/// The same calls, in the same order, give what glibc's `mktime` gave with `TZ` set to the zone
/// (the values in `super::super::tests`, recorded from glibc 2.42).
#[test]
fn tz_zones_resolve_changes_of_clocks_like_glibc() {
    let la = icu("America/Los_Angeles");
    assert_eq!(mktime(&la, &[(2026, 11, 1, 1, 30)]), [1_793_521_800]);
    assert_eq!(mktime(&la, &[(2026, 12, 1, 0, 0), (2026, 11, 1, 1, 30)]), [1_796_112_000, 1_793_525_400]);
    assert_eq!(mktime(&la, &[(2026, 3, 8, 2, 30)]), [1_772_965_800]);
    let lord_howe = icu("Australia/Lord_Howe");
    assert_eq!(mktime(&lord_howe, &[(2026, 4, 5, 1, 45), (2026, 10, 4, 2, 15)]), [1_775_315_700, 1_791_042_300]);
    // Pacific/Apia skipped 2011-12-30; glibc places its noon on the far side of the jump.
    assert_eq!(mktime(&icu("Pacific/Apia"), &[(2011, 12, 30, 12, 0)]), [1_325_196_000]);
    // Moscow went from +4 to +3 in 2014 with no DST on either side.
    let moscow = icu("Europe/Moscow");
    assert_eq!(mktime(&moscow, &[(2014, 10, 26, 1, 30)]), [1_414_276_200]);
    assert_eq!(mktime(&moscow, &[(2014, 7, 1, 0, 0), (2014, 10, 26, 1, 30)]), [1_404_158_400, 1_414_272_600]);
}

/// The zone set in Windows answers for every year SYSTEMTIME can hold (from 1602, so local time
/// west of UTC is not in 1600), in whole quarter hours.
/// Under wine it is the host's zone, which `TZ` sets; when the run sets `TZ` to Los Angeles, the
/// changes of clocks must fall where the tz database has them.
#[test]
fn the_system_zone_answers_and_follows_its_rules() {
    let zone = SystemZone::current().expect("GetDynamicTimeZoneInformation");
    for t in (-11_612_937_600i64..32_503_680_000).step_by(86_400 * 97 + 3_607) {
        let (east, _) = zone.offset_at(t).unwrap_or_else(|| panic!("no offset at {t}"));
        assert!(east.abs() <= 14 * 3600 && east % 900 == 0, "{east} at {t}");
    }
    assert_eq!(zone.offset_at(-11_644_473_601), None, "before 1601");
    assert_eq!(zone.offset_at(253_402_300_800 * 4), None, "after 30827");
    if std::env::var_os("TZ").as_deref() == Some(OsStr::new("America/Los_Angeles")) {
        assert_eq!(zone.offset_at(LOS_ANGELES_SPRING - 1), Some((-8 * 3600, false)));
        assert_eq!(zone.offset_at(LOS_ANGELES_SPRING), Some((-7 * 3600, true)));
        assert_eq!(zone.offset_at(LOS_ANGELES_FALL - 1), Some((-7 * 3600, true)));
        assert_eq!(zone.offset_at(LOS_ANGELES_FALL), Some((-8 * 3600, false)));
        let system = Zone::System(zone);
        // glibc gives the same pair in this order: the gap leaves PST's offset as the next guess.
        assert_eq!(mktime(&system, &[(2026, 3, 8, 2, 30), (2026, 11, 1, 1, 30)]), [1_772_965_800, 1_793_525_400]);
    }
}

/// The public pair: local fields and back, for times that happen once.
#[test]
fn local_time_and_back() {
    for t in (0i64..4_000_000_000).step_by(3_456_789) {
        let local = local_time(t).expect("a local time");
        let back = local_to_epoch(
            i64::from(local.year),
            i64::from(local.month0) + 1,
            i64::from(local.day),
            i64::from(local.hour),
            i64::from(local.minute),
            i64::from(local.second),
        );
        // A time in the hour clocks repeat may come back as its twin, an hour away.
        let back = back.unwrap();
        assert!(back == t || (back - t).abs() == 3600, "{t} came back as {back}");
    }
    assert_eq!(local_to_epoch(i64::from(i32::MAX) + 1901, 1, 1, 0, 0, 0), None);
}

/// What a helper child of this test binary prints: one line, after `HELPER `.
fn helper(mode: &str) -> (std::process::Child, std::process::ChildStdout) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "platform::windows::tests::helper_process", "--nocapture", "--test-threads=1"])
        .env("LOUPE_PLATFORM_HELPER", mode)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the test binary starts again");
    let out = child.stdout.take().unwrap();
    (child, out)
}

fn helper_line(out: std::process::ChildStdout) -> Vec<u32> {
    use std::io::BufRead;
    let line = std::io::BufReader::new(out)
        .lines()
        .map_while(Result::ok)
        // libtest has already printed `test <name> ... ` on the same line.
        .find_map(|line| line.split_once("HELPER ").map(|(_, rest)| rest.to_owned()))
        .expect("the helper reports");
    line.split_whitespace().map(|n| n.parse().unwrap()).collect()
}

/// Not a test of its own: the child the tests below start. `parent` reports its parent and
/// ancestors; `orphan` starts a `sleep` child, reports its id and exits; `sleep` waits.
#[test]
fn helper_process() {
    match std::env::var("LOUPE_PLATFORM_HELPER").as_deref() {
        Ok("parent") => {
            // SAFETY: takes no arguments.
            let me = unsafe { GetCurrentProcessId() };
            let mut line = format!("HELPER {me} {}", parent_pid());
            for pid in loupe_ancestors() {
                line.push_str(&format!(" {pid}"));
            }
            println!("{line}");
        }
        Ok("orphan") => {
            let (child, _out) = helper("sleep");
            println!("HELPER {}", child.id());
            std::mem::forget(child);
        }
        Ok("sleep") => {
            println!("HELPER 0");
            std::thread::sleep(Duration::from_secs(30));
        }
        _ => {}
    }
}

#[test]
fn processes_answer_for_themselves_and_their_parent() {
    // SAFETY: takes no arguments.
    let me = unsafe { GetCurrentProcessId() };
    let all = processes();
    let (_, parent, image) = all.iter().find(|(pid, ..)| *pid == me).expect("this process is in the snapshot").clone();
    let stat = process_stat(me).expect("this process");
    assert!(image.to_ascii_lowercase().ends_with(".exe"), "{image}");
    assert_eq!(stat.comm, image[..image.len() - 4]);
    let started = stat.started_ms.expect("own start time");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as f64;
    assert!(started <= now && started > now - 3_600_000.0, "started {started}, now {now}");
    // Under wine the first Windows process has no parent (0); on Windows the test runner is it.
    if parent != 0 {
        assert_eq!(stat.ppid, parent);
        assert_eq!(parent_pid(), parent as i32);
        assert_eq!(process_alive(parent), ProcessAlive::Alive);
        assert_eq!(loupe_ancestors().first(), Some(&parent));
    }
    // A child of this process sees this process as its parent, alive, and first among its
    // ancestors.
    let (mut child, out) = helper("parent");
    let report = helper_line(out);
    child.wait().unwrap();
    assert_eq!(report[0], child.id());
    assert_eq!(report[1], me, "the child's parent_pid");
    assert_eq!(report[2], me, "the child's nearest ancestor");
    let mut unique = report[2..].to_vec();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), report.len() - 2);
    assert!(report.len() - 2 <= 16);
    assert_eq!(command_name("bash.EXE"), "bash");
    assert_eq!(command_name("T3 Code (Beta).exe"), "T3 Code (Beta)");
    assert_eq!(command_name("exe"), "exe");
}

#[test]
fn liveness_maps_kill_zero() {
    // SAFETY: takes no arguments.
    assert_eq!(process_alive(unsafe { GetCurrentProcessId() }), ProcessAlive::Alive);
    assert_eq!(process_alive(0), ProcessAlive::Stopped);
    // Ids are multiples of four; this one is never handed out.
    assert_eq!(process_alive(0xFFFF_FFF1), ProcessAlive::Stopped);
    assert_eq!(process_stat(0), None);
    // A child that has exited is stopped, though its handle (held by `Child`) keeps it listed.
    let mut child = std::process::Command::new("cmd.exe").args(["/c", "exit 259"]).spawn().expect("cmd.exe");
    let pid = child.id();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(259), "an exit code equal to STILL_ACTIVE");
    assert_eq!(process_alive(pid), ProcessAlive::Stopped);
    // Its parent is this process, which started before it.
    drop(child);
}

/// A process whose parent has exited reads as having none, where Linux reads init; while the
/// parent runs, its id is the parent's.
#[test]
fn a_parent_that_exits_is_reported_gone() {
    let (mut middle, out) = helper("orphan");
    let orphan = helper_line(out)[0];
    let while_running = process_stat(orphan).map(|stat| stat.ppid);
    middle.wait().unwrap();
    // `middle` still holds the ended process's handle; the id is free once it is dropped.
    let middle_id = middle.id();
    drop(middle);
    let stat = process_stat(orphan).expect("the orphan runs");
    let terminate = || {
        if let Ok(handle) = open_process(orphan, windows_sys::Win32::System::Threading::PROCESS_TERMINATE) {
            // SAFETY: a process this test started, stopped by its handle.
            unsafe { windows_sys::Win32::System::Threading::TerminateProcess(handle.0, 1) };
        }
    };
    terminate();
    // Read before the middle process could exit, unless it was very quick.
    if let Some(ppid) = while_running {
        assert!(ppid == middle_id || ppid == 0, "{ppid}");
    }
    assert_eq!(stat.ppid, 0);
}

/// `cargo test` gives the tests a pipe, not a console.
#[test]
fn a_pipe_has_no_terminal_size() {
    assert_eq!(terminal_size(), (None, None));
}

#[test]
fn a_link_nobody_handles_is_an_error() {
    let error = open_url("loupe-test-unregistered-scheme://nothing").unwrap_err();
    assert_eq!(error.raw_os_error(), Some(ERROR_NO_ASSOCIATION as i32), "{error:?}");
    assert!(!url_handler_registered("no scheme here"));
}

#[test]
fn file_keys_name_files_not_paths() {
    let dir = std::env::temp_dir().join(format!("loupe-platform-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let a = dir.join("a");
    let b = dir.join("b");
    std::fs::write(&a, b"one").unwrap();
    std::fs::write(&b, b"one").unwrap();
    let first = file_stamp(&a).unwrap();
    assert_eq!(first.size, 3);
    assert!(!first.directory);
    assert_eq!(file_stamp(&a).unwrap(), first);
    assert_ne!(file_stamp(&b).unwrap().key, first.key);
    // A second name for the file, and a rename, keep the key.
    std::fs::hard_link(&a, dir.join("link")).unwrap();
    assert_eq!(file_stamp(&dir.join("link")).unwrap().key, first.key);
    std::fs::rename(&a, dir.join("moved")).unwrap();
    assert_eq!(file_stamp(&dir.join("moved")).unwrap().key, first.key);
    // A file put in its place by rename is another file.
    std::fs::rename(&b, &a).unwrap();
    assert_ne!(file_stamp(&a).unwrap().key, first.key);
    // Writing changes the size and the times, not the key.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(dir.join("moved"), b"three").unwrap();
    let written = file_stamp(&dir.join("moved")).unwrap();
    assert_eq!((written.key, written.size), (first.key, 5));
    assert!(written.modified > first.modified, "{written:?} {first:?}");
    // An open handle names the same file as its path.
    let open = std::fs::File::open(dir.join("moved")).unwrap();
    use std::os::windows::io::AsRawHandle;
    // SAFETY: `open` is alive for the call.
    assert_eq!(unsafe { handle_key(open.as_raw_handle()) }.unwrap(), first.key);
    drop(open);
    assert!(file_stamp(&dir).unwrap().directory);
    assert_eq!(file_stamp(&dir.join("missing")).unwrap_err().kind(), io::ErrorKind::NotFound);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn sqlite_paths_are_full_paths_without_the_verbatim_prefix() {
    let full = sqlite_path(Path::new(r"some\.\db.sqlite")).unwrap();
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(full, cwd.join("some").join("db.sqlite"));
    assert!(!full.as_os_str().to_string_lossy().starts_with(r"\\?\"));
}

#[test]
fn home_comes_from_the_profile() {
    let profile = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty());
    if let Some(profile) = profile {
        assert_eq!(crate::platform::home_dir(), Some(profile));
    }
    let _: Option<OsString> = crate::platform::windows_home_from(&|_| None);
}

/// With no T3 window anywhere the watcher says nothing, and stops at once.
#[test]
fn the_focus_watcher_starts_and_stops() {
    let (tx, rx) = mpsc::channel();
    let mut watcher = FocusWatcher::start(PathBuf::new(), tx).expect("the hooks install");
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    watcher.stop();
    watcher.stop();
}

/// Windows of this process stand in for T3's: shown, renamed, activated and destroyed, the
/// watcher follows them as the Linux test follows Hyprland's events.
///
/// Ignored by default: GitHub's hosted Windows runners have no signed-in desktop, and the
/// window never reaches the foreground there. Run it on a Windows desktop with
/// `cargo test -p loupe-core the_focus_watcher_follows_t3_windows -- --ignored`.
#[test]
#[ignore = "needs a signed-in Windows desktop; hosted runners never bring the window forward"]
fn the_focus_watcher_follows_t3_windows() {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::{
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SW_SHOW,
            SetForegroundWindow, SetWindowTextW, ShowWindow, TranslateMessage, WS_OVERLAPPEDWINDOW,
        },
    };
    fn mine(pid: u32) -> bool {
        // SAFETY: takes no arguments.
        pid == unsafe { GetCurrentProcessId() }
    }
    let w = |text: &str| -> Vec<u16> { text.encode_utf16().chain(Some(0)).collect() };
    // Pump this thread's messages while waiting: the watcher reads the titles of these windows,
    // which for a window of its own process means a message to this thread.
    let next = |rx: &mpsc::Receiver<Option<String>>, step: &str, windows: &[HWND]| -> Option<String> {
        let start = std::time::Instant::now();
        loop {
            // SAFETY: all-zero is a valid MSG.
            let mut message: MSG = unsafe { std::mem::zeroed() };
            // SAFETY: dispatches this thread's own messages.
            while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            if let Ok(title) = rx.try_recv() {
                return title;
            }
            if start.elapsed() >= Duration::from_secs(5) {
                use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindowVisible};
                // SAFETY: plain queries on window handles.
                let visible: Vec<bool> = windows.iter().map(|&w| unsafe { IsWindowVisible(w) } != 0).collect();
                let foreground = unsafe { GetForegroundWindow() };
                panic!("{step}: no title arrived; visible {visible:?}; foreground {foreground:?}; windows {windows:?}");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // A system class, so nothing needs registering.
    let class = w("STATIC");
    let create = |title: &str| {
        let title = w(title);
        // SAFETY: a system class; the strings outlive the call.
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                200,
                100,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        assert!(!window.is_null(), "{}", io::Error::last_os_error());
        window
    };
    let (tx, rx) = mpsc::channel();
    let mut watcher = FocusWatcher::start_with(tx, mine, false).expect("the hooks install");
    let one = create("p / One");
    // SAFETY: windows created on this thread. A process's first ShowWindow uses the show state
    // its launcher passed (STARTUPINFO) instead of the argument, and a CI runner starts tests
    // hidden; the second call shows the window (ShowWindow, Microsoft's documentation).
    unsafe {
        ShowWindow(one, SW_SHOW);
        ShowWindow(one, SW_SHOW);
    }
    assert_eq!(next(&rx, "show one", &[one]).as_deref(), Some("p / One"));
    // SAFETY: as above.
    unsafe { SetWindowTextW(one, w("p / One, renamed").as_ptr()) };
    assert_eq!(next(&rx, "rename one", &[one]).as_deref(), Some("p / One, renamed"));
    let two = create("p / Two");
    // SAFETY: as above.
    unsafe {
        ShowWindow(two, SW_SHOW);
        SetForegroundWindow(two);
    }
    assert_eq!(next(&rx, "show two", &[one, two]).as_deref(), Some("p / Two"));
    // SAFETY: as above.
    unsafe { DestroyWindow(two) };
    assert_eq!(next(&rx, "destroy two", &[one]).as_deref(), Some("p / One, renamed"));
    // SAFETY: as above.
    unsafe { DestroyWindow(one) };
    assert_eq!(next(&rx, "destroy one", &[]), None);
    watcher.stop();
}

