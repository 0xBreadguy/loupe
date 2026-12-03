//! Win32 console records and VT output. Both a classic console and a ConPTY session expose
//! console handles to the application.
mod tray;
pub use tray::run_tray;

/// Launch the interactive dashboard window, matching `install.ps1`'s `--window` path when
/// installed alongside `loupe-launch.ps1`, and falling back to Windows Terminal or the current
/// executable otherwise.
pub(crate) fn open_dashboard(args: &[std::ffi::OsString]) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    if let Ok(exe) = std::env::current_exe() {
        if let Some(launcher) = exe
            .parent()
            .map(|dir| dir.join("loupe-launch.ps1"))
            .filter(|path| path.is_file())
        {
            let mut cmd = std::process::Command::new("powershell.exe");
            cmd.creation_flags(CREATE_NO_WINDOW)
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&launcher)
                .arg("--window")
                .args(args);
            if cmd.spawn().is_ok() {
                return Ok(());
            }
        }
        let mut wt = std::process::Command::new("wt.exe");
        wt.args(["-w", "loupe", "new-tab", "--title", "Loupe"])
            .arg(&exe)
            .args(args);
        if wt.spawn().is_ok() {
            return Ok(());
        }
        std::process::Command::new(&exe).args(args).spawn()?;
        return Ok(());
    }
    std::process::Command::new("wt.exe")
        .args(["-w", "loupe", "new-tab", "--title", "Loupe", "loupe"])
        .args(args)
        .spawn()?;
    Ok(())
}

use super::{Ready, Signals};
use crate::{ENTER_TERM, GRAPHEME_OFF, LEAVE_TERM, THEME_MODE_OFF};
use std::{
    cell::RefCell,
    io::{self, ErrorKind},
    os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    ptr,
    sync::atomic::{AtomicBool, Ordering},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_INVALID_HANDLE, ERROR_NO_DATA, HANDLE,
        WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Globalization::CP_UTF8,
    Storage::FileSystem::WriteFile,
    System::{
        Console::*,
        Threading::{
            CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
        },
    },
    UI::Input::KeyboardAndMouse::{
        VK_BACK, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN,
        VK_RIGHT, VK_TAB, VK_UP,
    },
};

const RESIZE_INTERVAL: Duration = Duration::from_millis(250);
static SIGNAL_WAKE: Mutex<Weak<OwnedHandle>> = Mutex::new(Weak::new());
static QUIT: AtomicBool = AtomicBool::new(false);
static SAVED: Mutex<Option<SavedConsole>> = Mutex::new(None);
static GRAPHEME_TO_RESTORE: AtomicBool = AtomicBool::new(false);
static THEME_MODE_TO_RESTORE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static INPUT: RefCell<Input> = RefCell::default();
    static RESIZE: RefCell<Resize> = RefCell::default();
}

// STD_* handles belong to the process. We only borrow them.
fn std_handle(which: STD_HANDLE) -> HANDLE {
    unsafe { GetStdHandle(which) }
}

fn console_mode(handle: HANDLE) -> io::Result<CONSOLE_MODE> {
    let mut mode = 0;
    checked(unsafe { GetConsoleMode(handle, &mut mode) })?;
    Ok(mode)
}

/// MSYS-style pipes may be TTYs to Rust, but the presenter needs real console handles.
pub fn is_console() -> bool {
    console_mode(std_handle(STD_INPUT_HANDLE)).is_ok()
        && console_mode(std_handle(STD_OUTPUT_HANDLE)).is_ok()
}

