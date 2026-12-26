// The few system calls behind the query: reading with a deadline, and the window size in pixels.

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) use unix::{ask, cell_size};
#[cfg(windows)]
pub(super) use windows::{ask, cell_size};

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix {
    use crate::term::terminal;
    use std::ffi::{c_int, c_short, c_ulong, c_void};
    use std::io::{self, IsTerminal, Write};
    use std::time::{Duration, Instant};

    #[cfg(target_os = "macos")]
    mod abi {
        pub const TIOCGWINSZ: std::ffi::c_ulong = 0x4008_7468;
        pub type Nfds = std::ffi::c_uint;
    }
    #[cfg(target_os = "linux")]
    mod abi {
        pub const TIOCGWINSZ: std::ffi::c_ulong = 0x5413;
        pub type Nfds = std::ffi::c_ulong;
    }
    const POLLIN: c_short = 0x1;
    const POLLHUP: c_short = 0x10;

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }

    #[repr(C)]
    #[derive(Default)]
    struct WinSize {
        rows: u16,
        cols: u16,
        x: u16,
        y: u16,
    }

    unsafe extern "C" {
        fn poll(fds: *mut PollFd, count: abi::Nfds, timeout_ms: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    }

    /// Puts the terminal back however the query ends.
    struct Restore {
        ours: bool,
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            if self.ours {
                let _ = terminal::disable_raw_mode();
            }
        }
    }

    /// No echo and no line buffering while the terminal replies. Through `term`,
    /// so that a signal arriving meanwhile still gives the shell its mode back.
    fn quiet() -> io::Result<Restore> {
        if !io::stdin().is_terminal() {
            return Err(io::Error::other("stdin is not a terminal"));
        }
        let ours = !terminal::is_raw();
        terminal::enable_raw_mode()?;
        Ok(Restore { ours })
    }

    /// Writes `query` and feeds the reply to `push` until it returns true.
    /// False when the terminal did not finish in time.
    pub fn ask(
        query: &[u8],
        timeout: Duration,
        mut push: impl FnMut(u8) -> bool,
    ) -> io::Result<bool> {
        let _restore = quiet()?;
        let mut out = io::stdout().lock();
        out.write_all(query)?;
        out.flush()?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            let mut fds = PollFd {
                fd: 0,
                events: POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd, and a count of one.
            let ready = unsafe { poll(&mut fds, 1, left.as_millis() as c_int) };
            if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if ready <= 0 || (fds.revents != POLLIN && fds.revents != POLLIN | POLLHUP) {
                return Ok(false);
            }
            // Straight from the descriptor: std's stdin would buffer bytes that
            // poll can no longer see.
            let mut buf = [0u8; 64];
            // SAFETY: the pointer and length describe `buf`.
            let count = unsafe { read(0, buf.as_mut_ptr().cast(), buf.len()) };
            if count < 0 {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                return Ok(false);
            }
            if buf[..count as usize].iter().any(|&b| push(b)) {
                return Ok(true);
            }
        }
    }

    /// Cell size from the window size, where the terminal reports pixels.
    pub fn cell_size() -> Option<(u16, u16)> {
        let mut size = WinSize::default();
        // SAFETY: TIOCGWINSZ writes one struct winsize.
        if unsafe { ioctl(1, abi::TIOCGWINSZ, &mut size as *mut WinSize) } != 0 {
            return None;
        }
        let cell = (
            size.x.checked_div(size.cols)?,
            size.y.checked_div(size.rows)?,
        );
        (cell.0 > 0 && cell.1 > 0).then_some(cell)
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::io::{self, Write};
    use std::ptr::null_mut;
    use std::time::{Duration, Instant};

    type Handle = *mut c_void;
    const INVALID: Handle = -1isize as Handle;
    const GENERIC_READ_WRITE: u32 = 0xC000_0000;
    const SHARE_READ_WRITE: u32 = 3;
    const OPEN_EXISTING: u32 = 3;
    /// Processed input, line input and echo.
    const COOKED: u32 = 0x1 | 0x2 | 0x4;
    const WAIT_OBJECT_0: u32 = 0;
    const KEY_EVENT: u16 = 1;

    /// `INPUT_RECORD` seen as its key event, the only kind read here.
    #[repr(C)]
    #[derive(Default)]
    struct Record {
        kind: u16,
        padding: u16,
        key_down: i32,
        repeat: u16,
        key: u16,
        scan: u16,
        character: u16,
        control: u32,
    }

    unsafe extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            disposition: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn GetConsoleMode(handle: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: Handle, mode: u32) -> i32;
        fn WaitForSingleObject(handle: Handle, timeout_ms: u32) -> u32;
        fn ReadConsoleInputA(handle: Handle, record: *mut Record, len: u32, read: *mut u32) -> i32;
    }

    /// The console input, with its mode put back on drop.
    struct Console {
        handle: Handle,
        mode: u32,
    }

    impl Drop for Console {
        fn drop(&mut self) {
            // SAFETY: the handle is open and owned here; the mode was read from it.
            unsafe {
                SetConsoleMode(self.handle, self.mode);
                CloseHandle(self.handle);
            }
        }
    }

    fn quiet() -> io::Result<Console> {
        let name: Vec<u16> = "CONIN$\0".encode_utf16().collect();
        // SAFETY: a NUL terminated name, no security attributes, no template.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ_WRITE,
                SHARE_READ_WRITE,
                null_mut(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if handle == INVALID {
            return Err(io::Error::last_os_error());
        }
        let mut mode = 0;
        // SAFETY: the handle was just opened and `mode` is writable.
        if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: closing the handle opened above, once.
            unsafe { CloseHandle(handle) };
            return Err(error);
        }
        let console = Console { handle, mode };
        // SAFETY: an open console handle.
        if unsafe { SetConsoleMode(handle, mode & !COOKED) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(console)
    }

    /// Writes `query` and feeds the reply to `push` until it returns true.
    /// False when the terminal did not finish in time.
    pub fn ask(
        query: &[u8],
        timeout: Duration,
        mut push: impl FnMut(u8) -> bool,
    ) -> io::Result<bool> {
        let console = quiet()?;
        let mut out = io::stdout().lock();
        out.write_all(query)?;
        out.flush()?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // SAFETY: an open console handle.
            if left.is_zero()
                || unsafe { WaitForSingleObject(console.handle, left.as_millis() as u32) }
                    != WAIT_OBJECT_0
            {
                return Ok(false);
            }
            let mut record = Record::default();
            let mut count = 0;
            // SAFETY: room for exactly the one record asked for.
            if unsafe { ReadConsoleInputA(console.handle, &mut record, 1, &mut count) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if count == 1
                && record.kind == KEY_EVENT
                && record.key_down != 0
                && push(record.character as u8)
            {
                return Ok(true);
            }
        }
    }

    /// The console reports no pixel size.
    pub fn cell_size() -> Option<(u16, u16)> {
        None
    }
}

/// Elsewhere nothing is asked and half blocks are drawn.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(super) fn ask(
    _: &[u8],
    _: std::time::Duration,
    _: impl FnMut(u8) -> bool,
) -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(super) fn cell_size() -> Option<(u16, u16)> {
    None
}
