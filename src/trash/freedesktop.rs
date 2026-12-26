//! The freedesktop.org Trash specification 1.0: move the item into `files/`
//! and record where it came from in `info/<name>.trashinfo`.
//!
//! An item on the home file system goes to `$XDG_DATA_HOME/Trash`, one on
//! another volume to that volume's `.Trash/$uid` or `.Trash-$uid`, so the move
//! stays a rename. Where neither can be used the home trash is tried, and a
//! move that would have to cross devices is refused: copy-then-delete can lose
//! metadata or half a tree, and ADR 0017 D7 prefers an honest failure.

use std::ffi::{OsStr, OsString, c_char, c_long};
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The leading, portable part of `struct tm`; the padding covers the rest
/// (glibc and musl add `tm_gmtoff` and `tm_zone`).
#[repr(C)]
struct Tm {
    sec: i32,
    min: i32,
    hour: i32,
    mday: i32,
    mon: i32,
    year: i32,
    _rest: [u64; 8],
}

unsafe extern "C" {
    fn getuid() -> u32;
    fn localtime_r(time: *const c_long, out: *mut Tm) -> *mut c_char;
}

/// Trash `path` (absolute, parent canonical) and return where it now lives.
pub fn trash(path: &Path) -> Result<PathBuf, String> {
    // A missing source must fail before any trash folder is created for it.
    path.symlink_metadata().map_err(|e| e.to_string())?;
    let home = home_trash()?;
    let table = fs::read("/proc/mounts")
        .or_else(|_| fs::read("/etc/mtab"))
        .map_err(|e| format!("cannot read the mount table: {e}"))?;
    let mounts = mount_points(&table);
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { getuid() };
    place(path, &home, &mounts, uid)
}

/// The choice of trash folder, apart from the lookups so tests can fake them.
fn place(path: &Path, home: &Path, mounts: &[PathBuf], uid: u32) -> Result<PathBuf, String> {
    let resolved_home = resolve_existing(home);
    let top = top_dir(path, mounts);
    if path == top {
        return Err("a mount point cannot be trashed".to_string());
    }
    if resolved_home.starts_with(path) {
        return Err("the trash itself is inside it".to_string());
    }
    let failed = |e: io::Error| e.to_string();
    if top == top_dir(&resolved_home, mounts) {
        return move_into(path, &resolved_home, None).map_err(failed);
    }
    match volume_trash(top, uid).and_then(|dir| move_into(path, &dir, Some(top))) {
        Ok(there) => Ok(there),
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            move_into(path, &resolved_home, None).map_err(|home_error| {
                format!("this volume's trash: {e}; the home trash: {home_error}")
            })
        }
        Err(e) => Err(failed(e)),
    }
}

fn home_trash() -> Result<PathBuf, String> {
    let set = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(data) = set("XDG_DATA_HOME") {
        return Ok(PathBuf::from(data).join("Trash"));
    }
    match set("HOME") {
        Some(home) => Ok(PathBuf::from(home).join(".local/share/Trash")),
        None => Err("neither XDG_DATA_HOME nor HOME is set".to_string()),
    }
}

/// `path` with its longest existing prefix canonicalised.
fn resolve_existing(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(real) = ancestor.canonicalize()
            && let Ok(rest) = path.strip_prefix(ancestor)
        {
            return real.join(rest);
        }
    }
    path.to_path_buf()
}

/// Mount points, longest first. Field two of each line, with the `\040` style
/// octal escapes for spaces and the like undone.
fn mount_points(table: &[u8]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = table
        .split(|&b| b == b'\n')
        .filter_map(|line| line.split(|&b| b == b' ').filter(|f| !f.is_empty()).nth(1))
        .map(|field| {
            let mut bytes = Vec::with_capacity(field.len());
            let mut i = 0;
            while i < field.len() {
                let octal = field.get(i + 1..i + 4).and_then(|d| {
                    let text = std::str::from_utf8(d).ok()?;
                    u8::from_str_radix(text, 8).ok()
                });
                match octal {
                    Some(byte) if field[i] == b'\\' => {
                        bytes.push(byte);
                        i += 4;
                    }
                    _ => {
                        bytes.push(field[i]);
                        i += 1;
                    }
                }
            }
            PathBuf::from(OsString::from_vec(bytes))
        })
        .collect();
    out.sort_by_key(|p| std::cmp::Reverse(p.as_os_str().len()));
    out
}

fn top_dir<'a>(path: &Path, mounts: &'a [PathBuf]) -> &'a Path {
    mounts
        .iter()
        .find(|m| path.starts_with(m))
        .map_or(Path::new("/"), PathBuf::as_path)
}