fn checked(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// A manual-reset event acts like the Unix wake pipe: it stays ready until drained.
/// A worker's waker keeps the event alive even if the presenter exits first.
pub struct Wake(Arc<OwnedHandle>);

#[derive(Clone, Debug)]
pub struct Waker(Arc<OwnedHandle>);

impl Wake {
    pub fn new() -> io::Result<Self> {
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // The unnamed, non-inheritable event belongs to this value.
        Ok(Self(Arc::new(unsafe {
            OwnedHandle::from_raw_handle(event)
        })))
    }

    pub fn waker(&self) -> Waker {
        Waker(Arc::clone(&self.0))
    }

    pub fn drain(&self) {
        unsafe { ResetEvent(self.0.as_raw_handle()) };
    }
}

impl Waker {
    pub fn wake(&self) {
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }
}

/// Bound a wait by the next visible-window poll. Some viewport changes leave the buffer size
/// unchanged, so no WINDOW_BUFFER_SIZE_EVENT is queued.
pub fn wait(wake: &Wake, timeout: Option<Duration>) -> io::Result<Ready> {
    let until_poll = RESIZE.with_borrow(|resize| {
        resize.next.map_or(Duration::ZERO, |next| {
            next.saturating_duration_since(Instant::now())
        })
    });
    let timeout = timeout.map_or(until_poll, |after| after.min(until_poll));
    let input = std_handle(STD_INPUT_HANDLE);
    match wait_on(input, wake, timeout) {
        Err(error) if disconnected(&error) => Ok(Ready {
            input: true,
            wake: false,
        }),
        result => result,
    }
}

fn wait_on(input: HANDLE, wake: &Wake, timeout: Duration) -> io::Result<Ready> {
    let event = wake.0.as_raw_handle();
    let handles = [event, input];
    // Wait on the input buffer, which Win32 signals when it contains any unread record.
    // Round up so a fractional millisecond never causes an early timeout.
    let ms = timeout
        .as_nanos()
        .div_ceil(1_000_000)
        .min(u128::from(u32::MAX - 1)) as u32;
    match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) } {
        WAIT_OBJECT_0 => Ok(Ready {
            input: is_signaled(input)?,
            wake: true,
        }),
        result if result == WAIT_OBJECT_0 + 1 => Ok(Ready {
            input: true,
            wake: is_signaled(event)?,
        }),
        WAIT_TIMEOUT => Ok(Ready::default()),
        WAIT_FAILED => Err(io::Error::last_os_error()),
        _ => unreachable!("waiting on a console and an event cannot report an abandoned mutex"),
    }
}

fn is_signaled(handle: HANDLE) -> io::Result<bool> {
    match unsafe { WaitForSingleObject(handle, 0) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        WAIT_FAILED => Err(io::Error::last_os_error()),
        _ => unreachable!("waiting on a console or an event cannot report an abandoned mutex"),
    }
}

/// Write every byte to a file or pipe, or the equivalent Unicode to a console.
pub fn write_all_fd(fd: BorrowedHandle<'_>, data: &[u8]) -> io::Result<()> {
    write_handle(fd.as_raw_handle(), data)
}

pub fn write_stdout(data: &[u8]) -> io::Result<()> {
    write_handle(std_handle(STD_OUTPUT_HANDLE), data)
}

fn write_handle(handle: HANDLE, mut data: &[u8]) -> io::Result<()> {
    if console_mode(handle).is_ok() {
        // WriteConsoleW avoids byte/code-page conversion at a short-write boundary.
        let text =
            std::str::from_utf8(data).map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?;
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut rest = units.as_slice();
        while !rest.is_empty() {
            // Keep console writes within a bounded allocation in the host, without splitting
            // a surrogate pair at our own requested boundary.
            let mut len = rest.len().min(16 * 1024);
            if len < rest.len() && (0xD800..=0xDBFF).contains(&rest[len - 1]) {
                len -= 1;
            }
            let mut written = 0;
            let result = unsafe {
                WriteConsoleW(handle, rest.as_ptr(), len as u32, &mut written, ptr::null())
            };
            rest = &rest[write_progress(result, written)?..];
        }
    } else {
        while !data.is_empty() {
            let len = data.len().min(u32::MAX as usize) as u32;
            let mut written = 0;
            let result =
                unsafe { WriteFile(handle, data.as_ptr(), len, &mut written, ptr::null_mut()) };
            data = &data[write_progress(result, written)?..];
        }
    }
    Ok(())
}

