//! Parallel, ignore-aware tree walk and literal content search for recursive
//! search (ADR 0007). std only.
//!
//! The rules are the ones ripgrep applies with its defaults, because that is what
//! users of `S` have seen so far: `.ignore` everywhere, `.gitignore`,
//! `.git/info/exclude` and `core.excludesFile` only inside a repository, parent
//! directories included, symlinks listed but never followed (the root is).
//!
//! [`run`] is the walk, [`Needle`] and [`Searcher`] are the `content:` search.

mod glob;
mod grep;
mod rules;

pub use grep::{Needle, Searcher};

use rules::{Global, Level, Verdict};
use std::ffi::{OsStr, OsString};
use std::fs::{self, FileType, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// More workers than this only add contention on the disk and the queue.
const MAX_THREADS: usize = 12;

/// What the visitor wants the walk to do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkState {
    Continue,
    /// Stop the whole walk, on every worker.
    Quit,
}

/// One entry below the root that no rule excluded.
pub struct Entry {
    path: PathBuf,
    kind: FileType,
}

impl Entry {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file_name(&self) -> &OsStr {
        self.path.file_name().unwrap_or(self.path.as_os_str())
    }

    /// False for a symlink to a directory: the walk does not follow it.
    pub fn is_dir(&self) -> bool {
        self.kind.is_dir()
    }

    /// Of the entry itself, so a symlink reports the link.
    pub fn metadata(&self) -> io::Result<Metadata> {
        fs::symlink_metadata(&self.path)
    }
}

/// An entry waiting for a worker, with the ignore rules of its directory.
struct Work {
    entry: Entry,
    rules: Arc<Level>,
    root: bool,
}

struct Queue {
    /// Work offered to whoever runs dry.
    items: Vec<Work>,
    idle: usize,
    quit: bool,
}

/// Each worker keeps its own stack and only takes the lock to share or to
/// fetch, so the walk goes depth first and the backlog stays small.
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    threads: usize,
    /// Mirrors of `idle` and `quit`, read without the lock.
    hungry: AtomicBool,
    stop: AtomicBool,
    global: Global,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn quit(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.lock().quit = true;
        self.wake.notify_all();
    }

    /// Give the older half of `local`, which holds the larger subtrees, away.
    fn share(&self, local: &mut Vec<Work>) {
        let mut q = self.lock();
        q.items.extend(local.drain(..local.len() / 2));
        self.hungry.store(false, Ordering::Relaxed);
        self.wake.notify_all();
    }

    /// Block until work is offered. `false` once the walk is over, which it is
    /// when every worker is in here.
    fn refill(&self, local: &mut Vec<Work>) -> bool {
        let mut q = self.lock();
        q.idle += 1;
        loop {
            if q.quit {
                return false;
            }
            if !q.items.is_empty() {
                let take = q.items.len().div_ceil(self.threads);
                let from = q.items.len() - take;
                local.extend(q.items.drain(from..));
                q.idle -= 1;
                return true;
            }
            if q.idle == self.threads {
                q.quit = true;
                self.wake.notify_all();
                return false;
            }
            self.hungry.store(true, Ordering::Relaxed);
            q = self.wake.wait(q).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Stops the walk when a visitor panics: the other workers would otherwise wait
/// for this one forever.
struct Alarm<'a>(&'a Shared);

impl Drop for Alarm<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.quit();
        }
    }
}

/// Walk everything below `root` and hand each surviving entry to a visitor, one
/// visitor per worker thread. Blocks until the walk ends. The root itself is not
/// visited, and unreadable directories are skipped.
pub fn run<F, V>(root: &Path, skip_hidden: bool, mut visitor: F)
where
    F: FnMut() -> V,
    V: FnMut(&Entry) -> WalkState + Send,
{
    // Follows a symlinked root: the user is standing in it.
    let Ok(md) = fs::metadata(root) else { return };
    if !md.is_dir() {
        return;
    }
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_THREADS);
    let shared = Shared {
        queue: Mutex::new(Queue {
            items: vec![Work {
                entry: Entry {
                    path: root.to_path_buf(),
                    kind: md.file_type(),
                },
                rules: Level::above(root),
                root: true,
            }],
            idle: 0,
            quit: false,
        }),
        wake: Condvar::new(),
        threads,
        hungry: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        global: Global::load(),
    };
    // All built before the first thread waits for its peers, so a panic here
    // cannot leave one behind.
    let visitors: Vec<V> = (0..threads).map(|_| visitor()).collect();
    std::thread::scope(|s| {
        for mut visit in visitors {
            let shared = &shared;
            s.spawn(move || {
                let _alarm = Alarm(shared);
                let mut local = Vec::new();
                while !shared.stop.load(Ordering::Relaxed) {
                    let Some(work) = local.pop() else {
                        match shared.refill(&mut local) {
                            true => continue,
                            false => break,
                        }
                    };
                    if !work.root && visit(&work.entry) == WalkState::Quit {
                        shared.quit();
                        break;
                    }
                    if work.entry.is_dir() {
                        expand(shared, &work, skip_hidden, &mut local);
                    }
                    if local.len() > 1 && shared.hungry.load(Ordering::Relaxed) {
                        shared.share(&mut local);
                    }
                }
            });
        }
    });
}

