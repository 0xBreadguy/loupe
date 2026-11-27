//! Windows presenter proof under ConPTY, with an isolated console and synthetic data.
//! Build the workspace binaries first, then run `cargo test --release -p loupe-term --test conpty`.
#![cfg(windows)]

#[path = "conpty/screen.rs"]
mod screen;

use loupe_core::{
    cluster::lay_out,
    model::State,
    terminal::{Canvas, Cell},
    ui::draw_grid,
};
use loupe_term::Screen;
use screen::Terminal;
use std::{
    ffi::{OsStr, OsString, c_void},
    fmt::Write as _,
    fs::{self, File},
    io::{self, Read, Write},
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_BROKEN_PIPE, ERROR_NO_DATA, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Globalization::CP_UTF8,
    System::{Console::*, Pipes::CreatePipe, Threading::*},
};

const WIDE: (i16, i16) = (233, 55);
const STEP: Duration = Duration::from_secs(6);
const QUIET: Duration = Duration::from_millis(150);

fn checked(ok: i32, api: &str) {
    assert_ne!(ok, 0, "{api}: {}", io::Error::last_os_error());
}

fn checked_hr(hr: i32, api: &str) {
    assert!(hr >= 0, "{api} failed with HRESULT {hr:#010x}");
}

fn coord((w, h): (i16, i16)) -> COORD {
    COORD { X: w, Y: h }
}

fn pipe() -> (File, File) {
    let (mut read, mut write) = (null_mut(), null_mut());
    checked(
        unsafe { CreatePipe(&mut read, &mut write, null(), 0) },
        "CreatePipe",
    );
    // CreatePipe returned two owned, non-inheritable handles.
    unsafe { (File::from_raw_handle(read), File::from_raw_handle(write)) }
}

fn term_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_loupe-term"))
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../checks/fixtures/demo.json")
}

fn snapshot_args() -> [OsString; 2] {
    ["--snapshot".into(), fixture().into_os_string()]
}

fn ascii_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new(console: HPCON) -> Self {
        let mut bytes = 0;
        // Size query first, then an aligned buffer that stays alive through CreateProcessW.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        assert!(
            bytes > 0,
            "InitializeProcThreadAttributeList: size query failed"
        );
        let mut storage = vec![0; bytes.div_ceil(size_of::<usize>())];
        checked(
            unsafe {
                InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 1, 0, &mut bytes)
            },
            "InitializeProcThreadAttributeList",
        );
        let mut attrs = Self(storage);
        // The pseudoconsole attribute takes the HPCON value directly, per Microsoft's
        // CreatePseudoConsole sample, while most attributes take a pointer to their value.
        checked(
            unsafe {
                UpdateProcThreadAttribute(
                    attrs.as_mut_ptr(),
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    console as *const c_void,
                    size_of_val(&console),
                    null_mut(),
                    null(),
                )
            },
            "UpdateProcThreadAttribute(PSEUDOCONSOLE)",
        );
        attrs
    }

    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.0.as_mut_ptr().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.as_mut_ptr()) };
    }
}

struct Process(OwnedHandle);

impl Process {
    fn spawn(console: HPCON, exe: &OsStr, args: &[OsString]) -> Self {
        // https://learn.microsoft.com/windows/console/creating-a-pseudoconsole-session
        let mut attrs = Attributes::new(console);
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // As in Windows Terminal's _LaunchAttachedClient, leave the three handles null and
        // set STARTF_USESTDHANDLES so redirected handles from the test runner can't leak in.
        // https://github.com/microsoft/terminal/blob/main/src/cascadia/TerminalConnection/ConptyConnection.cpp
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.lpAttributeList = attrs.as_mut_ptr();
        let application: Vec<u16> = exe.encode_wide().chain([0]).collect();
        // Arguments here are switches, test names and file paths. None can contain quotes
        // or end with a directory separator. No shell is involved.
        let mut command = Vec::new();
        for arg in std::iter::once(exe).chain(args.iter().map(OsString::as_os_str)) {
            let wide: Vec<_> = arg.encode_wide().collect();
            assert!(!wide.contains(&34) && wide.last() != Some(&92));
            command.push(34);
            command.extend(wide);
            command.extend([34, 32]);
        }
        *command.last_mut().unwrap() = 0;
        let mut process = PROCESS_INFORMATION::default();
        checked(
            unsafe {
                CreateProcessW(
                    application.as_ptr(),
                    command.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT,
                    null(),
                    null(),
                    &startup.StartupInfo,
                    &mut process,
                )
            },
            "CreateProcessW in ConPTY",
        );
        unsafe {
            drop(OwnedHandle::from_raw_handle(process.hThread));
            Self(OwnedHandle::from_raw_handle(process.hProcess))
        }
    }