fn write_progress(result: i32, written: u32) -> io::Result<usize> {
    match checked(result) {
        Ok(()) if written == 0 => Err(ErrorKind::WriteZero.into()),
        Ok(()) => Ok(written as usize),
        Err(err) if err.kind() == ErrorKind::Interrupted => Ok(written as usize),
        Err(err) if err.raw_os_error() == Some(ERROR_NO_DATA as i32) => {
            Err(ErrorKind::BrokenPipe.into())
        }
        Err(err) => Err(err),
    }
}

fn disconnected(err: &io::Error) -> bool {
    err.raw_os_error().is_some_and(|code| {
        matches!(
            code as u32,
            ERROR_INVALID_HANDLE | ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_HANDLE_EOF
        )
    })
}

// Win32 calls this on a system-created thread. For close, logoff and shutdown Windows may
// terminate us as soon as we return, so attempt restoration before returning to the host.
// SetConsoleCtrlHandler documents that console APIs are best effort during those events.
extern "system" fn on_control(event: u32) -> i32 {
    let final_event = matches!(
        event,
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
    );
    if !final_event && !matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        return 0;
    }
    QUIT.store(true, Ordering::Release);
    if let Some(wake) = SIGNAL_WAKE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .upgrade()
    {
        Waker(wake).wake();
    }
    if final_event {
        restore_now();
    }
    1
}

pub fn install_signals(waker: Waker) -> io::Result<()> {
    let mut wake = SIGNAL_WAKE.lock().unwrap_or_else(|err| err.into_inner());
    checked(unsafe { SetConsoleCtrlHandler(Some(on_control), 1) })?;
    *wake = Arc::downgrade(&waker.0);
    Ok(())
}

pub fn take_signals() -> Signals {
    Signals {
        resized: RESIZE.with_borrow_mut(Resize::changed),
        quit: QUIT.swap(false, Ordering::AcqRel),
    }
}

struct SavedConsole {
    input: ConsoleState,
    output: ConsoleState,
    entered: bool,
}

/// Console modes are per buffer; code pages are per console. Remember their exact values.
struct ConsoleState {
    mode: CONSOLE_MODE,
    page: u32,
}

impl ConsoleState {
    fn read(handle: HANDLE, page: u32) -> io::Result<Self> {
        if page == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            mode: console_mode(handle)?,
            page,
        })
    }
}

pub struct Restorer;

impl Drop for Restorer {
    fn drop(&mut self) {
        restore_now();
    }
}

fn restore_now() {
    let mut restore = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(saved) = restore.take() else { return };
    let input = std_handle(STD_INPUT_HANDLE);
    let output = std_handle(STD_OUTPUT_HANDLE);
    if saved.entered {
        if GRAPHEME_TO_RESTORE.swap(false, Ordering::SeqCst) {
            let _ = write_handle(output, GRAPHEME_OFF);
        }
        if THEME_MODE_TO_RESTORE.swap(false, Ordering::SeqCst) {
            let _ = write_handle(output, THEME_MODE_OFF);
        }
        let _ = write_handle(output, LEAVE_TERM);
    }
    unsafe {
        SetConsoleMode(input, saved.input.mode);
        SetConsoleMode(output, saved.output.mode);
        SetConsoleCP(saved.input.page);
        SetConsoleOutputCP(saved.output.page);
    }
}

