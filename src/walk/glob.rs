//! One gitignore pattern, compiled. The dialect is the one the `ignore` and
//! `globset` crates speak (Unlicense/MIT), quirks included, since those decide
//! which files a user has been seeing: matching is on bytes, `*`, `?` and
//! classes never cross `/`, `{a,b}` alternates, an unclosed `[` is a literal.
//!
//! Matching runs all states of the pattern side by side, so it never backtracks.

/// Longer patterns are dropped: matching costs pattern length times path length.
const MAX_PATTERN: usize = 4096;
const MAX_ALTERNATE_DEPTH: usize = 100;

#[derive(Debug)]
enum Token {
    Literal(char),
    /// `?`
    Any,
    /// `*`
    Star,
    /// `**/` at the start.
    Prefix,
    /// `/**` at the end.
    Suffix,
    /// `/**/`
    Middle,
    Class(bool, Vec<(char, char)>),
    Alternates(Vec<Vec<Token>>),
}

pub(super) enum Glob {
    /// The path ends in exactly this name (`**/name`, by far the most common).
    Name(Vec<u8>),
    /// The name ends like this (`**/*.ext`).
    NameSuffix(Vec<u8>),
    Program {
        /// Literal ends every match must have, which rejects most paths without
        /// running the program.
        head: Vec<u8>,
        tail: Vec<u8>,
        ops: Vec<Op>,
    },
}

pub(super) enum Op {
    Byte(u8),
    /// A set of bytes, one bit each.
    Set([u64; 4]),
    Split(usize, usize),
    Jump(usize),
    Match,
}

/// Why a line yields no glob. `Fatal` is the odd one: the pattern parses but
/// cannot be compiled, which voids the whole ignore file.
#[derive(Debug, PartialEq)]
pub(super) enum Invalid {
    Line,
    Fatal,
}

pub(super) fn compile(pattern: &str) -> Result<Glob, Invalid> {
    if pattern.len() > MAX_PATTERN {
        return Err(Invalid::Line);
    }
    let tokens = parse(pattern)?;
    if let [Token::Prefix, rest @ ..] = tokens.as_slice() {
        let (star, rest) = match rest {
            [Token::Star, rest @ ..] => (true, rest),
            rest => (false, rest),
        };
        let literal: Option<String> = rest
            .iter()
            .map(|t| match t {
                Token::Literal(c) if *c != '/' => Some(*c),
                _ => None,
            })
            .collect();
        if let Some(literal) = literal.filter(|l| !l.is_empty()) {
            return Ok(match star {
                true => Glob::NameSuffix(literal.into_bytes()),
                false => Glob::Name(literal.into_bytes()),
            });
        }
    }
    let mut ops = Vec::new();
    // A lone `**` matches everything.
    if let [Token::Prefix] = tokens.as_slice() {
        star(&mut ops, set(true, &[]));
    } else {
        emit(&tokens, &mut ops)?;
    }
    ops.push(Op::Match);
    let literal = |t: &Token| match t {
        Token::Literal(c) => Some(*c),
        _ => None,
    };
    let head: String = tokens.iter().map_while(literal).collect();
    let mut tail: Vec<char> = tokens.iter().rev().map_while(literal).collect();
    tail.reverse();
    Ok(Glob::Program {
        head: head.into_bytes(),
        tail: String::from_iter(tail).into_bytes(),
        ops,
    })
}

fn parse(pattern: &str) -> Result<Vec<Token>, Invalid> {
    let chars: Vec<char> = pattern.chars().collect();
    // The innermost branch is last; `open` marks where each `{` began.
    let mut branches: Vec<Vec<Token>> = vec![Vec::new()];
    let mut open: Vec<usize> = Vec::new();
    let mut unclosed = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        let token = match c {
            '?' => Token::Any,
            '*' => {
                stars(&chars, &mut i, &mut branches);
                continue;
            }
            '[' if !unclosed => match class(&chars, i)? {
                Some((token, next)) => {
                    i = next;
                    token
                }
                None => {
                    unclosed = true;
                    Token::Literal('[')
                }
            },
            '{' => {
                if open.len() >= MAX_ALTERNATE_DEPTH {
                    return Err(Invalid::Line);
                }
                open.push(branches.len());
                branches.push(Vec::new());
                continue;
            }
            '}' => {
                let start = open.pop().ok_or(Invalid::Line)?;
                Token::Alternates(branches.drain(start..).collect())
            }
            ',' if !open.is_empty() => {
                branches.push(Vec::new());
                continue;
            }
            '\\' => {
                let c = *chars.get(i).ok_or(Invalid::Line)?;
                i += 1;
                Token::Literal(c)
            }
            c => Token::Literal(c),
        };
        branches.last_mut().ok_or(Invalid::Line)?.push(token);
    }
    match (branches.pop(), branches.is_empty()) {
        (Some(tokens), true) => Ok(tokens),
        _ => Err(Invalid::Line),
    }
}