/// Read one directory and queue what its rules let through.
fn expand(shared: &Shared, work: &Work, skip_hidden: bool, local: &mut Vec<Work>) {
    let dir = &work.entry.path;
    let Ok(read) = fs::read_dir(dir) else { return };
    let entries: Vec<(OsString, PathBuf, FileType)> = read
        .filter_map(Result::ok)
        .filter_map(|e| Some((e.file_name(), e.path(), e.file_type().ok()?)))
        .collect();
    // The listing says which ignore files exist, which saves a stat for each.
    let has = |name: &str| entries.iter().any(|e| e.0 == name);
    let rules = work.rules.child(dir, has);
    let found = entries
        .into_iter()
        .filter(|(name, path, kind)| {
            match rules.verdict(&shared.global, path, kind.is_dir()) {
                Verdict::Ignore => false,
                // A `!.name` rule wins over the hidden filter.
                Verdict::Allow => true,
                Verdict::None => !(skip_hidden && is_hidden(name, path)),
            }
        })
        .map(|(_, path, kind)| Work {
            entry: Entry { path, kind },
            rules: Arc::clone(&rules),
            root: false,
        });
    local.extend(found);
}

/// A dot file. Windows also has an attribute for it.
fn is_hidden(name: &OsStr, _path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const HIDDEN: u32 = 2;
        if fs::symlink_metadata(_path).is_ok_and(|md| md.file_attributes() & HIDDEN != 0) {
            return true;
        }
    }
    name.as_encoded_bytes().starts_with(b".")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A temp tree that removes itself. `spec` is `(path, body)`; a path ending
    /// in `/` is an empty directory.
    pub(super) struct Tree(pub PathBuf);

    impl Tree {
        pub fn new(spec: &[(&str, &str)]) -> Tree {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "sucher-walk-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            for (path, body) in spec {
                let full = root.join(path);
                if path.ends_with('/') {
                    fs::create_dir_all(full).unwrap();
                } else {
                    fs::create_dir_all(full.parent().unwrap()).unwrap();
                    fs::write(full, body).unwrap();
                }
            }
            Tree(root)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn files(root: &Path, skip_hidden: bool) -> Vec<String> {
        let found = Mutex::new(Vec::new());
        run(root, skip_hidden, || {
            |e: &Entry| {
                if !e.is_dir() {
                    let rel = e.path().strip_prefix(root).unwrap();
                    let rel = rel.display().to_string().replace('\\', "/");
                    found.lock().unwrap().push(rel);
                }
                WalkState::Continue
            }
        });
        let mut v = found.into_inner().unwrap();
        v.sort();
        v
    }

    #[test]
    fn gitignore_counts_only_inside_a_repository() {
        let spec = [(".gitignore", "*.log\n"), ("a.log", ""), ("a.txt", "")];
        let plain = Tree::new(&spec);
        assert_eq!(files(&plain.0, true), ["a.log", "a.txt"]);
        let repo = Tree::new(&spec);
        fs::create_dir(repo.0.join(".git")).unwrap();
        assert_eq!(files(&repo.0, true), ["a.txt"]);
    }

    #[test]
    fn nested_parent_negated_and_anchored_rules() {
        let t = Tree::new(&[
            (".git/info/exclude", "excluded\n"),
            (".gitignore", "*.log\n/top\nbuild/\n**/gen/**\n[ab].tmp\n"),
            ("sub/.gitignore", "!keep.log\n"),
            ("sub/keep.log", ""),
            ("sub/drop.log", ""),
            ("sub/top", ""),
            ("sub/build", "a file, so the dir-only rule misses it"),
            ("sub/a.tmp", ""),
            ("sub/c.tmp", ""),
            ("sub/gen/x", ""),
            ("sub/excluded", ""),
            ("top", ""),
            ("build/out", ""),
        ]);
        assert_eq!(
            files(&t.0, true),
            ["sub/build", "sub/c.tmp", "sub/keep.log", "sub/top"]
        );
        // Started below the repository root, the parents still apply.
        assert_eq!(
            files(&t.0.join("sub"), true),
            ["build", "c.tmp", "keep.log", "top"]
        );
    }

    #[test]
    fn dot_ignore_beats_gitignore_and_a_whitelist_beats_hidden() {
        let t = Tree::new(&[
            (".ignore", "!a.log\n!.shown\n"),
            ("sub/.gitignore", "a.log\n"),
            ("sub/a.log", ""),
            (".shown", ""),
            (".not", ""),
            (".git/HEAD", ""),
        ]);
        assert_eq!(files(&t.0, true), [".shown", "sub/a.log"]);
        assert_eq!(files(&t.0, false).len(), 6);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_listed_not_followed_except_the_root() {
        let t = Tree::new(&[("real/f", "")]);
        std::os::unix::fs::symlink("real", t.0.join("link")).unwrap();
        std::os::unix::fs::symlink(".", t.0.join("real/loop")).unwrap();
        assert_eq!(files(&t.0, true), ["link", "real/f", "real/loop"]);
        assert_eq!(files(&t.0.join("link"), true), ["f", "loop"]);
    }

    #[test]
    fn a_very_deep_tree_is_walked() {
        let deep = format!("{}f", "d/".repeat(300));
        let t = Tree::new(&[(".git/HEAD", ""), (".gitignore", "x/**/y\n"), (&deep, "")]);
        assert_eq!(files(&t.0, true), [deep]);
    }

    #[test]
    fn quit_stops_every_worker() {
        let names: Vec<String> = (0..300).map(|i| format!("d{}/f{i}", i % 7)).collect();
        let spec: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "")).collect();
        let t = Tree::new(&spec);
        let seen = AtomicUsize::new(0);
        run(&t.0, true, || {
            |_: &Entry| {
                seen.fetch_add(1, Ordering::Relaxed);
                WalkState::Quit
            }
        });
        assert!(seen.load(Ordering::Relaxed) <= MAX_THREADS);
    }

    #[test]
    fn a_panicking_visitor_does_not_hang_the_walk() {
        let t = Tree::new(&[("a/b/c", ""), ("d/e", "")]);
        let out = std::panic::catch_unwind(|| run(&t.0, true, || |_: &Entry| panic!("boom")));
        assert!(out.is_err());
    }
}