fn raw_input(mode: CONSOLE_MODE) -> CONSOLE_MODE {
    // Set EXTENDED_FLAGS with Quick Edit off so a classic console click cannot freeze input.
    (mode
        & !(ENABLE_LINE_INPUT
            | ENABLE_ECHO_INPUT
            | ENABLE_PROCESSED_INPUT
            | ENABLE_QUICK_EDIT_MODE))
        | ENABLE_EXTENDED_FLAGS
        | ENABLE_WINDOW_INPUT
        | ENABLE_MOUSE_INPUT
        | ENABLE_VIRTUAL_TERMINAL_INPUT
}

fn raw_output(mode: CONSOLE_MODE) -> CONSOLE_MODE {
    mode | ENABLE_PROCESSED_OUTPUT
        | ENABLE_VIRTUAL_TERMINAL_PROCESSING
        | DISABLE_NEWLINE_AUTO_RETURN
}

pub fn enter_raw() -> io::Result<Restorer> {
    let input = std_handle(STD_INPUT_HANDLE);
    let output = std_handle(STD_OUTPUT_HANDLE);
    let original = SavedConsole {
        input: ConsoleState::read(input, unsafe { GetConsoleCP() })?,
        output: ConsoleState::read(output, unsafe { GetConsoleOutputCP() })?,
        entered: false,
    };
    let restorer = Restorer;
    {
        let mut restore = SAVED.lock().unwrap_or_else(|e| e.into_inner());
        let saved = restore.insert(original);
        checked(unsafe { SetConsoleMode(input, raw_input(saved.input.mode)) })?;
        checked(unsafe { SetConsoleMode(output, raw_output(saved.output.mode)) })?;
        checked(unsafe { SetConsoleCP(CP_UTF8) })?;
        checked(unsafe { SetConsoleOutputCP(CP_UTF8) })?;
        // Wine's programs/conhost/conhost.c starts its Unix tty reader on the first input
        // query. Prime it before waiting, when there may be no queued records yet.
        pending_records(input)?;
        // Even if ENTER_TERM is only partly written, attempt to leave the screen.
        saved.entered = true;
        write_handle(output, ENTER_TERM)?;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_now();
        previous(info);
    }));
    INPUT.with_borrow_mut(|input| *input = Input::default());
    RESIZE.with_borrow_mut(|resize| *resize = Resize::default());
    Ok(restorer)
}

pub fn restore_grapheme_mode_on_exit() {
    GRAPHEME_TO_RESTORE.store(true, Ordering::SeqCst);
}

pub fn restore_theme_mode_on_exit() {
    THEME_MODE_TO_RESTORE.store(true, Ordering::SeqCst);
}

fn screen_info() -> io::Result<CONSOLE_SCREEN_BUFFER_INFO> {
    let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
    checked(unsafe { GetConsoleScreenBufferInfo(std_handle(STD_OUTPUT_HANDLE), &mut info) })?;
    Ok(info)
}

fn visible_size(info: &CONSOLE_SCREEN_BUFFER_INFO) -> (usize, usize) {
    let rect = info.srWindow;
    let length = |start: i16, end: i16| (i32::from(end) - i32::from(start) + 1).max(1) as usize;
    (length(rect.Left, rect.Right), length(rect.Top, rect.Bottom))
}

pub fn window_size() -> io::Result<(usize, usize)> {
    let size = visible_size(&screen_info()?);
    RESIZE.with_borrow_mut(|resize| resize.previous = Some(size));
    Ok(size)
}

#[derive(Default)]
struct Resize {
    next: Option<Instant>,
    previous: Option<(usize, usize)>,
    reported: bool,
}

impl Resize {
    fn changed(&mut self) -> bool {
        let now = Instant::now();
        let reported = std::mem::take(&mut self.reported);
        if !reported && self.next.is_some_and(|next| now < next) {
            return false;
        }
        self.next = Some(now + RESIZE_INTERVAL);
        let Ok(info) = screen_info() else {
            return false;
        };
        let size = visible_size(&info);
        let previous = self.previous.replace(size);
        reported || previous.is_some_and(|previous| previous != size)
    }
}

#[derive(Default)]
struct Input {
    high_surrogate: Option<u16>,
    left_button: bool,
}

