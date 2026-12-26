//! `-[NSFileManager trashItemAtURL:resultingItemURL:error:]` through the
//! Objective-C runtime. No Finder and no AppleScript: driving Finder needs the
//! Automation permission, and a terminal without it hangs on a prompt it never
//! shows (ADR 0017).

use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

type Id = *mut c_void;
type Sel = *const c_void;

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
    // Declared without arguments on purpose: every call casts it to the exact
    // signature of its method, which the arm64 calling convention requires.
    fn objc_msgSend();
}

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {}

/// `Class` or instance message with the given argument and return types.
macro_rules! msg {
    ($recv:expr, $sel:literal => $ret:ty $(, $arg:expr => $ty:ty)*) => {{
        let f: unsafe extern "C" fn(Id, Sel $(, $ty)*) -> $ret =
            std::mem::transmute(objc_msgSend as *const c_void);
        f($recv, sel_registerName($sel.as_ptr()) $(, $arg)*)
    }};
}

/// Drains the autoreleased URLs and errors, also on an early return. Needed
/// because this runs on a worker thread that has no pool of its own.
struct Pool(*mut c_void);

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: the value objc_autoreleasePoolPush returned on this thread.
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

/// Trash `path` (absolute) and return where it now lives.
pub fn trash(path: &Path) -> Result<PathBuf, String> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| "the path contains a NUL byte".to_string())?;
    let is_dir = path.symlink_metadata().is_ok_and(|m| m.is_dir());
    // SAFETY: every message matches the documented signature of its Foundation
    // method, the strings outlive the calls, and the objects returned are
    // autoreleased into `_pool`. BOOL is passed and read as one byte.
    unsafe {
        let _pool = Pool(objc_autoreleasePoolPush());
        let url: Id = msg!(objc_getClass(c"NSURL".as_ptr()),
            c"fileURLWithFileSystemRepresentation:isDirectory:relativeToURL:" => Id,
            c.as_ptr() => *const c_char, u8::from(is_dir) => u8, std::ptr::null_mut() => Id);
        // Never hand on a URL that names something else: bytes Foundation cannot
        // hold must fail here rather than trash a neighbour.
        if url.is_null() || path_of(url).as_deref() != Some(path) {
            return Err("Foundation cannot represent this path without changing it".to_string());
        }
        let manager: Id = msg!(objc_getClass(c"NSFileManager".as_ptr()), c"defaultManager" => Id);
        let mut result: Id = std::ptr::null_mut();
        let mut error: Id = std::ptr::null_mut();
        let ok: u8 = msg!(manager, c"trashItemAtURL:resultingItemURL:error:" => u8,
            url => Id, &mut result => *mut Id, &mut error => *mut Id);
        if ok == 0 {
            return Err(describe(error));
        }
        Ok(path_of(result).unwrap_or_default())
    }
}

/// SAFETY: `url` must be null or a live NSURL.
unsafe fn path_of(url: Id) -> Option<PathBuf> {
    if url.is_null() {
        return None;
    }
    let mut buf = vec![0u8; 4096];
    // SAFETY: `buf` has exactly the length that is passed.
    let ok: u8 = unsafe {
        msg!(url, c"getFileSystemRepresentation:maxLength:" => u8,
            buf.as_mut_ptr() => *mut u8, buf.len() => usize)
    };
    let text = CStr::from_bytes_until_nul(&buf).ok()?;
    (ok != 0).then(|| PathBuf::from(OsStr::from_bytes(text.to_bytes())))
}

/// SAFETY: `error` must be null or a live NSError.
unsafe fn describe(error: Id) -> String {
    let unknown = || "the system refused to trash it".to_string();
    if error.is_null() {
        return unknown();
    }
    // SAFETY: localizedDescription is an NSString, whose UTF8String is a NUL
    // terminated buffer that lives as long as the pool.
    unsafe {
        let text: Id = msg!(error, c"localizedDescription" => Id);
        if text.is_null() {
            return unknown();
        }
        let utf8: *const c_char = msg!(text, c"UTF8String" => *const c_char);
        if utf8.is_null() {
            return unknown();
        }
        CStr::from_ptr(utf8).to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_an_error_not_a_crash() {
        let err = trash(Path::new("/private/tmp/sucher-no-such-file")).unwrap_err();
        assert!(!err.is_empty());
    }

    /// Puts real items into the real Trash and removes exactly those again, so
    /// it is run by hand: `cargo test real_trash -- --ignored`.
    #[test]
    #[ignore = "writes to the user's Trash"]
    fn real_trash_round_trip() {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("sucher-trash-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder/sub")).unwrap();
        std::fs::write(dir.join("kept"), b"target").unwrap();
        std::os::unix::fs::symlink(dir.join("kept"), dir.join("link")).unwrap();
        std::os::unix::fs::symlink("nowhere", dir.join("broken")).unwrap();
        for name in [
            "plain.txt",
            "ünï 漢 \"q\" %41 #?.txt",
            ".hidden",
            "plain.txt",
        ] {
            std::fs::write(dir.join(name), name).unwrap();
            let there = trash(&dir.join(name)).unwrap();
            assert!(!dir.join(name).exists());
            assert_eq!(std::fs::read(&there).unwrap(), name.as_bytes(), "{there:?}");
            std::fs::remove_file(there).unwrap();
        }
        std::fs::write(dir.join("folder/sub/a"), b"deep").unwrap();
        let there = trash(&dir.join("folder")).unwrap();
        assert_eq!(std::fs::read(there.join("sub/a")).unwrap(), b"deep");
        std::fs::remove_dir_all(there).unwrap();
        for link in ["link", "broken"] {
            let there = trash(&dir.join(link)).unwrap();
            assert!(there.symlink_metadata().unwrap().is_symlink(), "{link}");
            assert!(dir.join(link).symlink_metadata().is_err());
            std::fs::remove_file(there).unwrap();
        }
        assert_eq!(std::fs::read(dir.join("kept")).unwrap(), b"target");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