/// Handle a `*` at `chars[*i - 1]`. `**` is only recursive as a whole path
/// component; anywhere else it is two plain stars.
fn stars(chars: &[char], i: &mut usize, branches: &mut [Vec<Token>]) {
    let nested = branches.len() > 1;
    let prev = i.checked_sub(2).map(|p| chars[p]);
    let Some(branch) = branches.last_mut() else {
        return;
    };
    if chars.get(*i) != Some(&'*') {
        branch.push(Token::Star);
        return;
    }
    *i += 1;
    let next = chars.get(*i).copied();
    if branch.is_empty() {
        if next.is_none_or(|c| c == '/') {
            branch.push(Token::Prefix);
            *i += 1;
        } else {
            branch.extend([Token::Star, Token::Star]);
        }
        return;
    }
    if prev != Some('/') && (!nested || !matches!(prev, Some(',' | '{'))) {
        branch.extend([Token::Star, Token::Star]);
        return;
    }
    let at_end = match next {
        None => true,
        Some(',' | '}') if nested => true,
        Some('/') => {
            *i += 1;
            false
        }
        _ => {
            branch.extend([Token::Star, Token::Star]);
            return;
        }
    };
    // What precedes is the `/` (or an earlier `**`) that this one absorbs.
    let token = match branch.pop() {
        Some(t @ (Token::Prefix | Token::Suffix)) => t,
        _ if at_end => Token::Suffix,
        _ => Token::Middle,
    };
    branch.push(token);
}