impl Input {
    fn key(&mut self, key: KEY_EVENT_RECORD, bytes: &mut Vec<u8>) {
        if key.bKeyDown == 0 {
            return;
        }
        // Microsoft Terminal src/host/inputBuffer.cpp::_writeString wraps VT input, including
        // query replies, in character records. Untranslated records can have a zero uChar.
        let unit = unsafe { key.uChar.UnicodeChar };
        let repeat = key.wRepeatCount.max(1);
        // A native BackTab record can carry a literal tab instead of a VT sequence.
        let back_tab = key.wVirtualKeyCode == VK_TAB && key.dwControlKeyState & SHIFT_PRESSED != 0;
        if unit == 0 || back_tab {
            if let Some(sequence) = legacy_key(key) {
                self.flush_surrogate(bytes);
                for _ in 0..repeat {
                    bytes.extend_from_slice(sequence);
                }
            }
            return;
        }
        for _ in 0..repeat {
            self.unit(unit, bytes);
        }
    }

    fn unit(&mut self, unit: u16, bytes: &mut Vec<u8>) {
        if let Some(high) = self.high_surrogate.take() {
            if (0xDC00..=0xDFFF).contains(&unit) {
                let code =
                    0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(unit) - 0xDC00);
                push_char(char::from_u32(code).unwrap(), bytes);
                return;
            }
            push_char(char::REPLACEMENT_CHARACTER, bytes);
        }
        if (0xD800..=0xDBFF).contains(&unit) {
            self.high_surrogate = Some(unit);
        } else {
            push_char(
                char::from_u32(u32::from(unit)).unwrap_or(char::REPLACEMENT_CHARACTER),
                bytes,
            );
        }
    }

    fn flush_surrogate(&mut self, bytes: &mut Vec<u8>) {
        if self.high_surrogate.take().is_some() {
            push_char(char::REPLACEMENT_CHARACTER, bytes);
        }
    }

    fn mouse(&mut self, mouse: MOUSE_EVENT_RECORD, bytes: &mut Vec<u8>) -> io::Result<()> {
        // ConPTY in VT mode passes SGR through (Microsoft Terminal
        // src/terminal/parser/InputStateMachineEngine.cpp::ActionCsiDispatch).
        // Also accept the classic console's native click and vertical wheel records.
        let left = mouse.dwButtonState & FROM_LEFT_1ST_BUTTON_PRESSED != 0;
        let pressed = left && !self.left_button;
        self.left_button = left;
        let (button, count) = match mouse.dwEventFlags {
            MOUSE_WHEELED => {
                let delta = (mouse.dwButtonState >> 16) as i16;
                (
                    if delta < 0 { 65 } else { 64 },
                    delta.unsigned_abs().div_ceil(120),
                )
            }
            0 | DOUBLE_CLICK if pressed => (0, 1),
            _ => return Ok(()),
        };
        let window = screen_info()?.srWindow;
        let x = i32::from(mouse.dwMousePosition.X) - i32::from(window.Left) + 1;
        let y = i32::from(mouse.dwMousePosition.Y) - i32::from(window.Top) + 1;
        if x > 0 && y > 0 {
            let sequence = format!("\x1b[<{button};{x};{y}M");
            for _ in 0..count {
                bytes.extend_from_slice(sequence.as_bytes());
            }
        }
        Ok(())
    }
}

fn push_char(ch: char, bytes: &mut Vec<u8>) {
    bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
}

