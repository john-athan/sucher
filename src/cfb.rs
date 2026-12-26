// Compound File Binary (MS-CFB), read only: the container of Outlook .msg mail
// and of legacy Office files. A file holds a FAT of sectors, a directory of
// storages and streams, and a "mini stream" that packs streams under 4 KiB.
//
// Files come from strangers, so every chain is checked (a FAT can loop) and
// nothing allocates more than the file itself can back. What opens and what is
// refused follows the `cfb` crate's permissive mode, because a refused file is
// read as plain mail instead.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
/// Highest number that names a sector or directory entry; above are markers.
const MAX_REG: u32 = 0xFFFF_FFFA;
const INVALID: u32 = 0xFFFF_FFFB;
const DIFAT_SECT: u32 = 0xFFFF_FFFC;
const FAT_SECT: u32 = 0xFFFF_FFFD;
const END: u32 = 0xFFFF_FFFE;
const FREE: u32 = 0xFFFF_FFFF;
const NO_ENTRY: u32 = 0xFFFF_FFFF;
const MINI_LEN: u64 = 64;
/// Streams shorter than this live in the mini stream.
const CUTOFF: u64 = 4096;
const HEADER_DIFAT: usize = 109;
/// Real documents have thousands of entries; this only bounds hostile ones.
const MAX_ENTRIES: usize = 1 << 20;

const STORAGE: u8 = 1;
const STREAM: u8 = 2;
const ROOT: u8 = 5;

/// A storage or stream as listed by its parent storage.
pub struct Entry {
    name: String,
    kind: u8,
    len: u64,
}

#[allow(clippy::len_without_is_empty)]
impl Entry {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_storage(&self) -> bool {
        self.kind != STREAM
    }

    /// The stream's size in bytes; 0 for a storage.
    pub fn len(&self) -> u64 {
        self.len
    }
}

struct DirEntry {
    name: String,
    kind: u8,
    left: u32,
    right: u32,
    child: u32,
    start: u32,
    len: u64,
}

pub struct CompoundFile<F> {
    inner: F,
    sector_len: u64,
    /// Whole or partial sectors after the header.
    num_sectors: u32,
    fat: Vec<u32>,
    minifat: Vec<u32>,
    entries: Vec<DirEntry>,
    /// (parent id, name key) to id. A tree walk per lookup would be quadratic
    /// on the lopsided sibling trees some writers produce.
    index: HashMap<(u32, Key), u32>,
    /// The sectors holding the mini stream, found on first use.
    mini_stream: Option<Vec<u32>>,
}

pub fn open<P: AsRef<Path>>(path: P) -> io::Result<CompoundFile<File>> {
    CompoundFile::open(File::open(path)?)
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("compound file: {msg}"))
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le32s(b: &[u8]) -> impl Iterator<Item = u32> + '_ {
    b.as_chunks::<4>().0.iter().copied().map(u32::from_le_bytes)
}

/// The sectors from `start` to the end marker, as `table` links them. A chain
/// longer than the table must revisit a sector, so that is a cycle.
fn chain(table: &[u32], start: u32) -> io::Result<Vec<u32>> {
    let mut ids = Vec::new();
    let mut id = start;
    while id != END {
        if ids.len() >= table.len() {
            return Err(bad("sector chain loops"));
        }
        ids.push(id);
        id = *table
            .get(id as usize)
            .ok_or_else(|| bad("sector out of range"))?;
        if id != END && (id > MAX_REG || id as usize >= table.len()) {
            return Err(bad("broken sector chain"));
        }
    }
    Ok(ids)
}

/// A second link into the same sector would merge two chains or close a loop,
/// so it is cut. Links past the table are cut too.
fn cut_bad_links(table: &mut [u32]) {
    let mut seen = vec![false; table.len()];
    for link in table {
        let to = *link;
        if to <= MAX_REG {
            match seen.get_mut(to as usize) {
                Some(s) if !*s => *s = true,
                _ => *link = END,
            }
        }
    }
}