/// The trash folder of the volume mounted at `top`.
fn volume_trash(top: &Path, uid: u32) -> io::Result<PathBuf> {
    // The shared `.Trash` counts only as a real directory with the sticky bit,
    // and our folder in it only if it is not a link someone else planted.
    let shared = top.join(".Trash");
    if let Ok(meta) = shared.symlink_metadata()
        && meta.is_dir()
        && meta.permissions().mode() & 0o1000 != 0
    {
        let ours = shared.join(uid.to_string());
        if ours.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Ok(ours);
        }
    }
    let own = top.join(format!(".Trash-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&own) {
        Ok(()) => Ok(own),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            if own.symlink_metadata()?.is_dir() {
                Ok(own)
            } else {
                Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    format!("{} is not a directory", own.display()),
                ))
            }
        }
        Err(e) => Err(e),
    }
}

/// Reserve a free name, write the record, rename the item in.
fn move_into(src: &Path, trash: &Path, top: Option<&Path>) -> io::Result<PathBuf> {
    let name = src
        .file_name()
        .ok_or_else(|| io::Error::from(ErrorKind::InvalidInput))?;
    let original = match top {
        Some(top) => src
            .strip_prefix(top)
            .map_err(|_| io::Error::from(ErrorKind::InvalidInput))?,
        None => src,
    };
    let record = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        encode(original),
        now_local()
    );
    let (files, info) = (trash.join("files"), trash.join("info"));
    for dir in [&files, &info] {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let is_dir = src.symlink_metadata()?.is_dir();
    for n in 1..10_000u32 {
        let suffix = if n > 1 {
            format!(".{n}")
        } else {
            String::new()
        };
        // The record is the longest name made from it, and a file system stops
        // at 255 bytes; the full original name is in the record itself.
        let keep = name.len().min(255 - ".trashinfo".len() - suffix.len());
        let mut candidate = OsStr::from_bytes(&name.as_bytes()[..keep]).to_os_string();
        candidate.push(suffix);
        let mut info_name = candidate.clone();
        info_name.push(".trashinfo");
        let info_path = info.join(info_name);
        // `create_new` is what reserves the name against a concurrent trash.
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let dest = files.join(&candidate);
        let moved = file
            .write_all(record.as_bytes())
            .and_then(|()| rename_no_replace(src, &dest, is_dir));
        match moved {
            Ok(()) => return Ok(dest),
            Err(e) => {
                let _ = fs::remove_file(&info_path);
                // An orphan in `files/` without a record: take the next name.
                if e.kind() != ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
        }
    }
    Err(io::Error::from(ErrorKind::AlreadyExists))
}

/// `rename` replaces whatever is at the destination, so claim it first with an
/// empty placeholder of the same kind, which `rename` may then replace.
fn rename_no_replace(src: &Path, dest: &Path, is_dir: bool) -> io::Result<()> {
    if is_dir {
        fs::create_dir(dest)?;
    } else {
        OpenOptions::new().write(true).create_new(true).open(dest)?;
    }
    fs::rename(src, dest).inspect_err(|_| {
        // Removes only the empty placeholder made above.
        let _ = if is_dir {
            fs::remove_dir(dest)
        } else {
            fs::remove_file(dest)
        };
    })
}

/// Percent-encode everything but unreserved characters and the separators.
fn encode(path: &Path) -> String {
    let mut out = String::new();
    for &b in OsStr::as_bytes(path.as_os_str()) {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(char::from(b));
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn now_local() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as c_long;
    let mut tm = Tm {
        sec: 0,
        min: 0,
        hour: 0,
        mday: 1,
        mon: 0,
        year: 70,
        _rest: [0; 8],
    };
    // SAFETY: `tm` is at least as large as the C struct and outlives the call.
    unsafe { localtime_r(&secs, &mut tm) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.year + 1900,
        tm.mon + 1,
        tm.mday,
        tm.hour,
        tm.min,
        tm.sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("sucher-fd-{tag}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn file(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    #[test]
    fn moves_into_the_home_trash_and_records_the_origin() {
        let s = Scratch::new("home");
        let src = s.0.join("a b/ü#.txt");
        file(&src, "one");
        let home = s.0.join("data/Trash");
        let there = place(&src, &home, &[PathBuf::from("/")], 1).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read_to_string(&there).unwrap(), "one");
        let info = fs::read_to_string(home.join("info/ü#.txt.trashinfo")).unwrap();
        let expected = format!("Path={}/a%20b/%C3%BC%23.txt\n", encode(&s.0));
        assert!(info.starts_with("[Trash Info]\n"), "{info}");
        assert!(info.contains(&expected), "{info}");
        assert_eq!(
            info.lines().nth(2).unwrap().len(),
            "DeletionDate=2026-01-01T00:00:00".len()
        );
    }

    #[test]
    fn never_overwrites_an_earlier_item_or_an_orphan() {
        let s = Scratch::new("twice");
        let home = s.0.join("Trash");
        let src = s.0.join("x");
        file(&home.join("files/x.2"), "orphan without a record");
        for body in ["first", "second"] {
            file(&src, body);
            place(&src, &home, &[], 1).unwrap();
        }
        let read = |n: &str| fs::read_to_string(home.join("files").join(n)).unwrap();
        assert_eq!(read("x"), "first");
        assert_eq!(read("x.2"), "orphan without a record");
        assert_eq!(read("x.3"), "second");
        assert!(!home.join("info/x.2.trashinfo").exists());
    }

    #[test]
    fn a_name_as_long_as_the_file_system_takes_can_still_be_trashed() {
        let s = Scratch::new("long");
        let home = s.0.join("Trash");
        let src = s.0.join("n".repeat(255));
        for body in ["first", "second"] {
            file(&src, body);
            let there = place(&src, &home, &[], 1).unwrap();
            assert_eq!(fs::read_to_string(there).unwrap(), body);
        }
    }

    #[test]
    fn directories_and_links_move_whole() {
        let s = Scratch::new("tree");
        let home = s.0.join("Trash");
        file(&s.0.join("d/sub/f"), "deep");
        file(&s.0.join("kept"), "target");
        std::os::unix::fs::symlink(s.0.join("kept"), s.0.join("link")).unwrap();
        let d = place(&s.0.join("d"), &home, &[], 1).unwrap();
        assert_eq!(fs::read_to_string(d.join("sub/f")).unwrap(), "deep");
        let l = place(&s.0.join("link"), &home, &[], 1).unwrap();
        assert!(l.symlink_metadata().unwrap().is_symlink());
        assert_eq!(fs::read_to_string(s.0.join("kept")).unwrap(), "target");
    }

    #[test]
    fn another_volume_uses_its_own_trash_with_a_relative_origin() {
        let s = Scratch::new("vol");
        let vol = s.0.join("vol");
        file(&vol.join("dir/f"), "v");
        let mounts = [vol.clone(), PathBuf::from("/")];
        let there = place(&vol.join("dir/f"), &s.0.join("Trash"), &mounts, 7).unwrap();
        assert_eq!(there, vol.join(".Trash-7/files/f"));
        let info = fs::read_to_string(vol.join(".Trash-7/info/f.trashinfo")).unwrap();
        assert!(info.contains("Path=dir/f\n"), "{info}");
    }

    #[test]
    fn a_planted_link_is_not_followed_as_a_volume_trash() {
        let s = Scratch::new("planted");
        let vol = s.0.join("vol");
        file(&vol.join("f"), "v");
        fs::create_dir_all(s.0.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(s.0.join("elsewhere"), vol.join(".Trash-7")).unwrap();
        let home = s.0.join("Trash");
        let there = place(&vol.join("f"), &home, std::slice::from_ref(&vol), 7).unwrap();
        assert_eq!(there, home.join("files/f"));
        assert_eq!(fs::read_dir(s.0.join("elsewhere")).unwrap().count(), 0);
    }

    #[test]
    fn refusals_leave_the_source_where_it_was() {
        let s = Scratch::new("refuse");
        let home = s.0.join("data/Trash");
        file(&s.0.join("data/keep"), "k");
        // The trash lives inside what is being trashed.
        assert!(place(&s.0.join("data"), &home, &[], 1).is_err());
        // A mount point.
        let mounts = [s.0.join("data")];
        assert!(place(&s.0.join("data"), &s.0.join("T"), &mounts, 1).is_err());
        // A trash that cannot be created.
        file(&s.0.join("blocker"), "");
        assert!(place(&s.0.join("data/keep"), &s.0.join("blocker/T"), &[], 1).is_err());
        assert_eq!(fs::read_to_string(s.0.join("data/keep")).unwrap(), "k");
        assert!(trash(&s.0.join("missing")).is_err());
    }

    #[test]
    fn mount_table_escapes() {
        let got = mount_points(b"a /mnt/with\\040space fs rw 0 0\nb / fs rw 0 0\n");
        assert_eq!(got, [PathBuf::from("/mnt/with space"), PathBuf::from("/")]);
    }
}