/// The console normally translates these to VT. Accept their Win32 forms when the host leaves
/// them untranslated. The sequences follow Microsoft's Console Virtual Terminal Sequences.
fn legacy_key(key: KEY_EVENT_RECORD) -> Option<&'static [u8]> {
    Some(match key.wVirtualKeyCode {
        VK_UP => b"\x1b[A",
        VK_DOWN => b"\x1b[B",
        VK_RIGHT => b"\x1b[C",
        VK_LEFT => b"\x1b[D",
        VK_HOME => b"\x1b[H",
        VK_END => b"\x1b[F",
        VK_PRIOR => b"\x1b[5~",
        VK_NEXT => b"\x1b[6~",
        VK_TAB if key.dwControlKeyState & SHIFT_PRESSED != 0 => b"\x1b[Z",
        VK_TAB => b"\t",
        VK_RETURN => b"\r",
        VK_ESCAPE => b"\x1b",
        VK_BACK => b"\x7f",
        _ => return None,
    })
}

pub fn read_input() -> io::Result<(Vec<u8>, bool)> {
    INPUT.with_borrow_mut(|decoder| {
        let mut bytes = Vec::new();
        match read_records(decoder, &mut bytes) {
            Ok(()) => Ok((bytes, false)),
            Err(error) if disconnected(&error) => {
                decoder.flush_surrogate(&mut bytes);
                Ok((bytes, true))
            }
            Err(error) => Err(error),
        }
    })
}

fn pending_records(input: HANDLE) -> io::Result<u32> {
    let mut available = 0;
    checked(unsafe { GetNumberOfConsoleInputEvents(input, &mut available) })?;
    Ok(available)
}

