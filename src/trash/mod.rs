//! "Move to trash", the only way anything leaves a path in sucher (ADR 0017 D7).
//!
//! Own code instead of the `trash` crate on macOS and Linux: macOS has one call
//! for it, and the freedesktop spec is a rename plus a small record. Windows
//! keeps the crate, since its Recycle Bin is COM.
//!
//! The rule every branch follows: move the item with one rename (or let the OS
//! do it), or report why not and leave it exactly where it was. Nothing here
//! unlinks, copies and deletes, or overwrites.

// Also built for tests on macOS, so its tests run where the code is written.
#[cfg(all(unix, any(test, not(target_os = "macos"))))]
#[cfg_attr(target_os = "macos", allow(dead_code))]
mod freedesktop;
#[cfg(target_os = "macos")]
mod macos;

use std::path::{Component, Path, PathBuf};

/// Send `path` to the system trash. A symlink goes itself, never its target.
pub fn delete(path: &Path) -> Result<(), String> {
    let full = full_path(path)?;
    send(&full)
}

#[cfg(target_os = "macos")]
fn send(full: &Path) -> Result<(), String> {
    macos::trash(full).map(drop)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn send(full: &Path) -> Result<(), String> {
    freedesktop::trash(full).map(drop)
}

#[cfg(windows)]
fn send(full: &Path) -> Result<(), String> {
    ::trash::delete(full).map_err(|e| e.to_string())
}

/// Absolute, with the PARENT canonicalised and the last component untouched, so
/// a symlink stays a symlink. `x/..` and `/` are refused: resolving only the
/// parent would turn the former into a different directory than was named.
fn full_path(path: &Path) -> Result<PathBuf, String> {
    let invalid = || format!("{} is not a path that can be trashed", path.display());
    if path.as_os_str().is_empty()
        || matches!(path.components().next_back(), Some(Component::ParentDir))
    {
        return Err(invalid());
    }
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let parent = absolute.parent().ok_or_else(invalid)?;
    let name = absolute.file_name().ok_or_else(invalid)?;
    let parent = parent
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", parent.display()))?;
    Ok(parent.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_what_names_no_entry_of_its_own() {
        for bad in ["", "/", "a/..", ".."] {
            assert!(full_path(Path::new(bad)).is_err(), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn resolves_the_parent_but_not_the_link() {
        let dir = std::env::temp_dir().join(format!("sucher-full-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("real")).unwrap();
        let _ = std::os::unix::fs::symlink(dir.join("real"), dir.join("link"));
        let got = full_path(&dir.join("link")).unwrap();
        assert!(got.ends_with("link"), "{got:?}");
        let inside = full_path(&dir.join("link/x")).unwrap();
        assert!(inside.ends_with("real/x"), "{inside:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
