//! The operating system: termios, the window size, signals and waiting for
//! input. Unix only; elsewhere every operation says that it is not supported.

use std::sync::atomic::{AtomicU8, Ordering};

/// What has been switched on and must be switched off again. Read from a signal
/// handler, so it is a plain atomic.
static SCREEN: AtomicU8 = AtomicU8::new(0);

pub(super) const ALTERNATE: u8 = 1;
pub(super) const MOUSE: u8 = 2;
pub(super) const CURSOR_HIDDEN: u8 = 4;

pub(super) const MOUSE_OFF: &[u8] = b"\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l";

pub(super) fn screen_set(flag: u8, on: bool) {
    if on {
        SCREEN.fetch_or(flag, Ordering::SeqCst);
    } else {
        SCREEN.fetch_and(!flag, Ordering::SeqCst);
    }
}

/// The sequences that undo what is on. A table rather than a built string, since
/// a signal handler must not allocate.
pub(super) fn screen_undo() -> &'static [u8] {
    macro_rules! undo {
        ($($part:expr),*) => { concat!($($part),*).as_bytes() };
    }
    macro_rules! mouse {
        () => {
            "\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l"
        };
    }
    const TABLE: [&[u8]; 8] = [
        b"",
        undo!("\x1b[0m\x1b[?1049l"),
        undo!(mouse!()),
        undo!(mouse!(), "\x1b[0m\x1b[?1049l"),
        undo!("\x1b[?25h"),
        undo!("\x1b[0m\x1b[?25h\x1b[?1049l"),
        undo!(mouse!(), "\x1b[?25h"),
        undo!(mouse!(), "\x1b[0m\x1b[?25h\x1b[?1049l"),
    ];
    TABLE[usize::from(SCREEN.load(Ordering::SeqCst) & 7)]
}

/// What ended a wait.
#[cfg_attr(not(unix), allow(dead_code))]
pub(super) enum Woke {
    Nothing,
    Input(usize),
    Resize,
}

#[cfg(unix)]
pub(super) use unix::{Source, disable_raw_mode, enable_raw_mode, is_raw, window_size};

#[cfg(unix)]
pub(super) mod unix {
    use std::cell::UnsafeCell;
    use std::ffi::{c_int, c_long, c_void};
    use std::fs::File;
    use std::io::{self, IsTerminal, Read};
    use std::os::fd::{AsRawFd, IntoRawFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Mutex, Once, PoisonError};
    use std::time::Duration;

    use super::super::terminal::WindowSize;
    use super::{Woke, screen_undo};

    /// A `struct termios`, never looked into: the C library fills it, makes it
    /// raw and takes it back. Larger than the struct on every Unix (60 bytes on
    /// Linux, 72 on macOS), so no per-target layout can be wrong.
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub(crate) struct Termios(pub [u8; 256]);

    #[repr(C)]
    pub(crate) struct Winsize {
        pub rows: u16,
        pub columns: u16,
        pub width: u16,
        pub height: u16,
    }

    #[repr(C)]
    pub(crate) struct Timeval {
        pub seconds: c_long,
        #[cfg(target_vendor = "apple")]
        pub microseconds: i32,
        #[cfg(not(target_vendor = "apple"))]
        pub microseconds: c_long,
    }

    /// An `fd_set`: 1024 bits. Words of 64 bits put descriptor n where the C
    /// side's narrower words do on every little-endian target.
    #[repr(C)]
    pub(crate) struct FdSet(pub [u64; 16]);