fn read_records(decoder: &mut Input, bytes: &mut Vec<u8>) -> io::Result<()> {
    let input = std_handle(STD_INPUT_HANDLE);
    let mut records = [INPUT_RECORD::default(); 256];
    loop {
        // ReadConsoleInputW blocks if the buffer is empty. The presenter is its only reader.
        let available = pending_records(input)?;
        if available == 0 {
            return Ok(());
        }
        let mut count = 0;
        let limit = available.min(records.len() as u32);
        checked(unsafe { ReadConsoleInputW(input, records.as_mut_ptr(), limit, &mut count) })?;
        for record in &records[..count as usize] {
            // EventType discriminates the Win32 union.
            match u32::from(record.EventType) {
                KEY_EVENT => decoder.key(unsafe { record.Event.KeyEvent }, bytes),
                MOUSE_EVENT => decoder.mouse(unsafe { record.Event.MouseEvent }, bytes)?,
                WINDOW_BUFFER_SIZE_EVENT => RESIZE.with_borrow_mut(|resize| resize.reported = true),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn key(unit: u16, virtual_key: u16, down: bool, repeat: u16) -> KEY_EVENT_RECORD {
        KEY_EVENT_RECORD {
            bKeyDown: i32::from(down),
            wRepeatCount: repeat,
            wVirtualKeyCode: virtual_key,
            uChar: KEY_EVENT_RECORD_0 { UnicodeChar: unit },
            ..KEY_EVENT_RECORD::default()
        }
    }

    #[test]
    fn key_records_assemble_vt_and_utf16_across_reads() {
        let mut input = Input::default();
        let mut first = Vec::new();
        for unit in "\x1b[A".encode_utf16() {
            input.key(key(unit, 0, true, 1), &mut first);
        }
        input.key(key(0xd83c, 0, true, 1), &mut first);
        input.key(key(0xd83c, 0, false, 1), &mut first);
        input.key(key(0, 0, true, 1), &mut first);
        assert_eq!(first, b"\x1b[A");

        let mut second = Vec::new();
        input.key(key(0xdf5e, 0, true, 1), &mut second);
        input.key(key(b'j'.into(), 0, true, 3), &mut second);
        input.key(key(0, VK_PRIOR, true, 2), &mut second);
        input.key(key(0, VK_RETURN, false, 1), &mut second);
        let mut back_tab = key(b'\t'.into(), VK_TAB, true, 1);
        back_tab.dwControlKeyState = SHIFT_PRESSED;
        input.key(back_tab, &mut second);
        assert_eq!(second, "🍞jjj\x1b[5~\x1b[5~\x1b[Z".as_bytes());
    }

    #[test]
    fn malformed_utf16_cannot_consume_a_later_key() {
        let mut input = Input::default();
        let mut bytes = Vec::new();
        input.key(key(0xd83c, 0, true, 1), &mut bytes);
        input.key(key(b'q'.into(), 0, true, 1), &mut bytes);
        input.key(key(0xdf5e, 0, true, 1), &mut bytes);
        input.key(key(0xd83c, 0, true, 1), &mut bytes);
        input.flush_surrogate(&mut bytes);
        assert_eq!(bytes, "�q��".as_bytes());
    }

    #[test]
    fn raw_modes_keep_unrelated_bits() {
        let original = ENABLE_INSERT_MODE
            | ENABLE_QUICK_EDIT_MODE
            | ENABLE_LINE_INPUT
            | ENABLE_ECHO_INPUT
            | ENABLE_PROCESSED_INPUT;
        assert_eq!(
            raw_input(original),
            ENABLE_INSERT_MODE
                | ENABLE_EXTENDED_FLAGS
                | ENABLE_WINDOW_INPUT
                | ENABLE_MOUSE_INPUT
                | ENABLE_VIRTUAL_TERMINAL_INPUT
        );
        assert_eq!(
            raw_output(ENABLE_WRAP_AT_EOL_OUTPUT),
            ENABLE_WRAP_AT_EOL_OUTPUT
                | ENABLE_PROCESSED_OUTPUT
                | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                | DISABLE_NEWLINE_AUTO_RETURN
        );
    }

    #[test]
    fn dimensions_use_the_inclusive_viewport_instead_of_the_buffer() {
        let mut info = CONSOLE_SCREEN_BUFFER_INFO {
            dwSize: COORD { X: 300, Y: 500 },
            srWindow: SMALL_RECT {
                Left: 11,
                Top: 50,
                Right: 130,
                Bottom: 89,
            },
            ..CONSOLE_SCREEN_BUFFER_INFO::default()
        };
        assert_eq!(visible_size(&info), (120, 40));
        info.srWindow.Right = 0;
        info.srWindow.Bottom = 0;
        assert_eq!(visible_size(&info), (1, 1));
    }

    #[test]
    fn manual_reset_wake_reports_both_sources_until_drained() {
        let wake = Wake::new().unwrap();
        let input = Wake::new().unwrap();
        let handle = input.0.as_raw_handle();
        assert_eq!(
            wait_on(handle, &wake, Duration::from_millis(10)).unwrap(),
            Ready::default()
        );
        let waker = wake.waker();
        std::thread::spawn(move || waker.wake()).join().unwrap();
        assert_eq!(
            wait_on(handle, &wake, Duration::ZERO).unwrap(),
            Ready {
                input: false,
                wake: true
            }
        );
        input.waker().wake();
        assert_eq!(
            wait_on(handle, &wake, Duration::ZERO).unwrap(),
            Ready {
                input: true,
                wake: true
            }
        );
        wake.drain();
        assert_eq!(
            wait_on(handle, &wake, Duration::ZERO).unwrap(),
            Ready {
                input: true,
                wake: false
            }
        );
    }

    #[test]
    fn pipe_writes_deliver_every_byte_and_report_a_closed_reader() {
        use std::os::windows::io::AsHandle;

        let (mut reader, writer) = io::pipe().unwrap();
        let blob = vec![0xff; 256 * 1024];
        let send = std::thread::spawn(move || write_all_fd(writer.as_handle(), &blob).unwrap());
        let mut got = Vec::new();
        reader.read_to_end(&mut got).unwrap();
        send.join().unwrap();
        assert_eq!(got, vec![0xff; 256 * 1024]);

        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        assert_eq!(
            write_all_fd(writer.as_handle(), b"x").unwrap_err().kind(),
            ErrorKind::BrokenPipe
        );
    }
}
