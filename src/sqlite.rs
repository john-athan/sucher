// Read-only binding over the system's SQLite, loaded at runtime. It replaces
// `rusqlite` with its bundled engine for what `data.rs` does: list tables,
// prepare a SELECT, read cells. The names follow rusqlite's, and so does the
// behaviour a user can see: the open flags, the 5 s busy timeout and the text of
// error messages, including `... in <sql> at offset N` for a bad `:` query.
//
// Nothing here touches the network, and extension loading stays off, which is
// SQLite's default for both the C call and the SQL function.

use std::ffi::{CStr, c_char, c_int, c_uchar, c_void};
use std::marker::PhantomData;
use std::sync::OnceLock;

use super::dl::Library;

type Handle = *mut c_void;

const OK: c_int = 0;
const ERROR: c_int = 1;
const TOOBIG: c_int = 18;
const CANTOPEN: c_int = 14;
const ROW: c_int = 100;
const DONE: c_int = 101;

const OPEN_READONLY: c_int = 0x1;
/// Extended result codes from the first call on (SQLite 3.37; older ignore it).
const OPEN_EXRESCODE: c_int = 0x0200_0000;

const INTEGER: c_int = 1;
const FLOAT: c_int = 2;
const TEXT: c_int = 3;
const BLOB: c_int = 4;

/// `SQLITE_LIMIT_LENGTH` and upstream's default for it: the largest value or row.
/// Apple raises it to 2 GB, which a stranger's view could then ask us to hold.
const LIMIT_LENGTH: c_int = 0;
const MAX_LENGTH: c_int = 1_000_000_000;
#[cfg(unix)]
const OPEN_URI: c_int = 0x40;

/// How long a read waits for another process's write lock.
const BUSY_TIMEOUT_MS: c_int = 5000;

/// Where the system keeps it. Windows ships one as `winsqlite3.dll`.
#[cfg(target_os = "macos")]
const LIBRARY_NAMES: &[&str] = &["/usr/lib/libsqlite3.dylib"];
#[cfg(windows)]
const LIBRARY_NAMES: &[&str] = &["winsqlite3.dll", "sqlite3.dll"];
#[cfg(not(any(target_os = "macos", windows)))]
const LIBRARY_NAMES: &[&str] = &["libsqlite3.so.0", "libsqlite3.so"];

struct Api {
    _lib: Library,
    open_v2: unsafe extern "C" fn(*const c_char, *mut Handle, c_int, *const c_char) -> c_int,
    close_v2: unsafe extern "C" fn(Handle) -> c_int,
    extended_result_codes: unsafe extern "C" fn(Handle, c_int) -> c_int,
    busy_timeout: unsafe extern "C" fn(Handle, c_int) -> c_int,
    limit: unsafe extern "C" fn(Handle, c_int, c_int) -> c_int,
    errcode: unsafe extern "C" fn(Handle) -> c_int,
    errmsg: unsafe extern "C" fn(Handle) -> *const c_char,
    errstr: unsafe extern "C" fn(c_int) -> *const c_char,
    /// Missing before SQLite 3.38; messages then come without an offset.
    error_offset: Option<unsafe extern "C" fn(Handle) -> c_int>,
    prepare_v3: unsafe extern "C" fn(
        Handle,
        *const c_char,
        c_int,
        u32,
        *mut Handle,
        *mut *const c_char,
    ) -> c_int,
    step: unsafe extern "C" fn(Handle) -> c_int,
    reset: unsafe extern "C" fn(Handle) -> c_int,
    finalize: unsafe extern "C" fn(Handle) -> c_int,
    bind_parameter_count: unsafe extern "C" fn(Handle) -> c_int,
    column_count: unsafe extern "C" fn(Handle) -> c_int,
    column_name: unsafe extern "C" fn(Handle, c_int) -> *const c_char,
    column_type: unsafe extern "C" fn(Handle, c_int) -> c_int,
    column_int64: unsafe extern "C" fn(Handle, c_int) -> i64,
    column_double: unsafe extern "C" fn(Handle, c_int) -> f64,
    column_text: unsafe extern "C" fn(Handle, c_int) -> *const c_uchar,
    column_blob: unsafe extern "C" fn(Handle, c_int) -> *const c_void,
    column_bytes: unsafe extern "C" fn(Handle, c_int) -> c_int,
}

