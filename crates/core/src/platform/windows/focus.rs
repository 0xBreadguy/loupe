//! The focused T3 window's title on Windows, as the Hyprland watcher (`integration::focus`)
//! follows it on Linux.
//!
//! T3 Code titles its window after the open thread on every platform (`DesktopWindow.ts`: "The
//! renderer titles the window after the open thread"), so the window title carries on Windows
//! what Hyprland's client title carries on Linux. Hyprland picks T3's windows by class
//! (`t3code`); here they are the visible, unowned top-level windows of a process whose image name,
//! without spaces, contains `t3code` (T3's installer names it after the product, `T3 Code
//! (Beta).exe`, see `resolveDesktopProductName` in T3's `scripts/build-desktop-artifact.ts`).
//!
//! Like the Linux watcher, this follows events rather than polling titles: WinEvent hooks
//! (`SetWinEventHook`, out of context, so delivered to this thread's message loop) for the
//! foreground window, title changes, and windows shown, hidden and destroyed. The window it
//! reports is the T3 window that was active last: the foreground one when it is T3's, and on a
//! re-list the first T3 window in Z order, which Windows keeps in order of activation (Hyprland's
//! `focusHistoryID`). Titles of other programs' windows are never read.
use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    path::PathBuf,
    sync::mpsc::{self, Sender},
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    System::Threading::{GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        WindowsAndMessaging::{
            CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_NAMECHANGE,
            EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, EnumWindows, GA_ROOT, GW_OWNER, GetAncestor,
            GetForegroundWindow, GetMessageW, GetWindow, GetWindowTextLengthW, GetWindowTextW,
            GetWindowThreadProcessId, IsWindowVisible, MSG, OBJID_WINDOW, PM_NOREMOVE, PeekMessageW,
            PostQuitMessage, PostThreadMessageW, TranslateMessage, WINEVENT_OUTOFCONTEXT,
            WINEVENT_SKIPOWNPROCESS, WM_QUIT, WM_USER,
        },
    },
};

/// Whether a process's windows are T3's.
pub(super) type Matcher = fn(u32) -> bool;

/// T3 Code's processes: an image name that contains `t3code` once spaces are dropped.
fn is_t3_process(pid: u32) -> bool {
    // SAFETY: OpenProcess takes plain values and returns null on failure.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    let Ok(handle) = super::Owned::new(handle) else {
        return false;
    };
    let mut name = [0u16; 1024];
    let mut len = name.len() as u32;
    // SAFETY: `name` holds `len` units; the call writes at most that many and updates `len`.
    if unsafe { QueryFullProcessImageNameW(handle.0, 0, name.as_mut_ptr(), &mut len) } == 0 {
        return false;
    }
    let path = String::from_utf16_lossy(&name[..len as usize]);
    let file = path.rsplit(['\\', '/']).next().unwrap_or(&path);
    file.to_ascii_lowercase().replace(' ', "").contains("t3code")
}

fn key(window: HWND) -> isize {
    window as isize
}

fn title(window: HWND) -> String {
    // SAFETY: a stale handle makes these calls fail, never crash.
    let len = unsafe { GetWindowTextLengthW(window) }.max(0) as usize;
    let mut text = vec![0u16; len + 1];
    // SAFETY: `text` holds `len + 1` units, the size passed.
    let got = unsafe { GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) }.max(0) as usize;
    String::from_utf16_lossy(&text[..got.min(len)])
}

struct State {
    sender: Sender<Option<String>>,
    matcher: Matcher,
    windows: HashMap<isize, String>,
    current: Option<isize>,
    title: Option<String>,
}

