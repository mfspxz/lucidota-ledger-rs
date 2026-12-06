//! `ledger` — Rust port of `~/ledger/ledger.py` (see RUST-PORT report).
//!
//! Command surface, mirrored 1:1:
//!   ledger '<json entry>'                 append (same contract as Python)
//!   ledger read --as ROLE [--seq N] [--id HEX] [--grep STR] [--limit N]
//!   ledger search "query" --as ROLE [--top-k N]
//!   ledger id-backfill
//!   ledger embed-backfill [--limit N]
//!
//! The ledger directory resolves from $HOME exactly like Python's
//! `os.path.expanduser("~/ledger")`, which is what makes sandboxed
//! differential testing against ledger.py possible.

use ledger_rs::pyjson::{canonical_id, py_dumps, DumpsOpts};
use ledger_rs::store;
use rusqlite::{params, Connection};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::io::Write as _;
use std::path::Path;
use std::process::exit;
use store::*;

const USAGE: &str = "usage: ledger.py '<json entry>' | \
ledger read --as owner|operator|shareable [--seq N] [--id HEX] [--grep STR] [--limit N] | \
ledger search QUERY --as ROLE [--top-k N] | ledger id-backfill | ledger embed-backfill [--limit N]";

fn fatal_scan(e: &ScanError) -> ! {
    eprintln!("ledger: {}", e);
    exit(1)
}

fn cmd_write(dir: &Path, entry: &mut Map<String, Value>) {
    let (n, seq, size) = match append_locked(dir, entry) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("ledger: append failed: {}", e);
            exit(1);
        }
    };
    let id = entry
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let fname = format!("ledger-{:04}.jsonl", n);
    if let Err(e) = index_id(dir, &id, &fname, seq) {
        eprintln!("ledger: id index failed: {}", e);
        exit(1);
    }
    println!(
        "ok seq={} id={} file={} size={}",
        seq,
        &id[..16.min(id.len())],
        fname,
        size
    );
    fire_sync();
}

/// ledger.py's best-effort live mirror: throttled spawn of
/// ~/workspace/system/ledger-sync.py. All errors swallowed, exactly as in
/// Python; the push never breaks the local append.
fn fire_sync() {
    let sync = home_dir().join("workspace/system/ledger-sync.py");
    if !sync.exists() {
        return;
    }
    let throttle = Path::new("/tmp/ledger-sync-throttle");
    let last: f64 = std::fs::read_to_string(throttle)
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(0.0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    if now - last < 90.0 {
        return;
    }
    if std::fs::write(throttle, format!("{}", now)).is_err() {
        return;
    }
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new("python3");
    cmd.arg(&sync)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = cmd.spawn();
}

struct ReadArgs {
    role: String,
    seq: Option<i64>,
    id: Option<String>,
    grep: Option<String>,
    limit: i64,
}

fn seq_matches(stored: Option<&Value>, want: i64) -> bool {
    match stored {
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i == want
            } else if let Some(u) = n.as_u64() {
                u == want as u64
            } else if let Some(f) = n.as_f64() {
                f == want as f64
            } else {
                false
            }
        }
        // Python: True == 1 and False == 0 (bool is an int subclass).
        Some(Value::Bool(b)) => (*b as i64) == want,
        _ => false,
    }
}