fn load(names: &[&str]) -> Result<Api, String> {
    // SAFETY: the system's SQLite, or one the loader finds under its own name.
    let lib = names
        .iter()
        .find_map(|n| unsafe { Library::new(n) }.ok())
        .ok_or_else(|| {
            format!(
                "cannot load the system SQLite library ({}); install SQLite to open this file",
                names.join(", ")
            )
        })?;
    // SAFETY: each signature is transcribed from `sqlite3.h`.
    unsafe {
        macro_rules! sym {
            ($name:literal) => {
                lib.get($name)
                    .map_err(|e| format!("the system SQLite library is unusable: {e}"))?
            };
        }
        Ok(Api {
            open_v2: sym!(b"sqlite3_open_v2"),
            close_v2: sym!(b"sqlite3_close_v2"),
            extended_result_codes: sym!(b"sqlite3_extended_result_codes"),
            busy_timeout: sym!(b"sqlite3_busy_timeout"),
            limit: sym!(b"sqlite3_limit"),
            errcode: sym!(b"sqlite3_errcode"),
            errmsg: sym!(b"sqlite3_errmsg"),
            errstr: sym!(b"sqlite3_errstr"),
            error_offset: lib.get(b"sqlite3_error_offset").ok(),
            prepare_v3: sym!(b"sqlite3_prepare_v3"),
            step: sym!(b"sqlite3_step"),
            reset: sym!(b"sqlite3_reset"),
            finalize: sym!(b"sqlite3_finalize"),
            bind_parameter_count: sym!(b"sqlite3_bind_parameter_count"),
            column_count: sym!(b"sqlite3_column_count"),
            column_name: sym!(b"sqlite3_column_name"),
            column_type: sym!(b"sqlite3_column_type"),
            column_int64: sym!(b"sqlite3_column_int64"),
            column_double: sym!(b"sqlite3_column_double"),
            column_text: sym!(b"sqlite3_column_text"),
            column_blob: sym!(b"sqlite3_column_blob"),
            column_bytes: sym!(b"sqlite3_column_bytes"),
            _lib: lib,
        })
    }
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load(LIBRARY_NAMES))
        .as_ref()
        .map_err(Clone::clone)
}

/// A C string as text, `""` for null.
///
/// # Safety
/// `p` is null or NUL-terminated.
unsafe fn text(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: see above.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// One cell, borrowed from the current row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ValueRef<'a> {
    Null,
    Integer(i64),
    Real(f64),
    /// As stored, so not necessarily UTF-8.
    Text(&'a [u8]),
    Blob(&'a [u8]),
}

impl ValueRef<'_> {
    fn type_name(&self) -> &'static str {
        match self {
            ValueRef::Null => "Null",
            ValueRef::Integer(_) => "Integer",
            ValueRef::Real(_) => "Real",
            ValueRef::Text(_) => "Text",
            ValueRef::Blob(_) => "Blob",
        }
    }
}

/// The types [`Row::get`] converts to.
pub trait FromSql: Sized {
    fn from_sql(v: ValueRef<'_>) -> Option<Result<Self, std::str::Utf8Error>>;
}

impl FromSql for i64 {
    fn from_sql(v: ValueRef<'_>) -> Option<Result<i64, std::str::Utf8Error>> {
        match v {
            ValueRef::Integer(i) => Some(Ok(i)),
            _ => None,
        }
    }
}

impl FromSql for String {
    fn from_sql(v: ValueRef<'_>) -> Option<Result<String, std::str::Utf8Error>> {
        match v {
            ValueRef::Text(b) => Some(std::str::from_utf8(b).map(str::to_string)),
            _ => None,
        }
    }
}

/// An open database.
pub struct Connection {
    api: &'static Api,
    db: Handle,
}

impl Connection {
    /// Open `path` read-only. The database is not written to.
    pub fn open_read_only(path: &str) -> Result<Connection, String> {
        // SQLite may be built to read `file:` names as URIs, whose parameters can
        // change how the file is opened. A file name stays a file name.
        let name = if path.starts_with("file:") {
            format!("./{path}")
        } else {
            path.to_string()
        };
        let conn = Connection::open_flags(&name, path, OPEN_READONLY)?;
        // Apple's SQLite will not read a WAL database whose `-wal` file is gone
        // (the state every cleanly closed one is in) without write access.
        #[cfg(unix)]
        if let Some(uri) = closed_wal_uri(path)
            && conn.query_row("SELECT count(*) FROM sqlite_master", |_| Ok(()))
                == Err("unable to open database file".to_string())
        {
            return Connection::open_flags(&uri, path, OPEN_READONLY | OPEN_URI);
        }
        Ok(conn)
    }