impl State {
    /// A visible top-level window with no owner, in a T3 process.
    fn is_t3(&self, window: HWND, known: &mut HashMap<u32, bool>) -> bool {
        // SAFETY: plain queries on a window handle; a stale one fails them.
        unsafe {
            if IsWindowVisible(window) == 0 || !GetWindow(window, GW_OWNER).is_null() {
                return false;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            pid != 0 && *known.entry(pid).or_insert_with(|| (self.matcher)(pid))
        }
    }

    /// List T3's windows again and pick the current one.
    fn sync(&mut self) {
        unsafe extern "system" fn each(window: HWND, list: LPARAM) -> i32 {
            // SAFETY: `list` is the vector passed below, alive for the whole enumeration.
            unsafe { (*(list as *mut Vec<HWND>)).push(window) };
            1
        }
        let mut all: Vec<HWND> = Vec::new();
        // SAFETY: the callback only pushes into `all`, which outlives the call.
        unsafe { EnumWindows(Some(each), &mut all as *mut Vec<HWND> as LPARAM) };
        let mut known = HashMap::new();
        self.windows.clear();
        self.current = None;
        for window in all {
            if self.is_t3(window, &mut known) {
                self.windows.insert(key(window), title(window));
                self.current.get_or_insert(key(window));
            }
        }
        // SAFETY: takes no arguments.
        let foreground = key(unsafe { GetForegroundWindow() });
        if self.windows.contains_key(&foreground) {
            self.current = Some(foreground);
        }
    }

    fn event(&mut self, event: u32, window: HWND) {
        let id = key(window);
        let known = self.windows.contains_key(&id);
        match event {
            EVENT_SYSTEM_FOREGROUND if known => self.current = Some(id),
            EVENT_SYSTEM_FOREGROUND if self.is_t3(window, &mut HashMap::new()) => self.sync(),
            EVENT_OBJECT_NAMECHANGE if known => {
                self.windows.insert(id, title(window));
            }
            EVENT_OBJECT_SHOW if !known => {
                // SAFETY: a plain query on a window handle.
                let top = unsafe { GetAncestor(window, GA_ROOT) } == window;
                if top && self.is_t3(window, &mut HashMap::new()) {
                    self.sync();
                }
            }
            EVENT_OBJECT_HIDE | EVENT_OBJECT_DESTROY if known => self.sync(),
            _ => {}
        }
    }

    /// Send the current title when it changed. `false` once nobody listens.
    fn publish(&mut self) -> bool {
        let title = self.current.and_then(|id| self.windows.get(&id)).cloned();
        if self.title == title {
            return true;
        }
        self.title = title.clone();
        self.sender.send(title).is_ok()
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    if window.is_null() || object != OBJID_WINDOW || child != CHILDID_SELF as i32 {
        return;
    }
    STATE.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else { return };
        let Some(state) = state.as_mut() else { return };
        state.event(event, window);
        if !state.publish() {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
        }
    });
}

/// Follows the most recently active T3 window's title until stopped. `stop` (or drop) ends the
/// thread's message loop and joins it.
pub struct FocusWatcher {
    thread: u32,
    worker: Option<JoinHandle<()>>,
}

impl FocusWatcher {
    /// `dir` is the Hyprland folder on Linux; Windows has nothing to connect to and ignores it.
    pub fn start(_dir: PathBuf, sender: Sender<Option<String>>) -> io::Result<Self> {
        Self::start_with(sender, is_t3_process, true)
    }

    /// `skip_own`: ignore this process's windows, as the program does; tests turn it off to stand
    /// in for T3 with windows of their own.
    pub(super) fn start_with(sender: Sender<Option<String>>, matcher: Matcher, skip_own: bool) -> io::Result<Self> {
        let (ready, started) = mpsc::channel::<io::Result<u32>>();
        let worker = thread::Builder::new().name("t3-rune-focus".into()).spawn(move || {
            // SAFETY: all-zero is a valid MSG; peeking creates this thread's message queue, so a
            // quit posted before the loop starts still arrives.
            let mut message: MSG = unsafe { std::mem::zeroed() };
            unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), WM_USER, WM_USER, PM_NOREMOVE) };
            let flags = WINEVENT_OUTOFCONTEXT | if skip_own { WINEVENT_SKIPOWNPROCESS } else { 0 };
            let ranges = [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
                (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
            ];
            let mut hooks = Vec::new();
            for (first, last) in ranges {
                // SAFETY: an out-of-context hook with a valid callback, for every process.
                let hook = unsafe { SetWinEventHook(first, last, std::ptr::null_mut(), Some(on_event), 0, 0, flags) };
                if hook.is_null() {
                    let error = io::Error::last_os_error();
                    for hook in hooks {
                        // SAFETY: each hook was installed above.
                        unsafe { UnhookWinEvent(hook) };
                    }
                    let _ = ready.send(Err(error));
                    return;
                }
                hooks.push(hook);
            }
            let alive = STATE.with(|state| {
                let mut fresh = State { sender, matcher, windows: HashMap::new(), current: None, title: None };
                fresh.sync();
                let alive = fresh.publish();
                *state.borrow_mut() = Some(fresh);
                alive
            });
            // SAFETY: takes no arguments.
            let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
            if alive {
                // SAFETY: `message` is live; 0 ends the loop on WM_QUIT, -1 on an error.
                while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {
                    unsafe {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
            for hook in hooks {
                // SAFETY: each hook was installed above.
                unsafe { UnhookWinEvent(hook) };
            }
            STATE.with(|state| state.borrow_mut().take());
        })?;
        match started.recv() {
            Ok(Ok(thread)) => Ok(Self { thread, worker: Some(worker) }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(_) => {
                let _ = worker.join();
                Err(io::Error::other("the focus watcher stopped while starting"))
            }
        }
    }

    pub fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            // SAFETY: posts to the watcher's own queue, created before it reported its id.
            unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) };
            let _ = worker.join();
        }
    }
}

impl Drop for FocusWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}