    fn code(&self) -> Option<u32> {
        let handle = self.0.as_raw_handle();
        match unsafe { WaitForSingleObject(handle, 0) } {
            WAIT_TIMEOUT => None,
            WAIT_OBJECT_0 => {
                let mut code = 0;
                checked(
                    unsafe { GetExitCodeProcess(handle, &mut code) },
                    "GetExitCodeProcess",
                );
                Some(code)
            }
            _ => panic!("WaitForSingleObject: {}", io::Error::last_os_error()),
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) } == WAIT_TIMEOUT {
            unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
        }
    }
}

struct PseudoConsole(HPCON);

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        // The reader continues to drain through teardown, including on older Windows builds
        // where ClosePseudoConsole waits for the renderer's final write.
        // https://learn.microsoft.com/windows/console/closepseudoconsole
        unsafe { ClosePseudoConsole(self.0) };
    }
}

type Input = Arc<Mutex<File>>;

fn read_output(
    mut output: File,
    input: Input,
    win32_keys: Arc<AtomicBool>,
    sender: mpsc::Sender<io::Result<Vec<u8>>>,
) -> io::Result<()> {
    let mut buf = [0; 8192];
    let mut tail = [0; 8];
    loop {
        let n = match output.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if matches!(e.raw_os_error(), Some(code) if code == ERROR_BROKEN_PIPE as i32 || code == ERROR_NO_DATA as i32) =>
            {
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        for &byte in &buf[..n] {
            tail.rotate_left(1);
            tail[7] = byte;
            // INHERIT_CURSOR can stall child startup until this report is answered. Recent
            // conhost also asks for DA1 and may wait for it after asking for the cursor.
            // https://github.com/microsoft/terminal/blob/main/src/host/VtIo.cpp
            if tail.ends_with(b"\x1b[6n") {
                input.lock().unwrap().write_all(b"\x1b[1;1R")?;
            } else if tail.ends_with(b"\x1b[c") {
                input.lock().unwrap().write_all(b"\x1b[?62;22c")?;
            } else if &tail == b"\x1b[?9001h" {
                win32_keys.store(true, Ordering::Relaxed);
            }
        }
        // Drain until EOF even if the test has already dropped its receiver.
        let _ = sender.send(Ok(buf[..n].to_vec()));
    }
}

struct Session {
    child: Process,
    console: PseudoConsole,
    input: Input,
    output: Receiver<io::Result<Vec<u8>>>,
    win32_keys: Arc<AtomicBool>,
    terminal: Terminal,
    tail: Vec<u8>,
    bytes: usize,
    last_output: Instant,
}

impl Session {
    fn new(size: (i16, i16), exe: PathBuf, args: &[OsString], flags: u32) -> Self {
        let (read_input, write_input) = pipe();
        let (read_output_pipe, write_output) = pipe();
        let input = Arc::new(Mutex::new(write_input));
        let win32_keys = Arc::new(AtomicBool::new(false));
        let (send, output) = mpsc::channel();
        let input_copy = Arc::clone(&input);
        let keys_copy = Arc::clone(&win32_keys);
        thread::spawn(move || {
            if let Err(e) = read_output(read_output_pipe, input_copy, keys_copy, send.clone()) {
                let _ = send.send(Err(e));
            }
        });
        let mut handle: HPCON = 0;
        checked_hr(
            unsafe {
                CreatePseudoConsole(
                    coord(size),
                    read_input.as_raw_handle(),
                    write_output.as_raw_handle(),
                    flags,
                    &mut handle,
                )
            },
            "CreatePseudoConsole",
        );
        let console = PseudoConsole(handle);
        // ConPTY holds its own ends. Keeping extra copies would mask pipe closure.
        drop((read_input, write_output));
        let exe = exe
            .canonicalize()
            .unwrap_or_else(|e| panic!("{}: {e}", exe.display()));
        let child = Process::spawn(console.0, exe.as_os_str(), args);
        Self {
            child,
            console,
            input,
            output,
            win32_keys,
            terminal: Terminal::new(size.0 as usize, size.1 as usize),
            tail: Vec::new(),
            bytes: 0,
            last_output: Instant::now(),
        }
    }

    fn snapshot(size: (i16, i16)) -> Self {
        Self::new(size, term_bin(), &snapshot_args(), 0)
    }

    fn demo(size: (i16, i16)) -> Self {
        Self::new(
            size,
            term_bin(),
            &ascii_args(&["--demo", "--calm", "--theme", "frontier"]),
            0,
        )
    }

    fn send(&self, bytes: &[u8]) {
        self.input
            .lock()
            .unwrap()
            .write_all(bytes)
            .unwrap_or_else(|e| panic!("ConPTY input {bytes:?}: {e}\n{}", self.stream()));
    }

    fn escape(&self) {
        // Win32 input mode is optional for the host. Opt into it for the otherwise ambiguous
        // lone Esc, and use ordinary VT for printable keys, arrows and SGR mouse.
        // https://github.com/microsoft/terminal/blob/main/src/terminal/parser/InputStateMachineEngine.cpp
        if self.win32_keys.load(Ordering::Relaxed) {
            self.send(b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_");
        } else {
            self.send(b"\x1b");
        }
    }

    fn resize(&mut self, size: (i16, i16)) {
        self.terminal.resize(size.0 as usize, size.1 as usize);
        checked_hr(
            unsafe { ResizePseudoConsole(self.console.0, coord(size)) },
            "ResizePseudoConsole",
        );
    }

    fn pump(&mut self) -> bool {
        match self.output.recv_timeout(Duration::from_millis(20)) {
            Ok(Ok(bytes)) => {
                self.last_output = Instant::now();
                self.bytes += bytes.len();
                self.terminal.apply(&bytes);
                self.tail.extend(bytes);
                if self.tail.len() > 2048 {
                    self.tail.drain(..self.tail.len() - 2048);
                }
                true
            }
            Ok(Err(e)) => panic!("ConPTY read: {e}\n{}", self.stream()),
            Err(RecvTimeoutError::Timeout) => true,
            Err(RecvTimeoutError::Disconnected) => false,
        }
    }

    fn stream(&self) -> String {
        format!(
            "ConPTY output: {} bytes; child exit code {:?}; tail {:?}",
            self.bytes,
            self.child.code(),
            String::from_utf8_lossy(&self.tail)
        )
    }

    fn until(&mut self, mut ready: impl FnMut(&Screen) -> bool) {
        let deadline = Instant::now() + STEP;
        while self.pump() && self.child.code().is_none() && Instant::now() < deadline {
            if self.last_output.elapsed() >= QUIET && ready(self.terminal.screen()) {
                return;
            }
        }
    }

    fn frame(&mut self, step: &str, want: &Canvas) {
        self.until(|screen| conpty_cells_match(screen, want).is_ok());
        let screen = self.terminal.screen();
        if let Err(first) = conpty_cells_match(screen, want) {
            let laid = lay_out(want, screen.method);
            let actual = rows(screen);
            let mut diff = String::new();
            for (y, row) in actual.iter().enumerate() {
                let range = y * laid.w..(y + 1) * laid.w;
                let expected: String = range.clone().filter_map(|i| laid.cell_text(i)).collect();
                writeln!(
                    diff,
                    "{:02} actual   |{}|\n   expected |{}|",
                    y + 1,
                    row,
                    expected
                )
                .unwrap();
                if let Some(i) = range.into_iter().find(|&i| {
                    let cell = &screen.cells[i];
                    let expected = laid.cells[i];
                    cell_differs(cell, laid.cell_text(i).as_deref().unwrap_or(""), expected)
                }) {
                    writeln!(
                        diff,
                        "   first differing cell at column {}: {:?} versus {:?} {:?}",
                        i % laid.w + 1,
                        screen.cells[i],
                        laid.cell_text(i),
                        laid.cells[i]
                    )
                    .unwrap();
                }
            }
            panic!("{step}: {first}\n{diff}{}", self.stream());
        }
        assert!(
            self.child.code().is_none(),
            "{step}: Loupe exited\n{}",
            self.stream()
        );
        assert!(
            self.last_output.elapsed() >= QUIET,
            "{step}: output never settled\n{}",
            self.stream()
        );
    }

    fn view(&mut self, step: &str, predicate: impl Fn(&[String]) -> bool) {
        self.until(|screen| predicate(&rows(screen)));
        let actual = rows(self.terminal.screen());
        assert!(
            self.child.code().is_none()
                && self.last_output.elapsed() >= QUIET
                && predicate(&actual),
            "{step}:\n{}\n{}",
            actual.join("\n"),
            self.stream(),
        );
    }

    fn finish(&mut self, expected: u32) {
        let deadline = Instant::now() + STEP;
        loop {
            if let Some(code) = self.child.code() {
                let exited = Instant::now();
                while Instant::now() < deadline
                    && self.pump()
                    && self.last_output.max(exited).elapsed() < QUIET
                {}
                assert_eq!(code, expected, "process exit code\n{}", self.stream());
                return;
            }
            assert!(
                Instant::now() < deadline,
                "process did not exit\n{}",
                self.stream()
            );
            self.pump();
        }
    }

    fn quit(&mut self) {
        self.send(b"q");
        self.finish(0);
    }
}

fn rows(screen: &Screen) -> Vec<String> {
    screen
        .cells
        .chunks(screen.w)
        .map(|row| row.iter().map(|cell| cell.text.as_str()).collect())
        .collect()
}

fn frame_json(size: (i16, i16), actions: &str) -> Canvas {
    let exe = term_bin().with_file_name("loupe-core.exe");
    let out = Command::new(&exe)
        .args(snapshot_args())
        .args([
            "--grid",
            &format!("{}x{}", size.0, size.1),
            "--frame-json",
            "--actions",
            actions,
        ])
        .output()
        .unwrap_or_else(|e| {
            panic!(
                "build the workspace first to provide {}: {e}",
                exe.display()
            )
        });
    assert!(
        out.status.success(),
        "--frame-json: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let frame: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut canvas = Canvas::new(size.0 as usize, size.1 as usize);
    assert_eq!(
        (frame["w"].as_u64(), frame["h"].as_u64()),
        (Some(size.0 as u64), Some(size.1 as u64))
    );
    let [ch, fg, bg, at] = ["ch", "fg", "bg", "at"].map(|key| frame[key].as_array().unwrap());
    for (i, cell) in canvas.cells.iter_mut().enumerate() {
        *cell = Cell {
            ch: char::from_u32(ch[i].as_u64().unwrap() as u32).unwrap(),
            fg: fg[i].as_u64().unwrap() as u32,
            bg: bg[i].as_u64().unwrap() as u32,
            bold: at[i].as_u64().unwrap() != 0,
        };
    }
    canvas
}

fn keys_and_resize() {
    // Exercise the startup DSR path as well as the standard sessions used by the other cases.
    let mut pty = Session::new(
        WIDE,
        term_bin(),
        &snapshot_args(),
        PSEUDOCONSOLE_INHERIT_CURSOR,
    );
    pty.frame("initial snapshot", &frame_json(WIDE, ""));
    let bytes = pty.bytes;
    let deadline = Instant::now() + Duration::from_millis(200);
    while Instant::now() < deadline {
        assert!(pty.pump(), "console disconnected while idle");
    }
    assert_eq!(pty.bytes, bytes, "a calm fixed snapshot kept writing");

    pty.send(b"j");
    pty.frame("after j", &frame_json(WIDE, "j"));
    pty.send(b"\x1b[A");
    pty.frame("after Up", &frame_json(WIDE, "j,up"));
    pty.send(b"j");
    pty.frame("after j again", &frame_json(WIDE, "j,up,j"));
    let smaller = (80, 24);
    pty.resize(smaller);
    pty.frame("after shrinking", &frame_json(smaller, "j,up,j"));
    pty.resize(WIDE);
    pty.frame("after growing", &frame_json(WIDE, "j,up,j"));
    pty.quit();
}

fn snapshot_state() -> State {
    State::new(serde_json::from_slice(&fs::read(fixture()).unwrap()).unwrap())
}

fn mouse(pty: &Session, button: u8, x: i32, y: i32, end: char) {
    pty.send(format!("\x1b[<{button};{};{}{end}", x + 1, y + 1).as_bytes());
}

fn mouse_frames() {
    let state = snapshot_state();
    let (_, surface) = draw_grid(&state, WIDE.0 as usize, WIDE.1 as usize, &state.palette);
    let hit = surface
        .hits
        .iter()
        .rev()
        .find(|hit| {
            !hit.earlier
                && hit.rect.w > 0
                && Some(&hit.id) != state.selected.as_ref()
                && !surface.needs_you.contains(hit.rect.x, hit.rect.y)
        })
        .expect("fixture has a second clickable row");

    let mut pty = Session::snapshot(WIDE);
    pty.frame("before click", &frame_json(WIDE, ""));
    mouse(&pty, 0, hit.rect.x, hit.rect.y, 'M');
    mouse(&pty, 0, hit.rect.x, hit.rect.y, 'm');
    pty.frame(
        "after click",
        &frame_json(WIDE, &format!("pick:{}", hit.id)),
    );
    pty.quit();

    let mut pty = Session::snapshot(WIDE);
    pty.frame("before wheel", &frame_json(WIDE, ""));
    let outside = (0..i32::from(WIDE.1))
        .flat_map(|y| (0..i32::from(WIDE.0)).map(move |x| (x, y)))
        .find(|&(x, y)| !surface.detail.contains(x, y))
        .unwrap();
    mouse(&pty, 65, outside.0, outside.1, 'M');
    pty.frame("wheel over the board", &frame_json(WIDE, "down"));
    pty.quit();

    let (size, mut state) = [24i16, 20, 16, 12]
        .into_iter()
        .find_map(|h| {
            let mut state = snapshot_state();
            state.action("?");
            let (_, surface) = draw_grid(&state, 80, h as usize, &state.palette);
            (surface.help_max >= 3).then_some(((80, h), state))
        })
        .expect("fixture help scrolls");
    let mut pty = Session::snapshot(size);
    pty.frame("before opening help", &frame_json(size, ""));
    pty.send(b"?");
    pty.frame("help opened", &frame_json(size, "?"));
    mouse(&pty, 65, 1, 1, 'M');
    state.help_scroll = 3;
    let (help, _) = draw_grid(&state, size.0 as usize, size.1 as usize, &state.palette);
    pty.frame("wheel over help", &help);
    pty.escape();
    pty.frame("escape closes help", &frame_json(size, ""));
    pty.quit();

    let (size, mut state, detail, limit) =
        [55i16, 40, 30, 24, 18, 12]
            .into_iter()
            .find_map(|h| {
                let state = snapshot_state();
                let (_, surface) = draw_grid(&state, WIDE.0 as usize, h as usize, &state.palette);
                (surface.detail_max > 0 && surface.detail.w > 0 && surface.detail.h > 0)
                    .then_some(((WIDE.0, h), state, surface.detail, surface.detail_max))
            })
            .expect("fixture detail scrolls");
    let mut pty = Session::snapshot(size);
    pty.frame("before detail scroll", &frame_json(size, ""));
    mouse(&pty, 65, detail.x + detail.w / 2, detail.y, 'M');
    state.detail_scroll = 3.min(limit);
    let (details, _) = draw_grid(&state, size.0 as usize, size.1 as usize, &state.palette);
    pty.frame("wheel over detail", &details);
    pty.quit();
}

/// `loupe_term::cells_match`, except that a blank cell is compared on its text, background
/// and nothing else. ConPTY repaints runs of spaces with erase-character (ECH) and erase-line
/// sequences, which carry only the background (microsoft/terminal, src/renderer/vt/paint.cpp,
/// `_PaintBufferLineHelper`), so a space's foreground and weight never reach the host. Neither
/// is visible. Every non-blank cell is compared exactly as on Unix.
fn conpty_cells_match(screen: &Screen, canvas: &Canvas) -> Result<(), String> {
    let laid = lay_out(canvas, screen.method);
    if screen.w != laid.w || screen.h != laid.h {
        return Err(format!("size {}x{} != {}x{}", screen.w, screen.h, laid.w, laid.h));
    }
    for (i, got) in screen.cells.iter().enumerate() {
        let text = laid.cell_text(i).map(|t| t.into_owned()).unwrap_or_default();
        if cell_differs(got, &text, laid.cells[i]) {
            let (x, y) = (i % laid.w, i / laid.w);
            return Err(format!("cell {x},{y}: got {got:?} want {text:?} {:?}", laid.cells[i]));
        }
    }
    Ok(())
}

fn cell_differs(got: &loupe_term::ScreenCell, text: &str, want: loupe_core::cluster::LaidCell) -> bool {
    if got.text != text || got.bg != want.bg {
        return true;
    }
    let blank = text.is_empty() || text == " ";
    !blank && (got.fg != want.fg || got.bold != want.bold)
}

fn contains(rows: &[String], text: &str) -> bool {
    rows.iter().any(|row| row.contains(text))
}

fn dashboard(rows: &[String]) -> bool {
    rows[0].contains("DEMO")
        && rows.iter().any(|row| row.starts_with(" AGENTS"))
        && !contains(rows, "Loupe · help")
        && contains(rows, "demo data · made up")
}

fn demo_views() {
    let mut pty = Session::demo((120, 40));
    pty.view("demo Live in the T3 sidebar", |r| {
        dashboard(r) && r[0].contains("T3 sidebar") && contains(r, "s storage")
    });

    pty.send(b"?");
    pty.view("Live help", |r| {
        // At 120 columns the help lays out in two columns and ends this line with an
        // ellipsis; pty.rs checks the whole phrase at 80 columns.
        contains(r, "storage: disk use by pro")
    });
    pty.escape();
    pty.view("close Live help", dashboard);
    pty.send(b"M");
    pty.view("Live handoff preview", |r| {
        contains(r, "Demo: would queue a message")
    });
    pty.escape();
    pty.view("dismiss Live handoff", |r| {
        dashboard(r) && !contains(r, "would queue")
    });

    pty.send(b"w");
    pty.view("Trace", |r| {
        r[0].contains("TRACE") && contains(r, "f diagnose")
    });
    pty.send(b"f");
    pty.view("Trace handoff preview", |r| {
        contains(r, "Demo: would start a T3 thread (diagnose trace)")
    });
    pty.escape();
    pty.resize((59, 16));
    pty.view("Trace too narrow", |r| {
        contains(r, "60 × 16") && contains(r, "w back")
    });
    pty.resize((60, 16));
    pty.view("Trace at its floor", |r| r[0].contains("TRACE"));
    pty.resize((60, 15));
    pty.view("Trace too short", |r| contains(r, "60 × 16"));
    pty.escape();
    pty.view("return to Live from the Trace notice", dashboard);

    pty.send(b"s");
    pty.view("Storage", |r| {
        r[0].contains("STORAGE") && contains(r, "folders · scan")
    });
    pty.send(b"?");
    pty.view("Storage help", |r| contains(r, "STORAGE HELP"));
    pty.escape();
    pty.view("close Storage help", |r| {
        r[0].contains("STORAGE") && !contains(r, "STORAGE HELP")
    });
    pty.resize((48, 14));
    pty.view("Storage at its floor", |r| r[0].contains("STORAGE"));
    pty.resize((47, 14));
    pty.view("Storage too narrow", |r| {
        contains(r, "48 × 14") && contains(r, "s back")
    });
    pty.send(b"s");
    pty.view("Live too narrow", |r| {
        contains(r, "48 × 14") && !contains(r, "s back")
    });
    pty.resize((55, 24));
    pty.view("narrow Live", dashboard);

    pty.send(b"i");
    pty.view("demo Recap settled", |r| {
        r[0].contains("RECAP") && contains(r, "made up")
    });
    pty.send(b"\x1b[C");
    pty.view("Recap last week", |r| {
        r[1].contains("last week") && contains(r, "made up")
    });
    pty.send(b"\t");
    pty.view("demo Tools settled", |r| {
        r[0].contains("TOOLS") && r[1].contains("last week") && contains(r, "made up")
    });
    pty.send(b"\x1b[F");
    pty.view("Tools at the end", |r| {
        // The scroll marks, not the words: the Tools list itself has a "21 more" row.
        contains(r, "▲") && contains(r, "above") && !contains(r, "▼")
    });
    mouse(&pty, 64, 19, 11, 'M');
    pty.view("Tools wheel scroll", |r| {
        contains(r, "above") && contains(r, "more")
    });
    pty.send(b"r");
    pty.view("Tools refreshed", |r| {
        r[0].contains("TOOLS") && contains(r, "made up")
    });
    pty.send(b"\x1b[Z");
    pty.view("Shift-Tab back to Recap", |r| {
        r[0].contains("RECAP") && r[1].contains("last week")
    });
    pty.send(b"?");
    pty.view("Insights help", |r| contains(r, "INSIGHTS HELP"));
    pty.escape();
    pty.view("close Insights help", |r| {
        r[0].contains("RECAP") && !contains(r, "INSIGHTS HELP")
    });
    pty.escape();
    pty.view("close Insights", |r| {
        r[0].contains("Loupe") && !r[0].contains("RECAP")
    });

    pty.resize((120, 40));
    pty.view("wide Live", dashboard);
    pty.send(b"e");
    pty.view("Telemetry", |r| contains(r, "TELEMETRY STREAMS"));
    pty.send(b"\t");
    pty.view("Telemetry Sources", |r| {
        contains(r, "LOCAL SOURCES INSPECTED")
    });
    pty.send(b"\t");
    pty.view("back to Telemetry", |r| contains(r, "TELEMETRY STREAMS"));
    pty.send(b"?");
    pty.view("Telemetry help", |r| contains(r, "TELEMETRY HELP"));
    pty.escape();
    pty.view("close Telemetry help", |r| {
        contains(r, "TELEMETRY STREAMS") && !contains(r, "TELEMETRY HELP")
    });
    pty.send(b"e");
    pty.view("return to Live", dashboard);
    pty.quit();
}

#[derive(Debug, PartialEq, Eq)]
struct ConsoleState {
    input: u32,
    output: u32,
    input_cp: u32,
    output_cp: u32,
}

fn console_state(input: HANDLE, output: HANDLE) -> ConsoleState {
    let mut state = ConsoleState {
        input: 0,
        output: 0,
        input_cp: unsafe { GetConsoleCP() },
        output_cp: unsafe { GetConsoleOutputCP() },
    };
    checked(
        unsafe { GetConsoleMode(input, &mut state.input) },
        "GetConsoleMode(input)",
    );
    checked(
        unsafe { GetConsoleMode(output, &mut state.output) },
        "GetConsoleMode(output)",
    );
    assert!(state.input_cp != 0 && state.output_cp != 0, "{state:?}");
    state
}

fn seed_console(input: HANDLE, output: HANDLE) -> ConsoleState {
    let state = ConsoleState {
        input: ENABLE_LINE_INPUT
            | ENABLE_ECHO_INPUT
            | ENABLE_PROCESSED_INPUT
            | ENABLE_EXTENDED_FLAGS,
        output: ENABLE_PROCESSED_OUTPUT | ENABLE_WRAP_AT_EOL_OUTPUT,
        input_cp: 437,
        output_cp: 1252,
    };
    checked(
        unsafe { SetConsoleMode(input, state.input) },
        "SetConsoleMode(input)",
    );
    checked(
        unsafe { SetConsoleMode(output, state.output) },
        "SetConsoleMode(output)",
    );
    checked(unsafe { SetConsoleCP(state.input_cp) }, "SetConsoleCP");
    checked(
        unsafe { SetConsoleOutputCP(state.output_cp) },
        "SetConsoleOutputCP",
    );
    assert_eq!(console_state(input, output), state, "seeded console");
    state
}

fn wait_child(child: &mut Child, label: &str, timeout: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("{label}: timed out after {timeout:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn control_request() -> PathBuf {
    PathBuf::from(std::env::var_os("T3CODE_HOME").unwrap()).with_file_name("ctrl-c")
}

#[test]
#[ignore = "launched inside the isolated pseudoconsole by the restoration test"]
fn restoration_probe() {
    let Some(kind) = std::env::var("LOUPE_CONPTY_RESTORE").ok() else {
        return;
    };
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let output = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    let before = seed_console(input, output);
    checked(
        unsafe { SetConsoleCtrlHandler(None, 0) },
        "enable Ctrl+C in child",
    );
    let mut command = Command::new(term_bin());
    command.args(snapshot_args());
    if kind == "panic" {
        command.env("T3_TERM_PANIC", "1");
    }
    let mut child = command
        .spawn()
        .expect("spawn loupe-term in the probe console");

    if kind != "panic" {
        // Check that the presenter actually switched away from the seeded values. This makes
        // the restoration test fail even if a future presenter skips entering raw mode.
        let deadline = Instant::now() + STEP;
        loop {
            let active = console_state(input, output);
            if active.input & ENABLE_VIRTUAL_TERMINAL_INPUT != 0
                && active.input & (ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT)
                    == 0
                && active.output
                    & (ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN)
                    == ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN
                && active.input_cp == CP_UTF8
                && active.output_cp == CP_UTF8
            {
                // The presenter installs its control handler before entering raw mode.
                // The host can exercise shutdown independently of frame parity.
                fs::write(
                    control_request().with_extension("ready"),
                    format!("{active:?}"),
                )
                .unwrap();
                break;
            }
            assert!(
                child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "{kind}: console never entered raw mode, got {active:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    if kind == "event" {
        let deadline = Instant::now() + STEP;
        while !control_request().is_file() {
            assert!(
                Instant::now() < deadline,
                "host did not ask for CTRL_C_EVENT"
            );
            thread::sleep(Duration::from_millis(10));
        }
        // CTRL_C_EVENT cannot be targeted to a nonzero process group. Check the isolated
        // console membership and opt only this probe out (after the child inherited its flag).
        // https://learn.microsoft.com/windows/console/generateconsolectrlevent
        let mut attached = [0; 3];
        let n = unsafe { GetConsoleProcessList(attached.as_mut_ptr(), attached.len() as u32) };
        assert_eq!(n, 2, "unexpected console membership: {attached:?}");
        assert!(attached.contains(&child.id()) && attached.contains(&std::process::id()));
        checked(
            unsafe { SetConsoleCtrlHandler(None, 1) },
            "ignore Ctrl+C in probe",
        );
        checked(
            unsafe { GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) },
            "GenerateConsoleCtrlEvent",
        );
    }
    let status = wait_child(&mut child, "Loupe in restoration probe", STEP);
    assert_eq!(status.code(), Some(if kind == "panic" { 101 } else { 0 }));
    assert_eq!(
        console_state(input, output),
        before,
        "{kind}: console was not restored"
    );
}

fn restoration(kind: &str) {
    let mut pty = Session::new(
        WIDE,
        std::env::current_exe().unwrap(),
        &ascii_args(&["--exact", "restoration_probe", "--ignored", "--nocapture"]),
        0,
    );
    if kind != "panic" {
        let deadline = Instant::now() + STEP;
        while !control_request().with_extension("ready").is_file() {
            assert!(
                pty.child.code().is_none() && Instant::now() < deadline,
                "ready notification did not arrive\n{}",
                pty.stream()
            );
            pty.pump();
        }
        match kind {
            "q" => pty.send(b"q"),
            "raw" => pty.send(b"\x03"),
            "event" => fs::write(control_request(), "").unwrap(),
            _ => unreachable!(),
        }
    }
    pty.finish(0);
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir();
        for id in 0..100 {
            let path = base.join(format!("loupe-conpty-{}-{label}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("create {}: {e}", path.display()),
            }
        }
        panic!("could not create isolated ConPTY scratch directory");
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_worker(case: &str, timeout: Duration) {
    let scratch = Scratch::new(case);
    let t3 = scratch.0.join("t3");
    fs::create_dir(&t3).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "conpty_worker", "--ignored", "--nocapture"])
        // The parent supervises the entire case, including blocking Win32 calls and teardown.
        // Its own console never changes, and the pseudoconsole worker doesn't need a window.
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .env("LOUPE_CONPTY_WORKER", case)
        .env("T3CODE_HOME", t3)
        .env("USERPROFILE", &scratch.0)
        .env("XDG_CONFIG_HOME", &scratch.0)
        .env("HOME", &scratch.0)
        .env("T3_FIXED_NOW", "1795026000000")
        .env("TERM", "dumb") // only conhost itself queries our host
        .env("COLORTERM", "truecolor");
    for key in [
        "T3_TERM_PANIC",
        "T3_PRESENT_TRACE",
        "T3_EXPERIMENT_INTERACTION",
        "T3_EXPERIMENT_METRICS",
        "LOUPE_THEME",
        "LOUPE_NO_THEMES",
        "OMARCHY_PATH",
        "TMUX",
        "STY",
        "WT_SESSION",
        "LOUPE_CONPTY_RESTORE",
    ] {
        command.env_remove(key);
    }
    if let Some(kind) = case.strip_prefix("restore-") {
        command.env("LOUPE_CONPTY_RESTORE", kind);
    }
    let mut child = command.spawn().expect("start ConPTY worker");
    assert!(
        wait_child(&mut child, case, timeout).success(),
        "ConPTY worker failed: {case}"
    );
}

#[test]
#[ignore = "supervised subprocess entry point"]
fn conpty_worker() {
    match std::env::var("LOUPE_CONPTY_WORKER").as_deref() {
        Ok("keys") => keys_and_resize(),
        Ok("mouse") => mouse_frames(),
        Ok("demo-views") => demo_views(),
        Ok(case) if case.starts_with("restore-") => restoration(&case["restore-".len()..]),
        Ok(case) => panic!("unknown ConPTY case: {case}"),
        Err(_) => {}
    }
}

#[test]
fn keys_match_frame_json_and_resizing_repaints() {
    run_worker("keys", Duration::from_secs(55));
}

#[test]
fn mouse_and_wheel_match_frame_json() {
    run_worker("mouse", Duration::from_secs(70));
}

#[test]
fn demo_navigation_and_size_floors() {
    run_worker("demo-views", Duration::from_secs(85));
}

#[test]
fn quit_restores_console_modes_and_code_pages() {
    run_worker("restore-q", Duration::from_secs(25));
}

#[test]
fn ctrl_c_event_restores_console_modes_and_code_pages() {
    run_worker("restore-event", Duration::from_secs(25));
}

#[test]
fn raw_ctrl_c_restores_console_modes_and_code_pages() {
    run_worker("restore-raw", Duration::from_secs(25));
}

#[test]
fn panic_restores_console_modes_and_code_pages() {
    run_worker("restore-panic", Duration::from_secs(25));
}
