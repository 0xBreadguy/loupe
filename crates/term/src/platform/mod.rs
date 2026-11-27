//! The platform boundary for the presenter: everything that touches the terminal driver, the
//! wait, signals and the wake channel. `main.rs` and the rest of the crate call only the names
//! this module exports and never `libc` directly.
//!
//! Unix waits on a terminal and wake pipe, and uses termios for raw mode. Windows waits on
//! console input and a Win32 event, and uses console modes to enable VT processing.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// What woke the loop: bytes waiting on the terminal, the wake channel, or neither (a timeout,
/// or a signal that interrupted the wait).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ready {
    pub input: bool,
    pub wake: bool,
}

/// Signals the handlers recorded since the last call to `take_signals`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signals {
    /// The window changed size.
    pub resized: bool,
    /// Interrupt, terminate or hangup: leave the way a quit key does.
    pub quit: bool,
}
