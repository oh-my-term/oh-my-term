//! Local terminal raw mode, geometry, and title helpers for `omtc attach`.
//!
//! Raw mode gives byte-level stdin (no line buffering/echo/signal cooking)
//! so bytes can be relayed straight to the PTY holder, mirroring how the
//! web client talks to the same session. All mode changes are restored by
//! `RawGuard`'s `Drop` (panic-safe); a hard SIGKILL leaves the terminal raw
//! — same tradeoff as screen/ssh.

use std::io::{IsTerminal, Write};

/// Both stdin and stdout must be terminals for the interactive attach UI.
/// Headless (piped) runs skip raw mode, WINCH, and OSC entirely.
pub(crate) fn is_tty() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Current terminal size as (cols, rows); `None` when stdout is not a tty
/// or the size cannot be determined.
pub(crate) fn terminal_size() -> Option<(u16, u16)> {
    #[cfg(unix)]
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ as _, &mut ws) != 0 || ws.ws_col == 0 {
            return None;
        }
        Some((ws.ws_col, ws.ws_row))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{
            CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
        };
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            if GetConsoleScreenBufferInfo(handle, &mut info) == 0 {
                return None;
            }
            let cols = info.srWindow.Right - info.srWindow.Left + 1;
            let rows = info.srWindow.Bottom - info.srWindow.Top + 1;
            if cols <= 0 || rows <= 0 {
                return None;
            }
            Some((cols as u16, rows as u16))
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// Set the terminal window title (OSC 2). Control characters in the title
/// are stripped so a hostile session id cannot inject escape sequences.
pub(crate) fn set_window_title(title: &str) {
    let clean: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    if clean.is_empty() {
        return;
    }
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]2;{clean}\x07");
    let _ = out.flush();
}

/// RAII raw-mode guard. `enter()` puts the terminal in raw mode; `Drop`
/// restores the saved modes on every exit path (return, panic, propagated
/// error).
pub(crate) struct RawGuard {
    #[cfg(unix)]
    saved: Option<libc::termios>,
    #[cfg(windows)]
    saved: Option<(u32, u32)>,
}

impl RawGuard {
    /// A guard that never touches the terminal — for headless runs where
    /// stdin/stdout are pipes and raw mode is neither possible nor wanted.
    pub(crate) fn disabled() -> Self {
        Self { saved: None }
    }

    pub(crate) fn enter() -> Result<Self, String> {
        #[cfg(unix)]
        {
            let mut saved: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut saved) } != 0 {
                return Err(format!(
                    "tcgetattr stdin: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut raw = saved;
            raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
            raw.c_iflag &= !(libc::IXON | libc::ICRNL | libc::BRKINT | libc::INPCK | libc::ISTRIP);
            raw.c_oflag &= !libc::OPOST;
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            // TCSANOW (not TCSAFLUSH): never discard type-ahead input.
            if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
                return Err(format!(
                    "tcsetattr stdin raw: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(Self { saved: Some(saved) })
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console::{
                ENABLE_ECHO_INPUT, ENABLE_EXTENDED_FLAGS, ENABLE_LINE_INPUT,
                ENABLE_PROCESSED_INPUT, ENABLE_PROCESSED_OUTPUT, ENABLE_QUICK_EDIT_MODE,
                ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
                GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
            };
            unsafe {
                let hin = GetStdHandle(STD_INPUT_HANDLE);
                let hout = GetStdHandle(STD_OUTPUT_HANDLE);
                let (mut in_mode, mut out_mode) = (0u32, 0u32);
                if GetConsoleMode(hin, &mut in_mode) == 0
                    || GetConsoleMode(hout, &mut out_mode) == 0
                {
                    return Err("GetConsoleMode failed (stdin/stdout not a console?)".into());
                }
                let new_in = (in_mode
                    & !(ENABLE_LINE_INPUT
                        | ENABLE_ECHO_INPUT
                        | ENABLE_PROCESSED_INPUT
                        | ENABLE_QUICK_EDIT_MODE))
                    | ENABLE_EXTENDED_FLAGS
                    | ENABLE_VIRTUAL_TERMINAL_INPUT;
                let new_out =
                    out_mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
                // Degrade gracefully on legacy conhost: set what sticks; the
                // picker falls back to j/k when arrow keys arrive as events.
                if SetConsoleMode(hin, new_in) == 0 {
                    let _ = SetConsoleMode(hin, new_in & !ENABLE_VIRTUAL_TERMINAL_INPUT);
                }
                if SetConsoleMode(hout, new_out) == 0 {
                    let _ = SetConsoleMode(hout, out_mode | ENABLE_PROCESSED_OUTPUT);
                }
                Ok(Self {
                    saved: Some((in_mode, out_mode)),
                })
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err("raw mode unsupported on this platform".into())
        }
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(saved) = self.saved.take() {
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &saved);
            }
        }
        #[cfg(windows)]
        if let Some((in_mode, out_mode)) = self.saved.take() {
            use windows_sys::Win32::System::Console::{
                GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
            };
            unsafe {
                let hin = GetStdHandle(STD_INPUT_HANDLE);
                let hout = GetStdHandle(STD_OUTPUT_HANDLE);
                if !hin.is_null() {
                    SetConsoleMode(hin, in_mode);
                }
                if !hout.is_null() {
                    SetConsoleMode(hout, out_mode);
                }
            }
        }
    }
}