    /// Open `name`, which error messages call `path`.
    fn open_flags(name: &str, path: &str, flags: c_int) -> Result<Connection, String> {
        let api = api()?;
        let c_name = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
        let mut db: Handle = std::ptr::null_mut();
        // SAFETY: `c_name` is NUL-terminated and `db` receives the handle, which
        // `Connection` closes even when the open failed.
        let rc = unsafe {
            (api.open_v2)(
                c_name.as_ptr(),
                &mut db,
                flags | OPEN_EXRESCODE,
                std::ptr::null(),
            )
        };
        if db.is_null() {
            return Err(path.to_string());
        }
        let conn = Connection { api, db };
        if rc != OK {
            let msg = conn.message(rc);
            return Err(if rc & 0xff == CANTOPEN {
                format!("{msg}: {path}")
            } else {
                msg
            });
        }
        // SAFETY: `db` is open.
        let rc = unsafe {
            (api.extended_result_codes)(db, 1);
            (api.limit)(db, LIMIT_LENGTH, MAX_LENGTH);
            (api.busy_timeout)(db, BUSY_TIMEOUT_MS)
        };
        if rc != OK {
            return Err(conn.message(rc));
        }
        Ok(conn)
    }

    /// The message for result `rc`: the connection's own if it is about `rc`.
    fn message(&self, rc: c_int) -> String {
        // SAFETY: `db` is open; both functions return static or connection-owned
        // NUL-terminated strings, copied at once.
        unsafe {
            if (self.api.errcode)(self.db) == rc {
                text((self.api.errmsg)(self.db))
            } else {
                text((self.api.errstr)(rc))
            }
        }
    }

    /// Like [`Connection::message`], and for a plain SQL error it says where.
    fn prepare_error(&self, rc: c_int, sql: &[u8]) -> String {
        let msg = self.message(rc);
        // Only the generic family carries a position worth showing.
        let generic = matches!(rc & 0xff, ERROR | 16 | 24);
        match self.api.error_offset {
            // SAFETY: `db` is open.
            Some(offset) if generic => match unsafe { offset(self.db) } {
                at if at >= 0 => {
                    format!("{msg} in {} at offset {at}", String::from_utf8_lossy(sql))
                }
                _ => msg,
            },
            _ => msg,
        }
    }

    /// Compile the first statement of `sql`. The second value is where the rest
    /// begins, zero when nothing follows.
    fn prepare_first(&self, sql: &[u8]) -> Result<(Option<Statement<'_>>, usize), String> {
        let len = c_int::try_from(sql.len()).map_err(|_| self.message(TOOBIG))?;
        let start = sql.as_ptr().cast::<c_char>();
        let mut stmt: Handle = std::ptr::null_mut();
        let mut tail: *const c_char = std::ptr::null();
        // SAFETY: `start` is valid for `len` bytes; SQLite reads no further.
        let rc = unsafe { (self.api.prepare_v3)(self.db, start, len, 0, &mut stmt, &mut tail) };
        if rc != OK {
            return Err(self.prepare_error(rc, sql));
        }
        let used = if tail.is_null() {
            0
        } else {
            (tail as usize).saturating_sub(start as usize)
        };
        let stmt = (!stmt.is_null()).then(|| Statement { conn: self, stmt });
        Ok((stmt, if used < sql.len() { used } else { 0 }))
    }

    /// Compile `sql`, which has to hold exactly one statement.
    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>, String> {
        let bytes = sql.as_bytes();
        let (stmt, mut tail) = self.prepare_first(bytes)?;
        let stmt = stmt.ok_or("SQL is empty or comment only")?;
        let mut rest = bytes;
        // A loop, not recursion: the text may be a long run of statements.
        while tail != 0 {
            rest = &rest[tail..];
            let (next, after) = self.prepare_first(rest)?;
            if next.is_some() {
                return Err("Multiple statements provided".to_string());
            }
            tail = after;
        }
        Ok(stmt)
    }

