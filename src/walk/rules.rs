//! Which entries the ignore files exclude.

use super::glob::{self, Glob, Invalid};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Read limit per ignore or git config file. A compiled pattern takes up to a
/// hundred times its length, so this is what bounds memory.
const MAX_FILE: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    None,
    Ignore,
    /// A `!` rule named it.
    Allow,
}

#[derive(Clone, Copy)]
struct Rule {
    allow: bool,
    dir_only: bool,
}

/// The rules of one ignore file. The last matching line wins, so names are
/// indexed (files with thousands of them exist) and the rest is tried from the
/// end.
#[derive(Default)]
pub(super) struct Matcher {
    rules: Vec<Rule>,
    names: HashMap<Vec<u8>, Vec<usize>>,
    others: Vec<(usize, Glob)>,
}

impl Matcher {
    /// A missing or unreadable file is no rules. Only regular files are read: a
    /// FIFO or device would block or never end.
    fn load(path: &Path) -> Matcher {
        let mut m = Matcher::default();
        if !fs::metadata(path).is_ok_and(|md| md.is_file()) {
            return m;
        }
        let Ok(file) = File::open(path) else { return m };
        for (i, line) in BufReader::new(file.take(MAX_FILE)).lines().enumerate() {
            let line = match line {
                Ok(line) => line,
                Err(e) if e.kind() == ErrorKind::InvalidData => continue,
                Err(_) => break,
            };
            let line = match i {
                0 => line.trim_start_matches('\u{feff}'),
                _ => &line,
            };
            if m.add(line) == Err(Invalid::Fatal) {
                return Matcher::default();
            }
        }
        m
    }

    /// Add one line, with git's rules for comments, `!`, `/` and `**`.
    fn add(&mut self, mut line: &str) -> Result<(), Invalid> {
        if line.starts_with('#') {
            return Ok(());
        }
        line = trim_spaces(line);
        let mut rule = Rule {
            allow: false,
            dir_only: false,
        };
        let anchored;
        if line.starts_with("\\!") || line.starts_with("\\#") {
            line = &line[1..];
            anchored = false;
        } else {
            if let Some(rest) = line.strip_prefix('!') {
                rule.allow = true;
                line = rest;
            }
            let rest = line.strip_prefix('/');
            anchored = rest.is_some();
            line = rest.unwrap_or(line);
        }
        if line.is_empty() {
            return Ok(());
        }
        if let Some(rest) = line.strip_suffix('/') {
            rule.dir_only = true;
            line = rest.strip_suffix('\\').unwrap_or(rest);
        }
        let mut pattern = line.to_string();
        // Without a slash the pattern applies at any depth.
        if !anchored && !line.contains('/') && !(pattern.starts_with("**/") || pattern == "**") {
            pattern.insert_str(0, "**/");
        }
        // `dir/**` means what is inside, not `dir` itself.
        if pattern.ends_with("/**") {
            pattern.push_str("/*");
        }
        let index = self.rules.len();
        match glob::compile(&pattern)? {
            Glob::Name(name) => self.names.entry(name).or_default().push(index),
            other => self.others.push((index, other)),
        }
        self.rules.push(rule);
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Judge `path`, relative to the directory the file governs.
    fn verdict(&self, path: &[u8], is_dir: bool) -> Verdict {
        if self.is_empty() {
            return Verdict::None;
        }
        let applies = |i: usize| is_dir || !self.rules[i].dir_only;
        let name = path.rsplit(|&b| b == b'/').next().unwrap_or(path);
        let by_name = self
            .names
            .get(name)
            .and_then(|at| at.iter().rev().copied().find(|&i| applies(i)));
        let by_glob = self
            .others
            .iter()
            .rev()
            .take_while(|(i, _)| by_name.is_none_or(|n| *i > n))
            .find(|(i, g)| applies(*i) && g.matches(path))
            .map(|(i, _)| *i);
        match by_glob.or(by_name) {
            None => Verdict::None,
            Some(i) if self.rules[i].allow => Verdict::Allow,
            Some(_) => Verdict::Ignore,
        }
    }
}

/// Git drops trailing spaces unless a backslash holds the last one.
fn trim_spaces(line: &str) -> &str {
    let b = line.as_bytes();
    let (mut from, mut i) = (None, 0);
    while i < b.len() {
        match b[i] {
            b'\\' if i + 1 >= b.len() => return line,
            b'\\' => {
                i += 1;
                from = None;
            }
            b' ' => from = from.or(Some(i)),
            _ => from = None,
        }
        i += 1;
    }
    &line[..from.unwrap_or(line.len())]
}

/// `path` relative to `base` if it lies below it, otherwise unchanged, with the
/// `/` that patterns are written in. On bytes, because this runs for every entry
/// and every ancestor.
#[cfg(not(windows))]
fn relative<'a>(base: &Path, path: &'a Path) -> Cow<'a, [u8]> {
    let full = path.as_os_str().as_encoded_bytes();
    let base = base.as_os_str().as_encoded_bytes();
    Cow::Borrowed(match full.strip_prefix(base) {
        Some(rest) if base.ends_with(b"/") => rest,
        Some([b'/', rest @ ..]) => rest,
        _ => full,
    })
}