/// Uppercase as MS-CFB compares names: one character to one character. Rust's
/// full mapping differs where it expands (keep the character, or take the
/// title case form for Greek iota subscripts) and for letters newer than the
/// Unicode version the format's other readers use.
fn upper(c: char) -> char {
    match c {
        '\u{19B}' | '\u{264}' | '\u{1C8A}' | '\u{A7CD}' | '\u{A7DB}' => c,
        '\u{10D70}'..='\u{10D85}' => c,
        // Expands to "SS", and the format takes the first of the two.
        '\u{1DF95}' => 'S',
        '\u{1F80}'..='\u{1FAF}' => char::from_u32(c as u32 | 8).unwrap_or(c),
        '\u{1FB3}' => '\u{1FBC}',
        '\u{1FC3}' => '\u{1FCC}',
        '\u{1FF3}' => '\u{1FFC}',
        _ => {
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        }
    }
}

/// Orders names the way sibling trees do: shorter first (in UTF-16 units),
/// then case-insensitively.
type Key = (usize, String);

fn key(name: &str) -> Key {
    (
        name.encode_utf16().count(),
        name.chars().map(upper).collect(),
    )
}

fn parse_entry(b: &[u8], v3: bool) -> io::Result<DirEntry> {
    let name_bytes = le16(b, 64) as usize;
    if name_bytes > 64 || !name_bytes.is_multiple_of(2) {
        return Err(bad("name length"));
    }
    let units: Vec<u16> = (0..(name_bytes / 2).saturating_sub(1))
        .map(|i| le16(b, 2 * i))
        .collect();
    let mut name = String::from_utf16(&units).map_err(|_| bad("name is not UTF-16"))?;
    let kind = b[66];
    if !matches!(kind, 0 | STORAGE | STREAM | ROOT) {
        return Err(bad("object type"));
    }
    if kind == ROOT {
        name = "Root Entry".to_string();
    } else if name.contains(['/', '\\', ':', '!']) {
        return Err(bad("character not allowed in a name"));
    }
    if b[67] > 1 {
        return Err(bad("node colour"));
    }
    let link = |at| Some(le32(b, at)).filter(|&id| id <= MAX_REG);
    let mut entry = DirEntry {
        name,
        kind,
        left: link(68).unwrap_or(NO_ENTRY),
        right: link(72).unwrap_or(NO_ENTRY),
        child: link(76).unwrap_or(NO_ENTRY),
        start: le32(b, 116),
        len: u64::from(le32(b, 120)) | u64::from(le32(b, 124)) << 32,
    };
    // Version 3 writers leave garbage in the high half of the size.
    if v3 {
        entry.len &= 0xFFFF_FFFF;
    }
    match kind {
        STREAM => entry.child = NO_ENTRY,
        STORAGE => (entry.start, entry.len) = (0, 0),
        _ => {}
    }
    Ok(entry)
}

/// Every entry reachable from the root must be visited once and have a sane
/// type; siblings must be in order. This is what makes later walks finite.
fn check_tree(entries: &[DirEntry]) -> io::Result<HashMap<(u32, Key), u32>> {
    let root = entries.first().ok_or_else(|| bad("no root entry"))?;
    if !root.len.is_multiple_of(MINI_LEN) {
        return Err(bad("mini stream length"));
    }
    let mut index = HashMap::new();
    let mut seen = vec![false; entries.len()];
    // (id, parent id); a stack, so depth costs heap and not call frames.
    let mut stack = vec![(0u32, 0u32)];
    while let Some((id, parent)) = stack.pop() {
        if std::mem::replace(&mut seen[id as usize], true) {
            return Err(bad("directory tree loops"));
        }
        let e = &entries[id as usize];
        if id == 0 {
            if e.kind != ROOT {
                return Err(bad("first entry is not the root"));
            }
        } else if e.kind != STORAGE && e.kind != STREAM {
            return Err(bad("unexpected entry in the tree"));
        }
        let own = key(&e.name);
        for (sibling, before) in [(e.left, true), (e.right, false)] {
            if sibling == NO_ENTRY {
                continue;
            }
            let s = entries
                .get(sibling as usize)
                .ok_or_else(|| bad("sibling out of range"))?;
            let other = key(&s.name);
            if (before && other >= own) || (!before && own >= other) {
                return Err(bad("siblings out of order"));
            }
            stack.push((sibling, parent));
        }
        if e.child != NO_ENTRY {
            if e.child as usize >= entries.len() {
                return Err(bad("child out of range"));
            }
            stack.push((e.child, id));
        }
        if id != 0 {
            index.insert((parent, own), id);
        }
    }
    Ok(index)
}