    /// Run `sql` and convert its first row.
    pub fn query_row<T>(
        &self,
        sql: &str,
        f: impl FnOnce(&Row<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut stmt = self.prepare(sql)?;
        let mut rows = stmt.query()?;
        let row = rows.next()?.ok_or("Query returned no rows")?;
        f(&row)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: opened by `open_flags` and closed once; statements borrow the
        // connection, so all are finalised by now.
        unsafe {
            (self.api.close_v2)(self.db);
        }
    }
}

/// For a WAL-mode database with no `-wal` file, the URI that reads it as it
/// lies: all its data is in the main file, and `immutable` creates nothing.
#[cfg(unix)]
fn closed_wal_uri(path: &str) -> Option<String> {
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt;

    // The side files sit next to the file a symlink points at.
    let real = std::fs::canonicalize(path).ok()?;
    let mut header = [0u8; 20];
    std::fs::File::open(&real)
        .ok()?
        .read_exact(&mut header)
        .ok()?;
    // Byte 19 is the read format version, 2 for WAL.
    if !header.starts_with(b"SQLite format 3\0") || header[19] != 2 {
        return None;
    }
    let mut wal = real.clone().into_os_string();
    wal.push("-wal");
    if std::fs::symlink_metadata(wal).is_ok() {
        return None;
    }
    let mut uri = String::from("file:");
    for &b in real.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(char::from(b));
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri.push_str("?immutable=1");
    Some(uri)
}

/// A compiled statement.
pub struct Statement<'c> {
    conn: &'c Connection,
    stmt: Handle,
}

impl Statement<'_> {
    fn column_count(&self) -> usize {
        // SAFETY: `stmt` is live.
        unsafe { (self.conn.api.column_count)(self.stmt).max(0) as usize }
    }

    pub fn column_names(&self) -> std::vec::IntoIter<String> {
        (0..self.column_count())
            // SAFETY: `stmt` is live and `i` below its column count; the name is
            // copied at once.
            .map(|i| unsafe { text((self.conn.api.column_name)(self.stmt, i as c_int)) })
            .collect::<Vec<_>>()
            .into_iter()
    }

    /// Start reading rows. Statements with parameters are refused, since there is
    /// nothing to bind to them.
    pub fn query(&mut self) -> Result<Rows<'_>, String> {
        // SAFETY: `stmt` is live.
        let needed = unsafe {
            (self.conn.api.reset)(self.stmt);
            (self.conn.api.bind_parameter_count)(self.stmt)
        };
        if needed != 0 {
            return Err(format!(
                "Wrong number of parameters passed to query. Got 0, needed {needed}"
            ));
        }
        Ok(Rows {
            stmt: self,
            done: false,
        })
    }

    /// Every row, converted.
    pub fn query_map<T>(
        &mut self,
        mut f: impl FnMut(&Row<'_>) -> Result<T, String>,
    ) -> Result<impl Iterator<Item = Result<T, String>>, String> {
        let mut rows = self.query()?;
        Ok(std::iter::from_fn(move || match rows.next() {
            Ok(Some(row)) => Some(f(&row)),
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        }))
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        // SAFETY: prepared once, finalised once.
        unsafe {
            (self.conn.api.finalize)(self.stmt);
        }
    }
}

/// The rows of a running statement, one at a time.
pub struct Rows<'s> {
    stmt: &'s Statement<'s>,
    done: bool,
}

impl Rows<'_> {
    /// The next row, which is valid until the following call.
    #[allow(clippy::should_implement_trait)] // it lends, so it is no `Iterator`
    pub fn next(&mut self) -> Result<Option<Row<'_>>, String> {
        if self.done {
            return Ok(None);
        }
        let conn = self.stmt.conn;
        // SAFETY: the statement is live.
        let rc = unsafe { (conn.api.step)(self.stmt.stmt) };
        if rc == ROW {
            return Ok(Some(Row {
                stmt: self.stmt,
                _until_next_step: PhantomData,
            }));
        }
        // After the last row or an error there is no stepping again.
        self.done = true;
        let result = if rc == DONE {
            Ok(None)
        } else {
            Err(conn.message(rc))
        };
        // SAFETY: as above. This releases the read lock.
        unsafe { (conn.api.reset)(self.stmt.stmt) };
        result
    }
}

/// The current row. It borrows `Rows`, so the cells cannot outlive the step.
pub struct Row<'r> {
    stmt: &'r Statement<'r>,
    _until_next_step: PhantomData<&'r mut ()>,
}

