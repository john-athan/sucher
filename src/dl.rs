// Loading a shared library at runtime: `dlopen` on unix, `LoadLibraryExW` on
// Windows. It replaces `libloading` for the three libraries sucher resolves at
// first use (DuckDB, pdfium, the system SQLite). Declared by hand, since std
// already links the system library these live in.

use std::ffi::{OsStr, c_void};

#[cfg(unix)]
mod sys {
    use std::ffi::{c_char, c_int, c_void};

    pub const RTLD_LAZY: c_int = 1;
    // macOS defaults to RTLD_GLOBAL, so "local" has to be asked for there; on
    // Linux it is the default and its value is zero.
    #[cfg(target_vendor = "apple")]
    pub const RTLD_LOCAL: c_int = 4;
    #[cfg(not(target_vendor = "apple"))]
    pub const RTLD_LOCAL: c_int = 0;

    unsafe extern "C" {
        pub fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        pub fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        pub fn dlclose(handle: *mut c_void) -> c_int;
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::{c_char, c_void};

    /// Report a missing dependency as a failed call instead of a system dialog.
    pub const SEM_FAILCRITICALERRORS: u32 = 1;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        pub fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        pub fn FreeLibrary(module: *mut c_void) -> i32;
        pub fn SetThreadErrorMode(mode: u32, old: *mut u32) -> i32;
    }
}

/// An open shared library. Dropping it unloads the code, so whoever keeps
/// function pointers from [`Library::get`] has to keep this alive with them.
pub struct Library {
    handle: *mut c_void,
}

// SAFETY: a module handle is a process-wide token; the loader functions that
// take it are thread-safe.
unsafe impl Send for Library {}
// SAFETY: as above, `get` only reads the handle.
unsafe impl Sync for Library {}

impl Library {
    /// Load `path`; a bare file name is searched the way the system loader does.
    ///
    /// # Safety
    /// Loading runs the library's initialisers, so the file has to be trusted.
    pub unsafe fn new(path: impl AsRef<OsStr>) -> Result<Library, String> {
        let path = path.as_ref();
        let failed = || format!("cannot load library {}", path.to_string_lossy());
        #[cfg(unix)]
        let handle = {
            use std::os::unix::ffi::OsStrExt;
            let c = std::ffi::CString::new(path.as_bytes()).map_err(|_| failed())?;
            // SAFETY: `c` is NUL-terminated and outlives the call.
            unsafe { sys::dlopen(c.as_ptr(), sys::RTLD_LAZY | sys::RTLD_LOCAL) }
        };
        #[cfg(windows)]
        let handle = {
            use std::os::windows::ffi::OsStrExt;
            let mut wide: Vec<u16> = path.encode_wide().collect();
            if wide.contains(&0) {
                return Err(failed());
            }
            wide.push(0);
            let mut old = 0;
            // SAFETY: `wide` is NUL-terminated and outlives the call; the error
            // mode is per thread and restored right after.
            unsafe {
                let set = sys::SetThreadErrorMode(sys::SEM_FAILCRITICALERRORS, &mut old);
                let h = sys::LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0);
                if set != 0 {
                    sys::SetThreadErrorMode(old, std::ptr::null_mut());
                }
                h
            }
        };
        if handle.is_null() {
            return Err(failed());
        }
        Ok(Library { handle })
    }

    /// Look up `name` (with or without a trailing NUL) as a `T`, which has to be
    /// a function pointer.
    ///
    /// # Safety
    /// `T` must match the symbol's real signature, and the pointer must not be
    /// used after `self` is dropped.
    pub unsafe fn get<T: Copy>(&self, name: &[u8]) -> Result<T, String> {
        const { assert!(size_of::<T>() == size_of::<*mut c_void>()) };
        let bare = name.strip_suffix(&[0]).unwrap_or(name);
        let missing = || format!("symbol {} not found", String::from_utf8_lossy(bare));
        let c = std::ffi::CString::new(bare).map_err(|_| missing())?;
        // SAFETY: the handle is open for as long as `self` lives and `c` is
        // NUL-terminated.
        #[cfg(unix)]
        let p = unsafe { sys::dlsym(self.handle, c.as_ptr()) };
        #[cfg(windows)]
        let p = unsafe { sys::GetProcAddress(self.handle, c.as_ptr()) };
        if p.is_null() {
            return Err(missing());
        }
        // SAFETY: sizes are equal (asserted above) and the caller vouches that
        // `T` is the symbol's type.
        Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful load and is released once.
        #[cfg(unix)]
        unsafe {
            sys::dlclose(self.handle);
        }
        #[cfg(windows)]
        unsafe {
            sys::FreeLibrary(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A library every test machine has, and a function in it.
    #[cfg(target_vendor = "apple")]
    const SYSTEM: (&str, &[u8]) = ("/usr/lib/libSystem.B.dylib", b"strlen");
    #[cfg(all(unix, not(target_vendor = "apple")))]
    const SYSTEM: (&str, &[u8]) = ("libc.so.6", b"strlen");
    #[cfg(windows)]
    const SYSTEM: (&str, &[u8]) = ("kernel32.dll", b"lstrlenA");

    #[test]
    fn a_loaded_symbol_can_be_called() {
        // SAFETY: a system library, and the signature of `strlen`.
        unsafe {
            let lib = Library::new(SYSTEM.0).expect("system library");
            let len: unsafe extern "C" fn(*const u8) -> usize = lib.get(SYSTEM.1).unwrap();
            assert_eq!(len(c"four".as_ptr().cast()), 4);
            let mut terminated = SYSTEM.1.to_vec();
            terminated.push(0);
            assert!(lib.get::<unsafe extern "C" fn()>(&terminated).is_ok());
        }
    }

    #[test]
    fn missing_libraries_and_symbols_are_errors() {
        // SAFETY: nothing is found, so nothing runs.
        unsafe {
            assert!(Library::new("/nonexistent/libnope.so").is_err());
            assert!(Library::new("nul\0inside").is_err());
            let lib = Library::new(SYSTEM.0).expect("system library");
            let e = lib
                .get::<unsafe extern "C" fn()>(b"sucher_no_such_symbol")
                .unwrap_err();
            assert!(e.contains("sucher_no_such_symbol"), "{e}");
            assert!(lib.get::<unsafe extern "C" fn()>(b"a\0b").is_err());
        }
    }

    #[test]
    fn a_file_that_is_not_a_library_is_an_error() {
        let p = std::env::temp_dir().join(format!("sucher-dl-{}", std::process::id()));
        std::fs::write(&p, b"not a library").unwrap();
        // SAFETY: the loader rejects the file before running anything.
        assert!(unsafe { Library::new(&p) }.is_err());
        let _ = std::fs::remove_file(&p);
    }
}