/// Path to the names below the root, resolving "." and "..".
fn names(path: &str) -> io::Result<Vec<&str>> {
    let mut out = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop().ok_or_else(|| bad("path leaves the root"))?;
            }
            name => out.push(name),
        }
    }
    Ok(out)
}

fn not_found(path: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("no such object: {path}"))
}

impl<F> CompoundFile<F> {
    fn find(&self, path: &str) -> io::Result<u32> {
        names(path)?.iter().try_fold(0, |parent, name| {
            self.index
                .get(&(parent, key(name)))
                .copied()
                .ok_or_else(|| not_found(path))
        })
    }

    fn describe(&self, id: u32) -> Entry {
        let e = &self.entries[id as usize];
        Entry {
            name: e.name.clone(),
            kind: e.kind,
            len: e.len,
        }
    }

    /// Information about the stream or storage at `path`.
    pub fn entry<P: AsRef<str>>(&self, path: P) -> io::Result<Entry> {
        Ok(self.describe(self.find(path.as_ref())?))
    }

    /// The direct children of a storage, in name order.
    pub fn read_storage<P: AsRef<str>>(&self, path: P) -> io::Result<std::vec::IntoIter<Entry>> {
        let id = self.find(path.as_ref())?;
        if self.entries[id as usize].kind == STREAM {
            return Err(bad("not a storage"));
        }
        Ok(self.children(id))
    }

    /// The direct children of the root, in name order.
    pub fn read_root_storage(&self) -> std::vec::IntoIter<Entry> {
        // The root always exists and is a storage.
        self.read_storage("/").unwrap_or_default()
    }

    /// In-order walk of the sibling tree, which `check_tree` proved finite.
    fn children(&self, storage: u32) -> std::vec::IntoIter<Entry> {
        let mut out = Vec::new();
        let mut stack = Vec::new();
        let mut next = self.entries[storage as usize].child;
        loop {
            while next != NO_ENTRY {
                stack.push(next);
                next = self.entries[next as usize].left;
            }
            let Some(id) = stack.pop() else { break };
            out.push(self.describe(id));
            next = self.entries[id as usize].right;
        }
        out.into_iter()
    }
}

impl<F: Read + Seek> CompoundFile<F> {
    pub fn open(mut inner: F) -> io::Result<Self> {
        let file_len = inner.seek(SeekFrom::End(0))?;
        if file_len < 512 {
            return Err(bad("too small"));
        }
        inner.seek(SeekFrom::Start(0))?;
        let mut h = [0u8; 512];
        inner.read_exact(&mut h)?;
        if h[..8] != MAGIC || le16(&h, 28) != 0xFFFE {
            return Err(bad("not a compound file"));
        }
        let (version, shift) = (le16(&h, 26), le16(&h, 30));
        if !matches!((version, shift), (3, 9) | (4, 12)) || le16(&h, 32) != 6 {
            return Err(bad("unsupported version or sector size"));
        }
        if u64::from(le32(&h, 56)) != CUTOFF {
            return Err(bad("mini stream cutoff"));
        }
        let sector_len = 1u64 << shift;
        if file_len < sector_len || file_len > (u64::from(MAX_REG) + 1) * sector_len {
            return Err(bad("file size"));
        }
        let mut file = CompoundFile {
            inner,
            sector_len,
            num_sectors: (file_len.div_ceil(sector_len) - 1) as u32,
            fat: Vec::new(),
            minifat: Vec::new(),
            entries: Vec::new(),
            index: HashMap::new(),
            mini_stream: None,
        };
        file.load_fat(&h)?;
        file.load_directory(le32(&h, 48), version == 3)?;
        file.load_minifat(le32(&h, 60))?;
        Ok(file)
    }