/// Parse a class starting after `[`. `None` when it never closes.
fn class(chars: &[char], mut i: usize) -> Result<Option<(Token, usize)>, Invalid> {
    let negated = matches!(chars.get(i), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut ranges: Vec<(char, char)> = Vec::new();
    let mut first = true;
    let mut in_range = false;
    loop {
        let Some(&c) = chars.get(i) else {
            return Ok(None);
        };
        i += 1;
        match c {
            ']' if !first => break,
            ']' => ranges.push((']', ']')),
            '-' if first => ranges.push(('-', '-')),
            '-' if !in_range => in_range = true,
            '[' if !in_range && chars.get(i) == Some(&':') => match posix(chars, i + 1) {
                Some((named, next)) => {
                    // An unknown name is consumed and leaves only the `[`.
                    ranges.extend_from_slice(named.unwrap_or(&[('[', '[')]));
                    i = next;
                }
                None => ranges.push(('[', '[')),
            },
            c => {
                match ranges.last_mut() {
                    Some(last) if in_range => {
                        if c < last.0 {
                            return Err(Invalid::Line);
                        }
                        last.1 = c;
                    }
                    _ => ranges.push((c, c)),
                }
                in_range = false;
            }
        }
        first = false;
    }
    if in_range {
        ranges.push(('-', '-'));
    }
    Ok(Some((Token::Class(negated, ranges), i)))
}

/// A class's ranges, or `None` for a name that is not one, and where it ends.
type Named = (Option<&'static [(char, char)]>, usize);

/// `[:name:]` inside a class, from just after the first colon.
fn posix(chars: &[char], mut i: usize) -> Option<Named> {
    let mut name = String::new();
    loop {
        let c = *chars.get(i)?;
        i += 1;
        if c == ':' && chars.get(i) == Some(&']') {
            break;
        }
        if !c.is_ascii_lowercase() || name.len() >= 8 {
            return None;
        }
        name.push(c);
    }
    let ranges: Option<&[(char, char)]> = Some(match name.as_str() {
        "alnum" => &[('0', '9'), ('A', 'Z'), ('a', 'z')],
        "alpha" => &[('A', 'Z'), ('a', 'z')],
        "blank" => &[('\t', '\t'), (' ', ' ')],
        "cntrl" => &[('\x00', '\x1f'), ('\x7f', '\x7f')],
        "digit" => &[('0', '9')],
        "graph" => &[('!', '~')],
        "lower" => &[('a', 'z')],
        "print" => &[(' ', '~')],
        "punct" => &[('!', '/'), (':', '@'), ('[', '`'), ('{', '~')],
        "space" => &[('\t', '\r'), (' ', ' ')],
        "upper" => &[('A', 'Z')],
        "xdigit" => &[('0', '9'), ('A', 'F'), ('a', 'f')],
        _ => return Some((None, i + 1)),
    });
    Some((ranges, i + 1))
}

/// A byte set that never holds `/`, the rule for every wildcard.
fn set(negated: bool, ranges: &[(u8, u8)]) -> [u64; 4] {
    let mut bits = [0u64; 4];
    for &(a, b) in ranges {
        for x in a..=b {
            bits[usize::from(x >> 6)] |= 1 << (x & 63);
        }
    }
    if negated {
        bits = bits.map(|w| !w);
    }
    bits
}

/// The bytes a class stands for. Matching is per byte, so a non-ASCII class
/// member contributes its UTF-8 bytes one by one, and a range with non-ASCII
/// ends runs from the last byte of one to the first byte of the other.
fn class_bytes(negated: bool, ranges: &[(char, char)]) -> Result<[u64; 4], Invalid> {
    let mut bytes: Vec<(u8, u8)> = Vec::new();
    for &(a, b) in ranges {
        // `/` is cut out of the range before it is encoded.
        let parts: [Option<(char, char)>; 2] = if negated || a > '/' || b < '/' {
            [Some((a, b)), None]
        } else {
            [(a < '/').then_some((a, '.')), (b > '/').then_some(('0', b))]
        };
        for (a, b) in parts.into_iter().flatten() {
            let (mut from, mut to) = ([0; 4], [0; 4]);
            let from = a.encode_utf8(&mut from).as_bytes();
            let to = b.encode_utf8(&mut to).as_bytes();
            if a == b {
                bytes.extend(from.iter().map(|&x| (x, x)));
                continue;
            }
            let (&low, head) = from.split_last().ok_or(Invalid::Fatal)?;
            let (&high, tail) = to.split_first().ok_or(Invalid::Fatal)?;
            if low > high {
                return Err(Invalid::Fatal);
            }
            bytes.extend(head.iter().chain(tail).map(|&x| (x, x)));
            bytes.push((low, high));
        }
    }
    let mut bits = set(negated, &bytes);
    if negated || bytes.is_empty() {
        bits[0] &= !(1 << b'/');
    }
    Ok(bits)
}

/// Zero or more bytes of `bits`.
fn star(ops: &mut Vec<Op>, bits: [u64; 4]) {
    let at = ops.len();
    ops.extend([Op::Split(at + 1, at + 3), Op::Set(bits), Op::Jump(at)]);
}

fn emit(tokens: &[Token], ops: &mut Vec<Op>) -> Result<(), Invalid> {
    let any = [u64::MAX; 4];
    let segment = set(true, &[(b'/', b'/')]);
    for token in tokens {
        match token {
            Token::Literal(c) => ops.extend(c.encode_utf8(&mut [0; 4]).bytes().map(Op::Byte)),
            Token::Any => ops.push(Op::Set(segment)),
            Token::Star => star(ops, segment),
            // Nothing, `/`, or anything ending in `/`.
            Token::Prefix => {
                let at = ops.len();
                ops.extend([Op::Split(at + 1, at + 6), Op::Split(at + 2, at + 5)]);
                star(ops, any);
                ops.push(Op::Byte(b'/'));
            }
            // `/` and then anything.
            Token::Suffix => {
                ops.push(Op::Byte(b'/'));
                star(ops, any);
            }
            // `/`, optionally followed by anything ending in `/`.
            Token::Middle => {
                ops.push(Op::Byte(b'/'));
                let at = ops.len();
                ops.push(Op::Split(at + 1, at + 5));
                star(ops, any);
                ops.push(Op::Byte(b'/'));
            }
            Token::Class(negated, ranges) => ops.push(Op::Set(class_bytes(*negated, ranges)?)),
            Token::Alternates(branches) => {
                // Empty branches are dropped, so `{a,}` means `a`.
                let branches: Vec<&Vec<Token>> =
                    branches.iter().filter(|b| !b.is_empty()).collect();
                let mut ends = Vec::new();
                for (n, branch) in branches.iter().enumerate() {
                    let split = ops.len();
                    let last = n + 1 == branches.len();
                    if !last {
                        ops.push(Op::Jump(0));
                    }
                    emit(branch, ops)?;
                    if !last {
                        ends.push(ops.len());
                        ops.push(Op::Jump(0));
                        ops[split] = Op::Split(split + 1, ops.len());
                    }
                }
                for end in ends {
                    ops[end] = Op::Jump(ops.len());
                }
            }
        }
    }
    Ok(())
}

impl Glob {
    pub(super) fn matches(&self, path: &[u8]) -> bool {
        let name = || path.rsplit(|&b| b == b'/').next().unwrap_or(path);
        match self {
            Glob::Name(n) => name() == n.as_slice(),
            Glob::NameSuffix(s) => name().ends_with(s),
            Glob::Program { head, tail, ops } => {
                path.starts_with(head) && path.ends_with(tail) && simulate(ops, path)
            }
        }
    }
}

/// Add `pc` and everything reachable from it without reading a byte.
fn follow(
    ops: &[Op],
    pc: usize,
    seen: &mut [usize],
    step: usize,
    stack: &mut Vec<usize>,
    out: &mut Vec<usize>,
) {
    stack.push(pc);
    while let Some(pc) = stack.pop() {
        if seen[pc] == step {
            continue;
        }
        seen[pc] = step;
        match ops[pc] {
            Op::Split(a, b) => stack.extend([a, b]),
            Op::Jump(a) => stack.push(a),
            _ => out.push(pc),
        }
    }
}

fn simulate(ops: &[Op], path: &[u8]) -> bool {
    let mut seen = vec![0; ops.len()];
    let (mut now, mut next, mut stack) = (Vec::new(), Vec::new(), Vec::new());
    follow(ops, 0, &mut seen, 1, &mut stack, &mut now);
    for (i, &b) in path.iter().enumerate() {
        for &pc in &now {
            let hit = match ops[pc] {
                Op::Byte(x) => x == b,
                Op::Set(bits) => bits[usize::from(b >> 6)] & (1 << (b & 63)) != 0,
                _ => false,
            };
            if hit {
                follow(ops, pc + 1, &mut seen, i + 2, &mut stack, &mut next);
            }
        }
        std::mem::swap(&mut now, &mut next);
        next.clear();
        if now.is_empty() {
            return false;
        }
    }
    now.iter().any(|&pc| matches!(ops[pc], Op::Match))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(glob: &str, path: &str) -> bool {
        compile(glob).is_ok_and(|g| g.matches(path.as_bytes()))
    }

    #[test]
    fn dialect() {
        assert!(matches("**/*.rs", "a/b/c.rs"));
        assert!(matches("**/a/b", "x/a/b"));
        assert!(!matches("**/a/b", "xa/b"));
        assert!(matches("a/**/b", "a/b"));
        assert!(matches("a/**/b", "a/x/y/b"));
        assert!(matches("a/**/*", "a/x/y"));
        assert!(!matches("a/*", "a/x/y"));
        assert!(matches("**/{a,b{c,d}}", "bd"));
        assert!(matches("**/[!a-c]x", "dx"));
        assert!(!matches("**/a[!b]c", "a/c"));
        assert!(matches("**/a[b", "a[b"));
        assert!(matches("**/??", "\u{e9}"));
        assert!(matches("**", "any/thing"));
        assert_eq!(compile("a}").err(), Some(Invalid::Line));
        assert_eq!(compile("a\\").err(), Some(Invalid::Line));
    }

    #[test]
    fn hostile_patterns_stay_linear() {
        let glob = compile(&format!("{}b", "a*".repeat(1000))).unwrap();
        assert!(!glob.matches("a".repeat(2000).as_bytes()));
        assert!(compile(&"{".repeat(3000)).is_err());
        assert!(compile(&"a".repeat(MAX_PATTERN + 1)).is_err());
    }
}