fn cmd_read(dir: &Path, args: &ReadArgs) {
    if role_clearance(&args.role).is_none() {
        eprintln!("unknown role: {}", args.role);
        exit(2);
    }
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    let mut shown: i64 = 0;
    let grep_blob_needle = args.grep.as_ref().map(|g| g.to_lowercase());
    let res = scan_entries(dir, &mut |_fname, e| {
        if !can_see(&args.role, e.get("access")) {
            return true;
        }
        if let Some(want) = args.seq {
            if !seq_matches(e.get("seq"), want) {
                return true;
            }
        }
        if let Some(prefix) = &args.id {
            let idv = e.get("id");
            match idv {
                None => {
                    if !prefix.is_empty() {
                        return true;
                    }
                }
                Some(Value::String(s)) => {
                    if !s.starts_with(prefix.as_str()) {
                        return true;
                    }
                }
                Some(_) => {
                    // Python: .startswith on a non-str raises AttributeError.
                    eprintln!("ledger: AttributeError: entry id is not a string");
                    exit(1);
                }
            }
        }
        if let Some(needle) = &grep_blob_needle {
            let blob = py_dumps(
                &Value::Object(e.clone()),
                DumpsOpts {
                    sort_keys: false,
                    ensure_ascii: false,
                    compact: false,
                },
            )
            .to_lowercase();
            if !blob.contains(needle.as_str()) {
                return true;
            }
        }
        let line = py_dumps(
            &Value::Object(e.clone()),
            DumpsOpts {
                sort_keys: false,
                ensure_ascii: false,
                compact: false,
            },
        );
        let _ = writeln!(out, "{}", line);
        shown += 1;
        if args.limit != 0 && shown >= args.limit {
            return false;
        }
        true
    });
    let _ = out.flush();
    if let Err(e) = res {
        fatal_scan(&e);
    }
}

fn cmd_id_backfill(dir: &Path) {
    let conn = match id_db(dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ledger: id db failed: {}", e);
            exit(1);
        }
    };
    let mut total: u64 = 0;
    let mut seen: HashSet<String> = HashSet::new();
    let mut dup: u64 = 0;
    let mut rows: Vec<(String, String, rusqlite::types::Value)> = Vec::new();
    let res = scan_entries(dir, &mut |fname, e| {
        let eid = canonical_id(e);
        total += 1;
        if seen.contains(&eid) {
            dup += 1;
        }
        seen.insert(eid.clone());
        rows.push((eid, fname.to_string(), bind_seq(e.get("seq"))));
        true
    });
    if let Err(e) = res {
        fatal_scan(&e);
    }
    // Python commits once at the end; a crash mid-scan rolls back. Match by
    // inserting inside one transaction after a successful scan.
    let mut conn = conn;
    let tx = match conn.transaction() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("ledger: id db failed: {}", e);
            exit(1);
        }
    };
    for (eid, fname, seq) in &rows {
        if let Err(e) = tx.execute(
            "INSERT OR IGNORE INTO ids(id, file, seq) VALUES (?1, ?2, ?3)",
            params![eid, fname, seq],
        ) {
            eprintln!("ledger: id index failed: {}", e);
            exit(1);
        }
    }
    if let Err(e) = tx.commit() {
        eprintln!("ledger: id index commit failed: {}", e);
        exit(1);
    }
    let mut out = Map::new();
    out.insert("entries".into(), Value::from(total));
    out.insert("unique_ids".into(), Value::from(seen.len() as u64));
    out.insert("content_dupes".into(), Value::from(dup));
    out.insert(
        "collisions".into(),
        Value::String("none (sha256)".into()),
    );
    println!(
        "{}",
        py_dumps(
            &Value::Object(out),
            DumpsOpts {
                sort_keys: false,
                ensure_ascii: true,
                compact: false,
            }
        )
    );
}