    fn read_sector(&mut self, id: u32, buf: &mut [u8]) -> io::Result<()> {
        if id >= self.num_sectors {
            return Err(bad("sector past the end of the file"));
        }
        let at = (u64::from(id) + 1) * self.sector_len;
        self.inner.seek(SeekFrom::Start(at))?;
        self.inner.read_exact(buf)
    }

    /// The DIFAT (109 slots in the header, then its own chain of sectors) lists
    /// the sectors that make up the FAT.
    fn load_fat(&mut self, h: &[u8]) -> io::Result<()> {
        let mut difat = vec![FREE; HEADER_DIFAT];
        for (slot, id) in difat.iter_mut().zip(le32s(&h[76..])) {
            if id == FREE {
                break;
            }
            if id > MAX_REG {
                return Err(bad("header DIFAT"));
            }
            *slot = id;
        }
        let mut buf = vec![0u8; self.sector_len as usize];
        let mut difat_sectors = Vec::new();
        let mut visited = HashSet::new();
        let mut next = le32(h, 68);
        while next != END && next != FREE {
            if next > MAX_REG || !visited.insert(next) {
                return Err(bad("DIFAT chain"));
            }
            self.read_sector(next, &mut buf)?;
            difat_sectors.push(next);
            let (ids, link) = buf.split_at(buf.len() - 4);
            for id in le32s(ids) {
                if id != FREE && id > MAX_REG {
                    return Err(bad("DIFAT entry"));
                }
                difat.push(id);
            }
            next = le32(link, 0);
        }
        // Some writers pad the DIFAT with zeros instead of FREE.
        let declared = le32(h, 44) as usize;
        while difat.len() > HEADER_DIFAT.max(declared) && difat.last() == Some(&0) {
            difat.pop();
        }
        while difat.last() == Some(&FREE) {
            difat.pop();
        }

        let sectors = self.num_sectors as usize;
        let mut fat = Vec::new();
        let mut listed = HashSet::new();
        for &id in &difat {
            if id >= self.num_sectors {
                return Err(bad("FAT sector out of range"));
            }
            // Listing a sector twice would grow the FAT past the file's size.
            // Sector 0 repeats are what zero padding looks like.
            if !listed.insert(id) {
                if id == 0 {
                    continue;
                }
                return Err(bad("FAT sector listed twice"));
            }
            self.read_sector(id, &mut buf)?;
            fat.extend(le32s(&buf));
        }
        while fat.len() > sectors && matches!(fat.last(), Some(&(0 | DIFAT_SECT | FAT_SECT | FREE)))
        {
            fat.pop();
        }
        fat.resize(sectors, FREE);
        for (ids, mark) in [(&difat_sectors, DIFAT_SECT), (&difat, FAT_SECT)] {
            for &id in ids {
                *fat.get_mut(id as usize)
                    .ok_or_else(|| bad("FAT too short"))? = mark;
            }
        }
        if fat.contains(&INVALID) {
            return Err(bad("invalid FAT entry"));
        }
        cut_bad_links(&mut fat);
        self.fat = fat;
        Ok(())
    }

    fn load_directory(&mut self, start: u32, v3: bool) -> io::Result<()> {
        let mut buf = vec![0u8; self.sector_len as usize];
        for id in chain(&self.fat, start)? {
            self.read_sector(id, &mut buf)?;
            for raw in buf.as_chunks::<128>().0 {
                if self.entries.len() == MAX_ENTRIES {
                    return Err(bad("too many directory entries"));
                }
                self.entries.push(parse_entry(raw, v3)?);
            }
        }
        self.index = check_tree(&self.entries)?;
        Ok(())
    }

    fn load_minifat(&mut self, start: u32) -> io::Result<()> {
        let mut buf = vec![0u8; self.sector_len as usize];
        let mut minifat = Vec::new();
        for id in chain(&self.fat, start)? {
            self.read_sector(id, &mut buf)?;
            minifat.extend(le32s(&buf));
        }
        while minifat.last() == Some(&FREE) {
            minifat.pop();
        }
        // No mini sector can lie past the end of the mini stream.
        let limit = self.entries[0].len / MINI_LEN;
        minifat.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        cut_bad_links(&mut minifat);
        self.minifat = minifat;
        Ok(())
    }