#[cfg(windows)]
fn relative<'a>(base: &Path, path: &'a Path) -> Cow<'a, [u8]> {
    let rest = path.strip_prefix(base).unwrap_or(path);
    let bytes = rest.as_os_str().as_encoded_bytes();
    bytes
        .iter()
        .map(|&b| if b == b'\\' { b'/' } else { b })
        .collect()
}

/// The ignore files of one directory, linked to those of its ancestors.
pub(super) struct Level {
    dir: PathBuf,
    ignore: Matcher,
    gitignore: Matcher,
    exclude: Matcher,
    /// This directory is the top of a repository.
    repo: bool,
    /// This one or an ancestor is: the git rules only count then.
    in_repo: bool,
    /// Set from the walk's root down: ancestors above it are matched against the
    /// canonical path, since the root may be reached through a symlink.
    walked: Option<Arc<Roots>>,
    parent: Option<Arc<Level>>,
}

struct Roots {
    given: PathBuf,
    canonical: PathBuf,
}

impl Level {
    /// The chain of everything above `root`.
    pub(super) fn above(root: &Path) -> Arc<Level> {
        let mut level = Arc::new(Level {
            dir: PathBuf::new(),
            ignore: Matcher::default(),
            gitignore: Matcher::default(),
            exclude: Matcher::default(),
            repo: false,
            in_repo: false,
            walked: None,
            parent: None,
        });
        let Ok(canonical) = root.canonicalize() else {
            return level;
        };
        let ancestors: Vec<&Path> = canonical.ancestors().skip(1).collect();
        for dir in ancestors.into_iter().rev() {
            level = Arc::new(Level::read(&level, dir, |_| true, None));
        }
        // Not a level with rules: it only carries the two spellings of the root
        // to the walked levels below.
        Arc::new(Level {
            dir: PathBuf::new(),
            ignore: Matcher::default(),
            gitignore: Matcher::default(),
            exclude: Matcher::default(),
            repo: false,
            in_repo: level.in_repo,
            walked: Some(Arc::new(Roots {
                given: root.to_path_buf(),
                canonical,
            })),
            parent: Some(level),
        })
    }

    fn is_silent(&self) -> bool {
        self.ignore.is_empty() && self.gitignore.is_empty() && self.exclude.is_empty()
    }

    /// The level of a walked directory. `has` says whether it lists a name.
    pub(super) fn child(self: &Arc<Level>, dir: &Path, has: impl Fn(&str) -> bool) -> Arc<Level> {
        Arc::new(Level::read(self, dir, has, self.walked.clone()))
    }

    fn read(
        parent: &Arc<Level>,
        dir: &Path,
        has: impl Fn(&str) -> bool,
        walked: Option<Arc<Roots>>,
    ) -> Level {
        let load = |name: &str| match has(name) {
            true => Matcher::load(&dir.join(name)),
            false => Matcher::default(),
        };
        let git = match has(".git") {
            true => fs::metadata(dir.join(".git")).ok(),
            false => None,
        };
        // Jujutsu repositories honour gitignore too.
        let repo = git.is_some() || (has(".jj") && dir.join(".jj").exists());
        let exclude = match &git {
            Some(md) => git_dir(dir, md.is_file())
                .map(|g| Matcher::load(&g.join("info/exclude")))
                .unwrap_or_default(),
            None => Matcher::default(),
        };
        Level {
            dir: dir.to_path_buf(),
            ignore: load(".ignore"),
            gitignore: load(".gitignore"),
            exclude,
            repo,
            in_repo: repo || parent.in_repo,
            walked,
            parent: Some(Arc::clone(parent)),
        }
    }