/// The embedding-model commands. The preconditions and the no-work paths
/// are byte-identical to ledger.py; the ONNX inference itself is the one
/// staged gap (see RUST-PORT report, cutover step 2).
///
/// INX-043 re-documentation (2026-11-24, measured — the exit-3 path stays
/// until the embedder is wired): the Python embedder
/// (~/workspace/ledger-upgrade/embed.py) loads
/// BAAI/bge-small-en-v1.5-onnx-Q, model_optimized.onnx = 66,465,124 bytes
/// on disk + tokenizer.json 711,396 bytes, dim 384, CPUExecutionProvider;
/// the production embeddings.sqlite holds 11,902 embedded rows. Measured
/// load cost on this box, 2026-11-24: the embedder cannot even be loaded
/// in the current system python — `import onnxruntime` raises
/// ModuleNotFoundError (onnxruntime/tokenizers absent; numpy 1.26.4 only),
/// so per-query inference cost is presently UNMEASURABLE here and
/// ledger.py search is equally down in this environment. Wiring options
/// when this is picked up: (a) ort crate + the same ONNX file (keeps one
/// model on disk, ~66 MB, session load is the dominant cold cost), or
/// (b) shell out to the Python embedder (reintroduces the Python runtime
/// the cutover exists to remove). Option (a) is the recorded direction.
fn cmd_search(dir: &Path, query: &str, role: &str, _top_k: i64) {
    if role_clearance(role).is_none() {
        eprintln!("unknown role: {}", role);
        exit(2);
    }
    let emb = emb_db_path(dir);
    if !emb.exists() {
        eprintln!("no embeddings yet: run `ledger.py embed-backfill` first");
        exit(3);
    }
    let conn = match Connection::open(&emb) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ledger: embeddings db failed: {}", e);
            exit(1);
        }
    };
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM embeddings", [], |r| r.get(0))
        .unwrap_or(0);
    if count == 0 {
        eprintln!("no embeddings yet: run `ledger.py embed-backfill` first");
        exit(3);
    }
    let _ = query;
    eprintln!(
        "ledger-rs: search needs the ONNX embedding backend ({} rows present); \
         not yet ported — use ledger.py search (cutover step 2)",
        count
    );
    exit(3);
}

fn cmd_embed_backfill(dir: &Path, _limit: i64) {
    let conn = match emb_db(dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ledger: embeddings db failed: {}", e);
            exit(1);
        }
    };
    let mut have: HashSet<String> = HashSet::new();
    {
        let mut stmt = match conn.prepare("SELECT id FROM embeddings") {
            Ok(s) => s,
            Err(e) => {
                eprintln!("ledger: embeddings db failed: {}", e);
                exit(1);
            }
        };
        let rows = stmt.query_map([], |r| r.get::<_, String>(0));
        if let Ok(rows) = rows {
            for r in rows.flatten() {
                have.insert(r);
            }
        }
    }
    let mut todo: Vec<(String, String)> = Vec::new();
    let res = scan_entries(dir, &mut |_fname, e| {
        let eid = match e.get("id") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => canonical_id(e),
        };
        if !have.contains(&eid) {
            todo.push((eid, embed_text_of(e)));
        }
        true
    });
    if let Err(e) = res {
        fatal_scan(&e);
    }
    if todo.is_empty() {
        let mut out = Map::new();
        out.insert("embedded".into(), Value::from(0));
        out.insert("remaining".into(), Value::from(0));
        println!(
            "{}",
            py_dumps(
                &Value::Object(out),
                DumpsOpts {
                    sort_keys: false,
                    ensure_ascii: true,
                    compact: false,
                }
            )
        );
        return;
    }
    eprintln!(
        "ledger-rs: embed-backfill has {} entries to embed; the ONNX embedding \
         backend is not yet ported — use ledger.py embed-backfill (cutover step 2)",
        todo.len()
    );
    exit(3);
}

fn usage_exit() -> ! {
    eprintln!("{}", USAGE);
    exit(2)
}