    /// A reader over the stream at `path`. A chain that ends before the size
    /// the directory claims is an error when reading reaches that point.
    pub fn open_stream<P: AsRef<str>>(&mut self, path: P) -> io::Result<Stream<'_, F>> {
        let path = path.as_ref();
        let e = &self.entries[self.find(path)? as usize];
        if e.kind != STREAM {
            return Err(bad("not a stream"));
        }
        let (start, len) = (e.start, e.len);
        let mini = len < CUTOFF;
        let ids = if len == 0 {
            Vec::new()
        } else if mini {
            if self.mini_stream.is_none() {
                self.mini_stream = Some(chain(&self.fat, self.entries[0].start)?);
            }
            chain(&self.minifat, start)?
        } else {
            chain(&self.fat, start)?
        };
        Ok(Stream {
            file: self,
            ids,
            mini,
            pos: 0,
            len,
        })
    }
}

pub struct Stream<'a, F> {
    file: &'a mut CompoundFile<F>,
    ids: Vec<u32>,
    mini: bool,
    pos: u64,
    len: u64,
}

impl<F: Read + Seek> Read for Stream<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let want = (self.len - self.pos).min(buf.len() as u64);
        if want == 0 {
            return Ok(0);
        }
        let file = &mut *self.file;
        let unit = if self.mini { MINI_LEN } else { file.sector_len };
        let (i, off) = ((self.pos / unit) as usize, self.pos % unit);
        let &id = self.ids.get(i).ok_or_else(|| bad("stream is cut short"))?;
        // Neighbouring sectors are read in one go. Mini sectors only
        // neighbour each other inside one sector of the mini stream.
        let per = file.sector_len / MINI_LEN;
        let mut run = unit - off;
        for (k, &next) in (1u32..).zip(&self.ids[i + 1..]) {
            let apart = self.mini && u64::from(next) / per != u64::from(id) / per;
            if run >= want || apart || id.checked_add(k) != Some(next) {
                break;
            }
            run += unit;
        }
        let at = if self.mini {
            // A mini sector is a slice of one of the mini stream's sectors.
            let sectors = file.mini_stream.as_deref().unwrap_or_default();
            let &sector = sectors
                .get((u64::from(id) / per) as usize)
                .ok_or_else(|| bad("mini sector outside the mini stream"))?;
            (u64::from(sector) + 1) * file.sector_len + u64::from(id) % per * MINI_LEN + off
        } else {
            (u64::from(id) + 1) * file.sector_len + off
        };
        file.inner.seek(SeekFrom::Start(at))?;
        let n = file.inner.read(&mut buf[..want.min(run) as usize])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.pos += n as u64;
        Ok(n)
    }
}