    /// Judge an entry of this directory. `.ignore` beats `.gitignore` beats
    /// `info/exclude` beats the global file, and within one kind the deepest
    /// file with an opinion wins.
    pub(super) fn verdict(&self, global: &Global, path: &Path, is_dir: bool) -> Verdict {
        let [mut ignore, mut gitignore, mut exclude] = [Verdict::None; 3];
        // Git rules stop at the repository the entry is in.
        let mut left_repo = false;
        let mut below_root = None;
        let mut level = Some(self);
        while let Some(l) = level {
            level = l.parent.as_deref();
            if l.is_silent() && !(l.walked.is_some() && l.dir.as_os_str().is_empty()) {
                left_repo |= l.repo;
                continue;
            }
            let candidate = match (&l.walked, &below_root) {
                (Some(roots), None) if l.dir.as_os_str().is_empty() => {
                    let rel = path.strip_prefix(&roots.given).unwrap_or(path);
                    below_root = Some(roots.canonical.join(rel));
                    continue;
                }
                (_, Some(full)) => relative(&l.dir, full),
                _ => relative(&l.dir, path),
            };
            if ignore == Verdict::None {
                ignore = l.ignore.verdict(&candidate, is_dir);
            }
            if self.in_repo && !left_repo {
                if gitignore == Verdict::None {
                    gitignore = l.gitignore.verdict(&candidate, is_dir);
                }
                if exclude == Verdict::None {
                    exclude = l.exclude.verdict(&candidate, is_dir);
                }
            }
            left_repo |= l.repo;
        }
        let global = || match self.in_repo {
            true => global.0.verdict(&relative(&global.1, path), is_dir),
            false => Verdict::None,
        };
        [ignore, gitignore, exclude]
            .into_iter()
            .find(|&v| v != Verdict::None)
            .unwrap_or_else(global)
    }
}

/// Where `info/exclude` lives. In a linked worktree `.git` is a file that points
/// to a directory whose `commondir` names the shared one.
fn git_dir(dir: &Path, is_file: bool) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    if !is_file {
        return Some(dot_git);
    }
    let real = PathBuf::from(first_line(&dot_git)?.strip_prefix("gitdir: ")?);
    let common = first_line(&real.join("commondir"))?;
    Some(match common.starts_with('.') {
        true => real.join(common),
        false => PathBuf::from(common),
    })
}

fn first_line(path: &Path) -> Option<String> {
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut line = String::new();
    BufReader::new(File::open(path).ok()?.take(1 << 16))
        .read_line(&mut line)
        .ok()?;
    Some(line.trim_end_matches(['\n', '\r']).to_string())
}

/// `core.excludesFile` and the directory its anchored patterns count from, which
/// is the process directory.
pub(super) struct Global(Matcher, PathBuf);

impl Global {
    pub(super) fn load() -> Global {
        let Ok(cwd) = std::env::current_dir() else {
            return Global(Matcher::default(), PathBuf::new());
        };
        let matcher = excludes_path().map(|p| Matcher::load(&p));
        Global(matcher.unwrap_or_default(), cwd)
    }
}

/// The first of git's config files that names an excludes file, else git's
/// default location.
fn excludes_path() -> Option<PathBuf> {
    let var = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    #[allow(deprecated)]
    let home = std::env::home_dir();
    let xdg = var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
    let configs = [
        var("GIT_CONFIG_GLOBAL"),
        home.as_ref().map(|h| h.join(".gitconfig")),
        xdg.as_ref().map(|x| x.join("git/config")),
        Some(var("GIT_CONFIG_SYSTEM").unwrap_or_else(|| "/etc/gitconfig".into())),
    ];
    configs
        .into_iter()
        .flatten()
        .find_map(|config| {
            let mut data = Vec::new();
            if !fs::metadata(&config).ok()?.is_file() {
                return None;
            }
            File::open(config)
                .ok()?
                .take(MAX_FILE)
                .read_to_end(&mut data)
                .ok()?;
            let value = std::str::from_utf8(excludes_value(&data)?).ok()?;
            Some(expand_tilde(value, home.as_deref()))
        })
        .or_else(|| xdg.map(|x| x.join("git/ignore")))
}

