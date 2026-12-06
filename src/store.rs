//! Storage layer mirroring ledger.py's storage functions byte-for-byte:
//! `append_locked` (flock + line-count seq + fsync, 10GB rotation),
//! `iter_entries` (sorted ledger-*.jsonl, strip, strict per-line parse),
//! and the sqlite id index (`id_db` / `index_id`).

use crate::pyjson::{canonical_id, py_dumps, DumpsOpts};
use fs2::FileExt;
use rusqlite::{params, Connection};
use serde_json::{Map, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const TEN_GB: u64 = 10 * 1024 * 1024 * 1024;
#[allow(dead_code)]
pub const EMBED_MODEL: &str = "BAAI/bge-small-en-v1.5-onnx-Q";
#[allow(dead_code)]
pub const EMBED_DIM: i64 = 384;

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn ledger_dir() -> PathBuf {
    home_dir().join("ledger")
}

pub fn id_db_path(dir: &Path) -> PathBuf {
    dir.join("id-index.sqlite")
}

pub fn emb_db_path(dir: &Path) -> PathBuf {
    dir.join("embeddings.sqlite")
}

/// `datetime.now(timezone.utc).isoformat()` — 6-digit fraction when the
/// microsecond component is nonzero, none when it is zero, `+00:00` suffix.
pub fn now_iso() -> String {
    use chrono::{DateTime, Datelike, Timelike};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let micros = now.subsec_micros();
    let dt = DateTime::from_timestamp(secs, micros * 1000).unwrap_or(DateTime::UNIX_EPOCH);
    let mut s = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    );
    if micros != 0 {
        s.push_str(&format!(".{:06}", micros));
    }
    s.push_str("+00:00");
    s
}

/// Count lines the way Python's `sum(1 for _ in f)` does on a `\n`-written
/// file: every `\n` terminates a line, and a non-empty tail without a
/// trailing `\n` is one more line.
fn count_lines(f: &mut File) -> io::Result<u64> {
    f.seek(SeekFrom::Start(0))?;
    let mut buf = [0u8; 65536];
    let mut total: u64 = 0;
    let mut newlines: u64 = 0;
    let mut last: Option<u8> = None;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        for &b in &buf[..n] {
            if b == b'\n' {
                newlines += 1;
            }
        }
        last = Some(buf[n - 1]);
    }
    if total == 0 {
        return Ok(0);
    }
    Ok(match last {
        Some(b'\n') => newlines,
        _ => newlines + 1,
    })
}

/// ledger.py `append_locked`: pick the active file, assign seq, append —
/// all under an exclusive flock. Returns (file_number, seq, size_after).
/// Mutates `entry` exactly as Python does (access default, id, ts, seq —
/// with Python dict insertion-order semantics via IndexMap).
pub fn append_locked(dir: &Path, entry: &mut Map<String, Value>) -> io::Result<(u32, u64, u64)> {
    let mut n: u32 = 1;
    loop {
        let path = dir.join(format!("ledger-{:04}.jsonl", n));
        let mut f = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&path)?;
        f.lock_exclusive()?;
        let outcome = (|| -> io::Result<Option<(u64, u64)>> {
            let size = f.metadata()?.len();
            if size >= TEN_GB {
                return Ok(None);
            }
            let seq = count_lines(&mut f)? + 1;
            // Heal an unterminated tail before appending (mirrors
            // ledger.py): a prior raw or interrupted append may have
            // left the last record without its trailing newline.
            // Terminating it preserves that record's bytes exactly and
            // stops this append from gluing onto it (torn-line defect
            // class repaired 2026-11-27: ledger-0001 lines
            // 22666/22753/22755/22797 held two complete records each).
            // count_lines already counts an unterminated tail as one
            // line, so seq is unaffected. The file is opened with
            // append(true), so the write lands at EOF.
            if size > 0 {
                let mut last = [0u8; 1];
                f.seek(SeekFrom::Start(size - 1))?;
                f.read_exact(&mut last)?;
                if last[0] != b'\n' {
                    f.write_all(b"\n")?;
                }
            }
            if !entry.contains_key("access") {
                entry.insert(
                    "access".to_string(),
                    Value::String("private".to_string()),
                );
            }
            let id = canonical_id(entry);
            entry.insert("id".to_string(), Value::String(id));
            if !entry.contains_key("ts") {
                entry.insert("ts".to_string(), Value::String(now_iso()));
            }
            entry.insert("seq".to_string(), Value::from(seq));
            let mut line = py_dumps(
                &Value::Object(entry.clone()),
                DumpsOpts {
                    sort_keys: false,
                    ensure_ascii: true,
                    compact: false,
                },
            );
            line.push('\n');
            f.write_all(line.as_bytes())?;
            f.sync_all()?;
            let size_after = f.metadata()?.len();
            Ok(Some((seq, size_after)))
        })();
        let _ = f.unlock();
        match outcome? {
            Some((seq, size_after)) => return Ok((n, seq, size_after)),
            None => {
                n += 1;
                continue;
            }
        }
    }
}

/// ledger.py `id_db()`: open (creating if needed) the id index.
pub fn id_db(dir: &Path) -> rusqlite::Result<Connection> {
    fs::create_dir_all(dir).ok();
    let conn = Connection::open(id_db_path(dir))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ids(id TEXT, file TEXT, seq INT, \
         PRIMARY KEY(id, seq))",
    )?;
    Ok(conn)
}