fn parse_i64(s: &str) -> Option<i64> {
    // Python argparse type=int uses int(): tolerates surrounding whitespace
    // and a leading sign.
    s.trim().parse::<i64>().ok()
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let dir = ledger_dir();

    // Write path: first arg that strips to a leading "{" is the entry JSON.
    if let Some(first) = argv.first() {
        if first.trim_start().starts_with('{') {
            let parsed: Result<Value, _> = serde_json::from_str(first);
            match parsed {
                Ok(Value::Object(mut map)) => {
                    let _ = std::fs::create_dir_all(&dir);
                    cmd_write(&dir, &mut map);
                    return;
                }
                _ => {
                    eprintln!("usage: ledger.py '<json entry>'");
                    exit(2);
                }
            }
        }
    }

    if argv.is_empty() {
        usage_exit();
    }
    if argv[0] == "-h" || argv[0] == "--help" {
        println!("{}", USAGE);
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    match argv[0].as_str() {
        "read" => {
            let mut args = ReadArgs {
                role: String::new(),
                seq: None,
                id: None,
                grep: None,
                limit: 0,
            };
            let mut have_role = false;
            let mut i = 1;
            while i < argv.len() {
                let a = &argv[i];
                let (flag, inline_val): (&str, Option<String>) = match a.split_once('=') {
                    Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
                    _ => (a.as_str(), None),
                };
                let take = |i: &mut usize| -> String {
                    if let Some(v) = &inline_val {
                        return v.clone();
                    }
                    *i += 1;
                    if *i >= argv.len() {
                        usage_exit();
                    }
                    argv[*i].clone()
                };
                match flag {
                    "--as" => {
                        args.role = take(&mut i);
                        have_role = true;
                    }
                    "--seq" => {
                        let v = take(&mut i);
                        args.seq = Some(parse_i64(&v).unwrap_or_else(|| usage_exit()));
                    }
                    "--id" => args.id = Some(take(&mut i)),
                    "--grep" => args.grep = Some(take(&mut i)),
                    "--limit" => {
                        let v = take(&mut i);
                        args.limit = parse_i64(&v).unwrap_or_else(|| usage_exit());
                    }
                    "-h" | "--help" => {
                        println!("{}", USAGE);
                        return;
                    }
                    _ => usage_exit(),
                }
                i += 1;
            }
            if !have_role || role_clearance(&args.role).is_none() {
                usage_exit();
            }
            cmd_read(&dir, &args);
        }
        "search" => {
            let mut query: Option<String> = None;
            let mut role: Option<String> = None;
            let mut top_k: i64 = 5;
            let mut i = 1;
            while i < argv.len() {
                let a = &argv[i];
                let (flag, inline_val): (&str, Option<String>) = match a.split_once('=') {
                    Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
                    _ => (a.as_str(), None),
                };
                match flag {
                    "--as" | "--top-k" => {
                        let v = if let Some(v) = inline_val {
                            v
                        } else {
                            i += 1;
                            if i >= argv.len() {
                                usage_exit();
                            }
                            argv[i].clone()
                        };
                        if flag == "--as" {
                            role = Some(v);
                        } else {
                            top_k = parse_i64(&v).unwrap_or_else(|| usage_exit());
                        }
                    }
                    "-h" | "--help" => {
                        println!("{}", USAGE);
                        return;
                    }
                    _ if !a.starts_with('-') && query.is_none() => {
                        query = Some(a.clone());
                    }
                    _ => usage_exit(),
                }
                i += 1;
            }
            let (Some(q), Some(r)) = (query, role) else {
                usage_exit();
            };
            if role_clearance(&r).is_none() {
                usage_exit();
            }
            cmd_search(&dir, &q, &r, top_k);
        }
        "id-backfill" => {
            if argv.len() != 1 {
                usage_exit();
            }
            cmd_id_backfill(&dir);
        }
        "embed-backfill" => {
            let mut limit: i64 = 0;
            let mut i = 1;
            while i < argv.len() {
                let a = &argv[i];
                if a == "--limit" {
                    i += 1;
                    if i >= argv.len() {
                        usage_exit();
                    }
                    limit = parse_i64(&argv[i]).unwrap_or_else(|| usage_exit());
                } else if let Some(v) = a.strip_prefix("--limit=") {
                    limit = parse_i64(v).unwrap_or_else(|| usage_exit());
                } else {
                    usage_exit();
                }
                i += 1;
            }
            cmd_embed_backfill(&dir, limit);
        }
        _ => usage_exit(),
    }
}