fn expand_tilde(value: &str, home: Option<&Path>) -> PathBuf {
    match (value.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            let mut s = home.as_os_str().to_os_string();
            s.push(rest);
            s.into()
        }
        _ => value.into(),
    }
}

/// The value of the first `excludesfile =` setting. Not an INI parser: this is
/// the same line-based reading ripgrep does, quotes optional, no spaces.
fn excludes_value(data: &[u8]) -> Option<&[u8]> {
    const KEY: &[u8] = b"excludesfile";
    let space = |b: u8| b.is_ascii_whitespace() || b == 0x0b;
    let skip = |mut i: usize| {
        while data.get(i).is_some_and(|&b| space(b)) {
            i += 1;
        }
        i
    };
    // Whether only blanks and at most one quote remain on the line.
    let ends = |mut i: usize| {
        let mut quoted = false;
        loop {
            match data.get(i) {
                None | Some(b'\n') => return true,
                Some(&b) if space(b) => i += 1,
                Some(b'"') if !quoted => {
                    quoted = true;
                    i += 1;
                }
                _ => return false,
            }
        }
    };
    let capture = |from: usize| {
        let mut to = from;
        while data.get(to).is_some_and(|&b| !space(b)) {
            to += 1;
            if ends(to) {
                return Some(&data[from..to]);
            }
        }
        None
    };
    let mut line_is_blank = true;
    for (i, &b) in data.iter().enumerate() {
        if line_is_blank
            && data[i..]
                .get(..KEY.len())
                .is_some_and(|k| k.eq_ignore_ascii_case(KEY))
        {
            let eq = skip(i + KEY.len());
            if data.get(eq) == Some(&b'=') {
                let at = skip(eq + 1);
                let unquoted = match data.get(at) {
                    Some(b'"') => capture(skip(at + 1)),
                    _ => None,
                };
                if let Some(value) = unquoted.or_else(|| capture(at)) {
                    return Some(value);
                }
            }
        }
        line_is_blank = b == b'\n' || (line_is_blank && space(b));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_setting() {
        let value =
            |s: &str| excludes_value(s.as_bytes()).map(|v| String::from_utf8_lossy(v).into_owned());
        assert_eq!(
            value("[core]\n\texcludesFile = ~/x\n").as_deref(),
            Some("~/x")
        );
        assert_eq!(
            value("excludesfile=\"/a b\"\nexcludesfile = \"/c\" ").as_deref(),
            Some("/c")
        );
        assert_eq!(value("# excludesfile = /no\n"), None);
        assert_eq!(value("excludesfile ="), None);
    }

    #[test]
    fn mangled_ignore_and_config_text_never_panics() {
        let seed = "[core]\n excludesFile = \"~/x\"\n!/a/**/{b,c[!d-f]}\\ \n[[:alpha:]]*?/\n\u{e9}[a-\u{e9}]\n";
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        for _ in 0..5000 {
            let mut data = seed.as_bytes().to_vec();
            for _ in 0..=next(10) {
                let at = next(data.len());
                match next(3) {
                    0 => data[at] ^= 1 << next(8),
                    1 => data[at] = b"*?[]{}!/\\,-"[next(11)],
                    _ => data.insert(at, data[next(data.len())]),
                }
            }
            data.truncate(next(data.len()) + 1);
            let _ = excludes_value(&data);
            let mut m = Matcher::default();
            for line in String::from_utf8_lossy(&data).lines() {
                let _ = m.add(line);
            }
            let _ = m.verdict(b"a/x/bd \xc3\xa9", false);
        }
    }

    #[test]
    fn line_syntax() {
        let mut m = Matcher::default();
        for line in ["#c", "a ", "b\\ ", "\\!c", "d/", "!e", "/f/**", "g}"] {
            let _ = m.add(line);
        }
        let v = |p: &str, dir| m.verdict(p.as_bytes(), dir);
        assert_eq!(v("x/a", false), Verdict::Ignore);
        assert_eq!(v("b ", false), Verdict::Ignore);
        assert_eq!(v("!c", false), Verdict::Ignore);
        assert_eq!(v("d", false), Verdict::None);
        assert_eq!(v("d", true), Verdict::Ignore);
        assert_eq!(v("e", false), Verdict::Allow);
        assert_eq!(v("f", true), Verdict::None);
        assert_eq!(v("f/x", false), Verdict::Ignore);
        assert_eq!(v("#c", false), Verdict::None);
    }
}