    pub(crate) const TCSANOW: c_int = 0;
    pub(crate) const SIGHUP: c_int = 1;
    pub(crate) const SIGINT: c_int = 2;
    pub(crate) const SIGQUIT: c_int = 3;
    pub(crate) const SIGTERM: c_int = 15;
    pub(crate) const SIGWINCH: c_int = 28;
    pub(crate) const SIG_DFL: usize = 0;

    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    ))]
    pub(crate) const TIOCGWINSZ: u64 = 0x4008_7468;
    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )))]
    pub(crate) const TIOCGWINSZ: u64 = 0x5413;

    #[cfg(target_env = "musl")]
    type IoctlRequest = c_int;
    #[cfg(not(target_env = "musl"))]
    type IoctlRequest = std::ffi::c_ulong;

    unsafe extern "C" {
        fn tcgetattr(fd: c_int, termios: *mut Termios) -> c_int;
        fn tcsetattr(fd: c_int, actions: c_int, termios: *const Termios) -> c_int;
        fn cfmakeraw(termios: *mut Termios);
        fn ioctl(fd: c_int, request: IoctlRequest, ...) -> c_int;
        #[cfg_attr(
            all(target_os = "macos", target_arch = "x86_64"),
            link_name = "select$1050"
        )]
        fn select(
            count: c_int,
            read: *mut FdSet,
            write: *mut FdSet,
            error: *mut FdSet,
            timeout: *mut Timeval,
        ) -> c_int;
        fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
        fn write(fd: c_int, buffer: *const c_void, count: usize) -> isize;
        fn isatty(fd: c_int) -> c_int;
        // `signal`, not `sigaction`: the latter's struct differs between C
        // libraries and architectures. glibc, musl and the BSDs give `signal`
        // the persistent, restarting behaviour that is wanted here.
        fn signal(signum: c_int, handler: usize) -> usize;
        fn raise(signum: c_int) -> c_int;
    }

    fn check(result: c_int) -> io::Result<()> {
        if result == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Standard input, or the controlling terminal when input is piped.
    struct Tty {
        fd: RawFd,
        _file: Option<File>,
    }

    fn tty() -> io::Result<Tty> {
        if io::stdin().is_terminal() {
            return Ok(Tty { fd: 0, _file: None });
        }
        let file = File::options().read(true).write(true).open("/dev/tty")?;
        Ok(Tty {
            fd: file.as_raw_fd(),
            _file: Some(file),
        })
    }

    /// The mode to go back to, where a signal handler can reach it: `SAVED_FD`
    /// is -1 until `SAVED` is written, and `SAVED` is only written while it is.
    struct Saved(UnsafeCell<Termios>);
    // SAFETY: writes happen under `MODE` with `SAVED_FD` at -1, reads only after
    // the release store of a descriptor.
    unsafe impl Sync for Saved {}
    static SAVED: Saved = Saved(UnsafeCell::new(Termios([0; 256])));
    static SAVED_FD: AtomicI32 = AtomicI32::new(-1);
    /// Serialises the two mode changes and keeps `/dev/tty` open meanwhile.
    static MODE: Mutex<Option<Tty>> = Mutex::new(None);

    pub(in super::super) fn is_raw() -> bool {
        SAVED_FD.load(Ordering::Acquire) >= 0
    }

    pub(in super::super) fn enable_raw_mode() -> io::Result<()> {
        let mut mode = MODE.lock().unwrap_or_else(PoisonError::into_inner);
        if mode.is_some() {
            return Ok(());
        }
        let tty = tty()?;
        let mut termios = Termios([0; 256]);
        // SAFETY: the buffer is at least as large as a termios and aligned.
        check(unsafe { tcgetattr(tty.fd, &mut termios) })?;
        // SAFETY: as above; `SAVED_FD` is -1, so nothing reads `SAVED` now.
        unsafe { SAVED.0.get().write(termios) };
        SAVED_FD.store(tty.fd, Ordering::Release);
        restore_on_signals();
        // SAFETY: `termios` was filled by tcgetattr.
        unsafe { cfmakeraw(&mut termios) };
        // SAFETY: a valid termios, only read.
        if let Err(e) = check(unsafe { tcsetattr(tty.fd, TCSANOW, &termios) }) {
            SAVED_FD.store(-1, Ordering::Release);
            return Err(e);
        }
        *mode = Some(tty);
        Ok(())
    }

    pub(in super::super) fn disable_raw_mode() -> io::Result<()> {
        let mut mode = MODE.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(tty) = mode.as_ref() else {
            return Ok(());
        };
        // SAFETY: `SAVED` holds what tcgetattr returned for this descriptor.
        check(unsafe { tcsetattr(tty.fd, TCSANOW, SAVED.0.get()) })?;
        SAVED_FD.store(-1, Ordering::Release);
        *mode = None;
        Ok(())
    }

    /// Put the terminal back and die of the signal after all. Only calls that are
    /// safe in a signal handler.
    extern "C" fn die(signum: c_int) {
        let undo = screen_undo();
        // SAFETY: isatty and write are async-signal-safe; the bytes are static.
        unsafe {
            if !undo.is_empty() && isatty(1) == 1 {
                // ST first: the signal may have cut an image transfer in two.
                write(1, b"\x1b\\".as_ptr().cast(), 2);
                write(1, undo.as_ptr().cast(), undo.len());
            }
        }
        let fd = SAVED_FD.load(Ordering::Acquire);
        // SAFETY: a non-negative `fd` means `SAVED` is written and stays put;
        // tcsetattr, signal and raise are async-signal-safe.
        unsafe {
            if fd >= 0 {
                tcsetattr(fd, TCSANOW, SAVED.0.get());
            }
            signal(signum, SIG_DFL);
            raise(signum);
        }
    }

    /// Without this a `kill` or a closed window leaves the shell in raw mode. A
    /// signal that was ignored or handled by someone else is left as it was.
    fn restore_on_signals() {
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            for signum in [SIGHUP, SIGINT, SIGQUIT, SIGTERM] {
                let handler = die as extern "C" fn(c_int) as usize;
                // SAFETY: `die` has the signature of a handler and only does
                // what a handler may.
                unsafe {
                    let previous = signal(signum, handler);
                    if previous != SIG_DFL {
                        signal(signum, previous);
                    }
                }
            }
        });
    }

    pub(in super::super) fn window_size() -> io::Result<WindowSize> {
        // The controlling terminal first: stdout may be a pipe.
        let file = File::open("/dev/tty");
        let fd = file.as_ref().map_or(1, |f| f.as_raw_fd());
        let mut size = Winsize {
            rows: 0,
            columns: 0,
            width: 0,
            height: 0,
        };
        // SAFETY: TIOCGWINSZ writes one winsize through the pointer.
        check(unsafe { ioctl(fd, TIOCGWINSZ as IoctlRequest, &mut size as *mut Winsize) })?;
        Ok(WindowSize {
            rows: size.rows,
            columns: size.columns,
            width: size.width,
            height: size.height,
        })
    }

    /// The write end of the pipe that turns SIGWINCH into something `select`
    /// sees, and whether a byte is already in it.
    static RESIZE_FD: AtomicI32 = AtomicI32::new(-1);
    static RESIZE_PENDING: AtomicBool = AtomicBool::new(false);

    extern "C" fn resized(_: c_int) {
        // At most one byte is ever in the pipe, so the write cannot fail and
        // disturb the errno of the interrupted code.
        if !RESIZE_PENDING.swap(true, Ordering::SeqCst) {
            // SAFETY: write is async-signal-safe and reads one static byte.
            unsafe { write(RESIZE_FD.load(Ordering::SeqCst), b"w".as_ptr().cast(), 1) };
        }
    }

    /// The descriptors that can be read, or `None` after `timeout` or a signal
    /// (the caller then waits again).
    fn readable(fds: &[RawFd], timeout: Option<Duration>) -> io::Result<Option<FdSet>> {
        let highest = fds.iter().copied().max().unwrap_or(0);
        if highest >= 1024 {
            return Err(io::Error::other("file descriptor too high for select"));
        }
        let mut set = FdSet([0; 16]);
        for &fd in fds {
            set.0[fd as usize / 64] |= 1 << (fd % 64);
        }
        let mut time = timeout.map(|t| Timeval {
            seconds: t.as_secs().min(1 << 30) as c_long,
            microseconds: t.subsec_micros() as _,
        });
        let time = time
            .as_mut()
            .map_or(std::ptr::null_mut(), |t| t as *mut Timeval);
        // SAFETY: the set and timeout are valid for the call, and every
        // descriptor in the set is below both `highest + 1` and 1024.
        let ready = unsafe {
            select(
                highest + 1,
                &mut set,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                time,
            )
        };
        if ready == -1 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(None)
            } else {
                Err(error)
            };
        }
        Ok((ready > 0).then_some(set))
    }

    pub(in super::super) struct Source {
        tty: Tty,
        resize: UnixStream,
    }

    impl Source {
        pub(in super::super) fn open() -> io::Result<Self> {
            let tty = tty()?;
            let (resize, notify) = UnixStream::pair()?;
            // Lives as long as the process, like the handler that uses it.
            RESIZE_FD.store(notify.into_raw_fd(), Ordering::SeqCst);
            // SAFETY: `resized` has the signature of a handler and only does
            // what a handler may.
            unsafe { signal(SIGWINCH, resized as extern "C" fn(c_int) as usize) };
            Ok(Self { tty, resize })
        }

        /// Whether input arrives within `timeout`.
        pub(in super::super) fn input_within(&self, timeout: Duration) -> io::Result<bool> {
            Ok(readable(&[self.tty.fd], Some(timeout))?.is_some())
        }

        /// Wait for input or a resize. `select`, because macOS cannot `poll` or
        /// kqueue `/dev/tty`.
        pub(in super::super) fn wait(
            &mut self,
            timeout: Option<Duration>,
            buffer: &mut [u8],
        ) -> io::Result<Woke> {
            let (input, resize) = (self.tty.fd, self.resize.as_raw_fd());
            let Some(set) = readable(&[input, resize], timeout)? else {
                return Ok(Woke::Nothing);
            };
            let is_set = |fd: RawFd| set.0[fd as usize / 64] & (1 << (fd % 64)) != 0;
            if is_set(resize) {
                let mut byte = [0u8; 1];
                self.resize.read_exact(&mut byte)?;
                RESIZE_PENDING.store(false, Ordering::SeqCst);
                return Ok(Woke::Resize);
            }
            if is_set(input) {
                // SAFETY: at most `buffer.len()` bytes are written to it.
                let n = unsafe { read(input, buffer.as_mut_ptr().cast(), buffer.len()) };
                return match n {
                    // The terminal is gone. Waiting again would spin.
                    0 => Err(io::ErrorKind::UnexpectedEof.into()),
                    n if n > 0 => Ok(Woke::Input(n as usize)),
                    _ => {
                        let error = io::Error::last_os_error();
                        match error.kind() {
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock => {
                                Ok(Woke::Nothing)
                            }
                            _ => Err(error),
                        }
                    }
                };
            }
            Ok(Woke::Nothing)
        }
    }
}

#[cfg(not(unix))]
pub(super) use other::{Source, disable_raw_mode, enable_raw_mode, is_raw, window_size};

#[cfg(not(unix))]
mod other {
    use std::io;
    use std::time::Duration;

    use super::super::terminal::WindowSize;
    use super::Woke;

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "the interactive viewer needs a Unix terminal (macOS or Linux)",
        )
    }

    pub(in super::super) fn is_raw() -> bool {
        false
    }

    pub(in super::super) fn enable_raw_mode() -> io::Result<()> {
        Err(unsupported())
    }

    pub(in super::super) fn disable_raw_mode() -> io::Result<()> {
        Ok(())
    }

    pub(in super::super) fn window_size() -> io::Result<WindowSize> {
        Err(unsupported())
    }

    pub(in super::super) struct Source;

    impl Source {
        pub(in super::super) fn open() -> io::Result<Self> {
            Err(unsupported())
        }

        pub(in super::super) fn input_within(&self, _: Duration) -> io::Result<bool> {
            Err(unsupported())
        }

        pub(in super::super) fn wait(
            &mut self,
            _: Option<Duration>,
            _: &mut [u8],
        ) -> io::Result<Woke> {
            Err(unsupported())
        }
    }
}