/// ledger.py `emb_db()`: open (creating if needed) the embeddings sidecar.
pub fn emb_db(dir: &Path) -> rusqlite::Result<Connection> {
    fs::create_dir_all(dir).ok();
    let conn = Connection::open(emb_db_path(dir))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS embeddings(id TEXT PRIMARY KEY, \
         model TEXT, dim INT, vec BLOB)",
    )?;
    Ok(conn)
}

/// Bind a JSON value into the `seq INT` column the way Python's sqlite3
/// module binds it: None->NULL, bool->0/1, int->INTEGER, float->REAL,
/// str->TEXT (column affinity leaves non-numeric text as TEXT).
pub fn bind_seq(v: Option<&Value>) -> rusqlite::types::Value {
    use rusqlite::types::Value as Rv;
    match v {
        None | Some(Value::Null) => Rv::Null,
        Some(Value::Bool(b)) => Rv::Integer(if *b { 1 } else { 0 }),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                Rv::Integer(i)
            } else if let Some(u) = n.as_u64() {
                Rv::Integer(u as i64)
            } else if let Some(f) = n.as_f64() {
                Rv::Real(f)
            } else {
                Rv::Null
            }
        }
        Some(Value::String(s)) => Rv::Text(s.clone()),
        Some(_) => Rv::Null,
    }
}

/// ledger.py `index_id`: single INSERT OR IGNORE, committed immediately.
pub fn index_id(dir: &Path, item_id: &str, fname: &str, seq: u64) -> rusqlite::Result<()> {
    let conn = id_db(dir)?;
    conn.execute(
        "INSERT OR IGNORE INTO ids(id, file, seq) VALUES (?1, ?2, ?3)",
        params![item_id, fname, seq as i64],
    )?;
    Ok(())
}

#[derive(Debug)]
pub enum ScanError {
    Io(io::Error),
    /// A line that is not a parseable JSON object — Python raises
    /// json.JSONDecodeError (or AttributeError on `.get`) and aborts.
    BadLine { file: String, line_no: usize },
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScanError::Io(e) => write!(f, "io: {}", e),
            ScanError::BadLine { file, line_no } => {
                write!(f, "unparseable ledger line {}:{}", file, line_no)
            }
        }
    }
}

impl std::error::Error for ScanError {}

/// ledger.py `iter_entries`: yield (file, entry) oldest first over the
/// sorted `ledger-*.jsonl` files. Implemented as a callback scan; returning
/// `false` from the callback stops iteration (Python `break`).
pub fn scan_entries(
    dir: &Path,
    cb: &mut dyn FnMut(&str, &Map<String, Value>) -> bool,
) -> Result<(), ScanError> {
    let mut files: Vec<String> = Vec::new();
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(ScanError::Io(e)),
    };
    for ent in rd {
        let ent = ent.map_err(ScanError::Io)?;
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.starts_with("ledger-") && name.ends_with(".jsonl") {
            files.push(name);
        }
    }
    files.sort();
    for fname in files {
        let raw = fs::read(dir.join(&fname)).map_err(ScanError::Io)?;
        // Python opens with errors="replace".
        let text = String::from_utf8_lossy(&raw);
        for (idx, line) in text.split('\n').enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let parsed: Value = serde_json::from_str(line).map_err(|_| ScanError::BadLine {
                file: fname.clone(),
                line_no: idx + 1,
            })?;
            match parsed {
                Value::Object(map) => {
                    if !cb(&fname, &map) {
                        return Ok(());
                    }
                }
                _ => {
                    return Err(ScanError::BadLine {
                        file: fname.clone(),
                        line_no: idx + 1,
                    })
                }
            }
        }
    }
    Ok(())
}

/// ledger.py `can_see`: owner sees all; operator sees operator+shareable;
/// shareable sees shareable only. Missing/unknown label -> private (0).
pub fn access_level(access: Option<&Value>) -> i64 {
    match access {
        Some(Value::String(s)) => match s.as_str() {
            "operator" => 1,
            "shareable" => 2,
            _ => 0,
        },
        _ => 0,
    }
}

pub fn role_clearance(role: &str) -> Option<i64> {
    match role {
        "owner" => Some(0),
        "operator" => Some(1),
        "shareable" => Some(2),
        _ => None,
    }
}

pub fn can_see(role: &str, access: Option<&Value>) -> bool {
    let clearance = role_clearance(role).unwrap_or(0);
    access_level(access) >= clearance
}

/// `_s()` + `embed_text_of()` from ledger.py (used by embed-backfill).
pub fn embed_text_of(entry: &Map<String, Value>) -> String {
    fn s(v: Option<&Value>) -> String {
        match v {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => py_dumps(
                other,
                DumpsOpts {
                    sort_keys: false,
                    ensure_ascii: false,
                    compact: false,
                },
            ),
        }
    }
    if let Some(body) = entry.get("body") {
        if !matches!(body, Value::Null) && body != &Value::String(String::new()) {
            // Python: `if body:` — truthiness. Empty string/list/dict and
            // false/0 are falsy; handled by the caller's comparisons below.
            let truthy = match body {
                Value::String(s) => !s.is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Object(m) => !m.is_empty(),
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
                Value::Null => false,
            };
            if truthy {
                return s(Some(body));
            }
        }
    }
    format!("{}\n{}", s(entry.get("summary")), s(entry.get("detail")))
}