impl Row<'_> {
    pub fn get_ref(&self, col: usize) -> Result<ValueRef<'_>, String> {
        if col >= self.stmt.column_count() {
            return Err(format!("Invalid column index: {col}"));
        }
        let (api, stmt, i) = (self.stmt.conn.api, self.stmt.stmt, col as c_int);
        // SAFETY: a row is current and `i` is a column of it. Text and blob
        // pointers stay valid until the next step, which needs `&mut Rows`.
        unsafe {
            // The pointer call first: it fixes the length `column_bytes` reports.
            let bytes = |p: *const u8| -> &[u8] {
                let len = (api.column_bytes)(stmt, i).max(0) as usize;
                if p.is_null() || len == 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(p, len)
                }
            };
            Ok(match (api.column_type)(stmt, i) {
                INTEGER => ValueRef::Integer((api.column_int64)(stmt, i)),
                FLOAT => ValueRef::Real((api.column_double)(stmt, i)),
                TEXT => ValueRef::Text(bytes((api.column_text)(stmt, i))),
                BLOB => ValueRef::Blob(bytes((api.column_blob)(stmt, i).cast())),
                _ => ValueRef::Null,
            })
        }
    }

    pub fn get<T: FromSql>(&self, col: usize) -> Result<T, String> {
        let value = self.get_ref(col)?;
        match T::from_sql(value) {
            Some(Ok(v)) => Ok(v),
            Some(Err(e)) => Err(format!("{e} at index {col}")),
            None => Err(format!(
                "Invalid column type {} at index: {col}, name: {}",
                value.type_name(),
                // SAFETY: the statement is live and has this column.
                unsafe {
                    text((self.stmt.conn.api.column_name)(
                        self.stmt.stmt,
                        col as c_int,
                    ))
                }
            )),
        }
    }
}

/// Writing, for the tests that build their own fixtures.
#[cfg(test)]
impl Connection {
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Connection, String> {
        const OPEN_READWRITE: c_int = 0x2;
        const OPEN_CREATE: c_int = 0x4;
        let path = path.as_ref().to_str().ok_or("path is not UTF-8")?;
        Connection::open_flags(path, path, OPEN_READWRITE | OPEN_CREATE)
    }