/// A writer just complete enough to build test files: version 3 or 4, mini
/// stream, DIFAT, and balanced sibling trees. `items` are (path, content),
/// `None` for a storage; a storage comes before what is inside it.
#[cfg(test)]
pub fn build(v4: bool, items: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
    let size: usize = if v4 { 4096 } else { 512 };
    let per = size / 4;
    // (name, parent, content); entry 0 is the root.
    let mut list: Vec<(&str, usize, Option<&[u8]>)> = vec![("Root Entry", 0, None)];
    let mut ids = HashMap::from([(String::new(), 0)]);
    for &(path, data) in items {
        let path = path.trim_matches('/');
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        ids.insert(path.to_string(), list.len());
        list.push((name, ids[dir], data));
    }

    let mut body = Vec::new();
    let mut fat: Vec<u32> = Vec::new();
    // Appends a chain of sectors and returns its first one.
    let mut put = |fat: &mut Vec<u32>, data: &[u8]| -> u32 {
        if data.is_empty() {
            return END;
        }
        let first = fat.len() as u32;
        let count = data.len().div_ceil(size);
        fat.extend((1..count as u32).map(|i| first + i));
        fat.push(END);
        body.extend_from_slice(data);
        body.resize(fat.len() * size, 0);
        first
    };

    let (mut mini, mut minifat) = (Vec::new(), Vec::<u32>::new());
    let mut starts = vec![0u32; list.len()];
    for (i, (_, _, data)) in list.iter().enumerate() {
        let Some(data) = data else { continue };
        starts[i] = if data.len() as u64 >= CUTOFF {
            put(&mut fat, data)
        } else if data.is_empty() {
            END
        } else {
            let first = minifat.len() as u32;
            let count = data.len().div_ceil(64) as u32;
            minifat.extend((1..count).map(|k| first + k));
            minifat.push(END);
            mini.extend_from_slice(data);
            mini.resize(minifat.len() * 64, 0);
            first
        };
    }
    starts[0] = put(&mut fat, &mini);
    let table = |t: &[u32]| -> Vec<u8> {
        let mut t = t.to_vec();
        t.resize(t.len().next_multiple_of(per), FREE);
        t.iter().flat_map(|v| v.to_le_bytes()).collect()
    };
    let minifat_bytes = table(&minifat);
    let minifat_start = put(&mut fat, &minifat_bytes);

    // Sibling trees: the middle name is the top, only the deepest level red.
    fn tree(ids: &[usize], depth: u32, red: u32, links: &mut [(u32, u32, u8)]) -> u32 {
        if ids.is_empty() {
            return NO_ENTRY;
        }
        let mid = ids.len() / 2;
        let id = ids[mid];
        links[id] = (
            tree(&ids[..mid], depth + 1, red, links),
            tree(&ids[mid + 1..], depth + 1, red, links),
            u8::from(depth != red || depth == 0),
        );
        id as u32
    }
    let mut links = vec![(NO_ENTRY, NO_ENTRY, 1u8); list.len()];
    let mut children = vec![Vec::new(); list.len()];
    for i in 1..list.len() {
        children[list[i].1].push(i);
    }
    let tops: Vec<u32> = children
        .iter_mut()
        .map(|c| {
            c.sort_by_key(|&i| key(list[i].0));
            tree(c, 0, c.len().max(1).ilog2(), &mut links)
        })
        .collect();

    let mut dir = Vec::new();
    for (i, (name, _, data)) in list.iter().enumerate() {
        let mut e = [0u8; 128];
        let units: Vec<u16> = name.encode_utf16().collect();
        for (k, u) in units.iter().enumerate() {
            e[2 * k..2 * k + 2].copy_from_slice(&u.to_le_bytes());
        }
        e[64..66].copy_from_slice(&((units.len() as u16 + 1) * 2).to_le_bytes());
        e[66] = match (i, data) {
            (0, _) => ROOT,
            (_, None) => STORAGE,
            _ => STREAM,
        };
        e[67] = links[i].2;
        for (at, v) in [(68, links[i].0), (72, links[i].1), (76, tops[i])] {
            e[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        let len = if i == 0 {
            mini.len()
        } else {
            data.map_or(0, <[u8]>::len)
        };
        e[116..120].copy_from_slice(&starts[i].to_le_bytes());
        e[120..128].copy_from_slice(&(len as u64).to_le_bytes());
        dir.extend_from_slice(&e);
    }
    while !dir.len().is_multiple_of(size) {
        let mut e = [0u8; 128];
        e[68..80].fill(0xFF);
        dir.extend_from_slice(&e);
    }
    let dir_start = put(&mut fat, &dir);

    // The FAT and DIFAT describe themselves too, so grow until they fit.
    let (data_sectors, mut nfat, mut ndifat) = (fat.len(), 0, 0);
    loop {
        let need = (data_sectors + nfat + ndifat).div_ceil(per);
        let extra = need.saturating_sub(HEADER_DIFAT).div_ceil(per - 1);
        if (need, extra) == (nfat, ndifat) {
            break;
        }
        (nfat, ndifat) = (need, extra);
    }
    let fat_ids: Vec<u32> = (0..nfat).map(|i| (data_sectors + i) as u32).collect();
    fat.extend(std::iter::repeat_n(FAT_SECT, nfat));
    let difat_first = fat.len() as u32;
    fat.extend(std::iter::repeat_n(DIFAT_SECT, ndifat));
    body.extend(table(&fat));
    let rest = fat_ids.get(HEADER_DIFAT..).unwrap_or_default();
    for (k, part) in rest.chunks(per - 1).enumerate() {
        let mut part = part.to_vec();
        part.resize(per - 1, FREE);
        let last = k + 1 == ndifat;
        part.push(if last {
            END
        } else {
            difat_first + k as u32 + 1
        });
        body.extend(table(&part));
    }

    let mut h = vec![0u8; size];
    h[..8].copy_from_slice(&MAGIC);
    let mut set = |at: usize, v: &[u8]| h[at..at + v.len()].copy_from_slice(v);
    set(24, &0x3Eu16.to_le_bytes());
    set(26, &(if v4 { 4u16 } else { 3 }).to_le_bytes());
    set(28, &0xFFFEu16.to_le_bytes());
    set(30, &(size.ilog2() as u16).to_le_bytes());
    set(32, &6u16.to_le_bytes());
    let dir_sectors = if v4 { (dir.len() / size) as u32 } else { 0 };
    let difat_start = if ndifat > 0 { difat_first } else { END };
    for (at, v) in [
        (40, dir_sectors),
        (44, nfat as u32),
        (48, dir_start),
        (56, CUTOFF as u32),
        (60, minifat_start),
        (64, (minifat_bytes.len() / size) as u32),
        (68, difat_start),
        (72, ndifat as u32),
    ] {
        set(at, &v.to_le_bytes());
    }
    for i in 0..HEADER_DIFAT {
        set(
            76 + 4 * i,
            &fat_ids.get(i).copied().unwrap_or(FREE).to_le_bytes(),
        );
    }
    h.extend(body);
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn open_bytes(b: Vec<u8>) -> io::Result<CompoundFile<Cursor<Vec<u8>>>> {
        CompoundFile::open(Cursor::new(b))
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn read<F: Read + Seek>(c: &mut CompoundFile<F>, path: &str) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        c.open_stream(path)?.read_to_end(&mut out)?;
        Ok(out)
    }

    /// Reads everything reachable; only the absence of panics and hangs counts.
    fn drain(b: Vec<u8>) {
        let Ok(mut c) = open_bytes(b) else { return };
        let mut todo = vec![String::new()];
        let mut budget = 2000;
        while let Some(dir) = todo.pop() {
            for e in c.read_storage(&dir).into_iter().flatten() {
                if budget == 0 {
                    return;
                }
                budget -= 1;
                let path = format!("{dir}/{}", e.name());
                if e.is_storage() {
                    todo.push(path);
                } else if let Ok(s) = c.open_stream(&path) {
                    let _ = s.take(1 << 20).read_to_end(&mut Vec::new());
                }
            }
        }
    }

    fn sample(v4: bool) -> Vec<u8> {
        let (small, edge, big) = (pattern(100), pattern(4095), pattern(70_000));
        build(
            v4,
            &[
                ("/Zed", Some(&small)),
                ("/dir", None),
                ("/dir/edge", Some(&edge)),
                ("/dir/big", Some(&big)),
                ("/dir/empty", Some(&[])),
                ("/a", Some(&big[..4096])),
            ],
        )
    }

    #[test]
    fn both_versions_list_and_read() {
        for v4 in [false, true] {
            let mut c = open_bytes(sample(v4)).unwrap();
            let root: Vec<_> = c
                .read_root_storage()
                .map(|e| (e.name().to_string(), e.is_storage(), e.len()))
                .collect();
            // Shorter names first, then ignoring case.
            assert_eq!(
                root,
                [
                    ("a".into(), false, 4096),
                    ("dir".into(), true, 0),
                    ("Zed".into(), false, 100)
                ]
            );
            assert_eq!(read(&mut c, "/zed").unwrap(), pattern(100));
            assert_eq!(read(&mut c, "/dir/edge").unwrap(), pattern(4095));
            assert_eq!(read(&mut c, "dir/./BIG").unwrap(), pattern(70_000));
            assert_eq!(read(&mut c, "/dir/empty").unwrap(), b"");
            assert_eq!(c.entry("/dir/big").unwrap().len(), 70_000);
            assert_eq!(c.read_storage("/dir/").unwrap().count(), 3);
            assert!(read(&mut c, "/dir").is_err());
            assert!(read(&mut c, "/nope").is_err());
            assert!(c.read_storage("/a").is_err());
        }
    }

    #[test]
    fn fat_beyond_the_header_uses_difat_sectors() {
        // Over 109 FAT sectors of 128 entries, about 7 MB.
        let big = pattern(8 << 20);
        let bytes = build(false, &[("/Workbook", Some(&big))]);
        assert!(le32(&bytes, 72) > 0);
        let mut c = open_bytes(bytes).unwrap();
        assert!(read(&mut c, "Workbook").unwrap() == big);
    }

    #[test]
    fn looping_chains_are_refused() {
        assert!(chain(&[1, 2, 0], 0).is_err());
        assert!(chain(&[0], 0).is_err());
        // The first stream starts at sector 0; point its last sector back there.
        let big = pattern(8192);
        let mut bytes = build(false, &[("/s", Some(&big))]);
        let fat_at = (le32(&bytes, 76) as usize + 1) * 512;
        bytes[fat_at + 15 * 4..fat_at + 16 * 4].copy_from_slice(&0u32.to_le_bytes());
        let mut c = open_bytes(bytes).unwrap();
        assert!(read(&mut c, "/s").is_err());
    }

    #[test]
    fn looping_directory_is_refused() {
        let mut bytes = build(false, &[("/s", Some(b"x"))]);
        let dir_at = (le32(&bytes, 48) as usize + 1) * 512;
        // Entry 1 names itself as its child's storage.
        bytes[dir_at + 128 + 66] = STORAGE;
        bytes[dir_at + 128 + 76..dir_at + 128 + 80].copy_from_slice(&1u32.to_le_bytes());
        assert!(open_bytes(bytes).is_err());
    }

    #[test]
    fn deep_nesting_and_wide_storages() {
        let mut paths = vec!["/s".to_string()];
        for _ in 0..600 {
            paths.push(format!("{}/s", paths.last().unwrap()));
        }
        let items: Vec<_> = paths.iter().map(|p| (p.as_str(), None)).collect();
        let c = open_bytes(build(false, &items)).unwrap();
        assert!(c.entry(paths.last().unwrap()).unwrap().is_storage());

        let names: Vec<_> = (0..20_000).map(|i| format!("/n{i:05}")).collect();
        let items: Vec<_> = names
            .iter()
            .map(|p| (p.as_str(), Some(&b"y"[..])))
            .collect();
        let mut c = open_bytes(build(true, &items)).unwrap();
        assert_eq!(c.read_root_storage().count(), 20_000);
        for n in &names {
            assert_eq!(read(&mut c, n).unwrap(), b"y");
        }
    }

    #[test]
    fn damaged_files_never_panic() {
        for v4 in [false, true] {
            let good = sample(v4);
            for len in (0..good.len()).step_by(97) {
                drain(good[..len].to_vec());
            }
            // Header, then the FAT and directory at the end of the file, are
            // where damage matters.
            let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
            let mut rand = move |n: usize| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed % n as u64) as usize
            };
            let tail = good.len().min(4 * if v4 { 4096 } else { 512 });
            for round in 0..3000 {
                let mut bad = good.clone();
                for _ in 0..1 + rand(6) {
                    let at = match round % 3 {
                        0 => rand(512),
                        1 => good.len() - 1 - rand(tail),
                        _ => rand(good.len()),
                    };
                    bad[at] = match rand(4) {
                        0 => 0,
                        1 => 0xFF,
                        2 => bad[at] ^ 1 << rand(8),
                        _ => rand(256) as u8,
                    };
                }
                drain(bad);
            }
        }
    }
}