    pub fn execute_batch(&self, sql: &str) -> Result<(), String> {
        let mut rest = sql.as_bytes();
        loop {
            let (stmt, tail) = self.prepare_first(rest)?;
            if let Some(mut stmt) = stmt {
                let mut rows = stmt.query()?;
                while rows.next()?.is_some() {}
            }
            if tail == 0 {
                return Ok(());
            }
            rest = &rest[tail..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh database file built from `sql`, in the temp dir.
    fn database(tag: &str, sql: &str) -> String {
        let p = std::env::temp_dir().join(format!("sucher-sqlite-{tag}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        Connection::open(&p).unwrap().execute_batch(sql).unwrap();
        p.to_str().unwrap().to_string()
    }

    fn cells(conn: &Connection, sql: &str) -> Result<Vec<String>, String> {
        let mut stmt = conn.prepare(sql)?;
        let n = stmt.column_count();
        let mut rows = stmt.query()?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            for i in 0..n {
                out.push(format!("{:?}", row.get_ref(i)?));
            }
        }
        Ok(out)
    }

    #[test]
    fn reads_every_storage_class() {
        let p = database(
            "classes",
            "CREATE TABLE t (a, b, c, d, e, f);
             INSERT INTO t VALUES (NULL, -9223372036854775808, 1.5, 'h\u{e9}', x'00ff', x'');",
        );
        let conn = Connection::open_read_only(&p).unwrap();
        assert_eq!(
            cells(&conn, "SELECT * FROM t").unwrap(),
            [
                "Null",
                "Integer(-9223372036854775808)",
                "Real(1.5)",
                "Text([104, 195, 169])",
                "Blob([0, 255])",
                "Blob([])",
            ]
        );
        let names: Vec<String> = conn
            .prepare("SELECT * FROM t")
            .unwrap()
            .column_names()
            .collect();
        assert_eq!(names, ["a", "b", "c", "d", "e", "f"]);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn errors_read_like_rusqlites() {
        let p = database("errors", "CREATE TABLE t (x); INSERT INTO t VALUES ('a');");
        let conn = Connection::open_read_only(&p).unwrap();
        let err = |sql: &str| conn.prepare(sql).map(|_| ()).unwrap_err();
        assert_eq!(
            err("SELECT nope FROM t"),
            "no such column: nope in SELECT nope FROM t at offset 7"
        );
        assert_eq!(err(""), "SQL is empty or comment only");
        assert_eq!(err("SELECT 1; SELECT 2"), "Multiple statements provided");
        assert!(conn.prepare("SELECT 1; -- done").is_ok());
        assert!(
            conn.prepare(&format!("SELECT 1;{}", " ;".repeat(100_000)))
                .is_ok()
        );
        assert_eq!(
            conn.query_row("SELECT ?", |r| r.get::<i64>(0)).unwrap_err(),
            "Wrong number of parameters passed to query. Got 0, needed 1"
        );
        assert_eq!(
            conn.query_row("SELECT x FROM t", |r| r.get::<i64>(0))
                .unwrap_err(),
            "Invalid column type Text at index: 0, name: x"
        );
        assert_eq!(
            conn.query_row("SELECT x FROM t WHERE 0", |r| r.get::<i64>(0))
                .unwrap_err(),
            "Query returned no rows"
        );
        let e = cells(&conn, "DELETE FROM t").unwrap_err();
        assert_eq!(e, "attempt to write a readonly database");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn opening_never_creates_a_file() {
        let p = std::env::temp_dir().join(format!("sucher-sqlite-none-{}.db", std::process::id()));
        let path = p.to_str().unwrap();
        let e = Connection::open_read_only(path).err().unwrap();
        assert_eq!(e, format!("unable to open database file: {path}"));
        assert!(!p.exists());
    }

    #[test]
    fn a_closed_wal_database_is_read_without_creating_files() {
        // The name needs every kind of escaping a URI has.
        let p = database(
            "wal ?#% \u{e4}",
            "PRAGMA journal_mode=WAL; CREATE TABLE t (x); INSERT INTO t VALUES (7);",
        );
        let side = |s: &str| std::path::PathBuf::from(format!("{p}{s}"));
        // Apple's build leaves the side files behind; upstream's removes them.
        let _ = std::fs::remove_file(side("-wal"));
        let _ = std::fs::remove_file(side("-shm"));
        let conn = Connection::open_read_only(&p).unwrap();
        assert_eq!(cells(&conn, "SELECT x FROM t").unwrap(), ["Integer(7)"]);
        if cfg!(target_os = "macos") {
            assert!(!side("-wal").exists() && !side("-shm").exists());
        }
        drop(conn);
        for s in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(side(s));
        }
    }

    #[test]
    fn values_stop_at_a_gigabyte() {
        let p = database("limit", "CREATE TABLE t (x);");
        let conn = Connection::open_read_only(&p).unwrap();
        let e = cells(&conn, "SELECT zeroblob(1000000001)").unwrap_err();
        assert_eq!(e, "string or blob too big");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn a_locked_database_is_waited_for_then_reported() {
        let p = database("busy", "CREATE TABLE t (x);");
        let writer = Connection::open(&p).unwrap();
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let reader = Connection::open_read_only(&p).unwrap();
        let start = std::time::Instant::now();
        let e = cells(&reader, "SELECT * FROM t").unwrap_err();
        assert_eq!(e, "database is locked");
        assert!(start.elapsed().as_millis() >= 4500, "{:?}", start.elapsed());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn loading_extensions_is_refused() {
        let p = database("ext", "CREATE TABLE t (x);");
        let conn = Connection::open_read_only(&p).unwrap();
        // Either the function is compiled out or it says it is not authorised.
        let got = cells(&conn, "SELECT load_extension('/nonexistent')").unwrap_err();
        assert!(
            got.contains("load_extension") || got.contains("not authorized"),
            "{got}"
        );
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn a_missing_library_says_what_to_do() {
        let e = load(&["/nonexistent/libsqlite3.so"]).err().unwrap();
        assert!(e.contains("SQLite") && e.contains("/nonexistent"), "{e}");
    }

    #[test]
    fn damaged_files_are_errors_not_crashes() {
        let p = database(
            "damage",
            "CREATE TABLE t (a INTEGER, b TEXT, c BLOB); CREATE INDEX i ON t(b);
             WITH RECURSIVE n(i) AS (VALUES (1) UNION ALL SELECT i + 1 FROM n WHERE i < 300)
             INSERT INTO t SELECT i, printf('row %d', i), zeroblob(i % 40) FROM n;",
        );
        let good = std::fs::read(&p).unwrap();
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut rand = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for round in 0..2000 {
            let mut bytes = good.clone();
            if round % 4 == 0 {
                bytes.truncate(rand(good.len()));
            } else {
                for _ in 0..=rand(8) {
                    let at = rand(bytes.len());
                    bytes[at] ^= 1 << rand(8);
                }
            }
            std::fs::write(&p, &bytes).unwrap();
            let Ok(conn) = Connection::open_read_only(&p) else {
                continue;
            };
            // A flipped bit can turn a schema into anything; only no crash.
            let _ = cells(&conn, "SELECT name FROM sqlite_master");
            let _ = cells(&conn, "SELECT * FROM t LIMIT 400");
        }
        let _ = std::fs::remove_file(p);
    }
}
