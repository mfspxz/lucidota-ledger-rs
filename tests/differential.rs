//! Differential verification against the live reference, ledger.py —
//! the t009 pattern from proof-ledger extended to the writer path.
//!
//! Method: two sandboxes (fake $HOME), each seeded with a byte copy of the
//! real ~/ledger/ledger-0001.jsonl. The same operation script runs against
//! Python in one sandbox and the Rust binary in the other. Afterwards the
//! ledger files must be BYTE-identical, every command's stdout and exit
//! code identical, and the id-index contents logically identical.
//!
//! Nothing here ever touches the real ~/ledger: both tools resolve the
//! ledger dir from $HOME, and every run is pointed at a sandbox.
//!
//! Skips (with a printed note) when the real ledger or python3 is absent.

use ledger_rs::store;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn real_home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").expect("HOME set"))
}

fn rs_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ledger")
}

fn py_ledger() -> PathBuf {
    real_home().join("ledger/ledger.py")
}

fn sandbox(tag: &str) -> PathBuf {
    let base = std::env::var("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"));
    let d = base.join(format!("ledger-rs-diff-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("ledger")).unwrap();
    d
}

fn seed(sbx: &Path) {
    let real = real_home().join("ledger/ledger-0001.jsonl");
    std::fs::copy(&real, sbx.join("ledger/ledger-0001.jsonl")).unwrap();
}

fn run_py(home: &Path, args: &[&str]) -> Output {
    Command::new("python3")
        .arg(py_ledger())
        .args(args)
        .env("HOME", home)
        .output()
        .expect("run python ledger.py")
}

fn run_rs(home: &Path, args: &[&str]) -> Output {
    Command::new(rs_bin())
        .args(args)
        .env("HOME", home)
        .output()
        .expect("run ledger-rs")
}

fn out_text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Run one op against both, requiring identical exit code and stdout.
/// (stderr is NOT compared: Python tracebacks and argparse wording are not
/// part of the data contract.)
fn both(py_home: &Path, rs_home: &Path, args: &[&str]) {
    let p = run_py(py_home, args);
    let r = run_rs(rs_home, args);
    assert_eq!(
        p.status.code(),
        r.status.code(),
        "exit code for {:?}: py={:?} rs={:?}\npy stderr: {}\nrs stderr: {}",
        args,
        p.status.code(),
        r.status.code(),
        String::from_utf8_lossy(&p.stderr),
        String::from_utf8_lossy(&r.stderr)
    );
    assert_eq!(
        out_text(&p),
        out_text(&r),
        "stdout for {:?}\npy: {}\nrs: {}",
        args,
        out_text(&p),
        out_text(&r)
    );
}

fn sha256_file(p: &Path) -> String {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(p).unwrap();
    let d = Sha256::digest(&bytes);
    d.iter().map(|b| format!("{:02x}", b)).collect()
}

fn dump_id_index(home: &Path) -> String {
    let script = "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); \
        rows=c.execute('SELECT id, file, seq FROM ids ORDER BY id, file, seq').fetchall(); \
        print('\\n'.join(repr(r) for r in rows))";
    let db = home.join("ledger/id-index.sqlite");
    let o = Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(&db)
        .output()
        .expect("dump id index");
    assert!(o.status.success(), "id dump failed: {}", String::from_utf8_lossy(&o.stderr));
    out_text(&o)
}

#[test]
fn differential_ops_on_real_ledger_copy() {
    if !py_ledger().exists() || !real_home().join("ledger/ledger-0001.jsonl").exists() {
        eprintln!("SKIP: real ledger or ledger.py absent");
        return;
    }
    let py_home = sandbox("py");
    let rs_home = sandbox("rs");
    seed(&py_home);
    seed(&rs_home);

    // --- appends (writer-supplied ts -> fully deterministic bytes) ---
    let appends: &[&str] = &[
        // standard attributed entry
        r#"{"actor":"lucidota","device":"vm","chat":"main","type":"action","summary":"diff one","detail":"plain","verdict":1,"refs":[],"ts":"2026-01-01T00:00:00+00:00"}"#,
        // unicode + astral + control escapes
        r#"{"actor":"zackary","device":"vm","chat":"main","type":"chat","summary":"üñï 😀","detail":"tab\tnewline\nctrl","ts":"2026-01-01T00:00:01+00:00"}"#,
        // floats incl. the 1-ulp-prone one and exponent forms
        r#"{"actor":"lucidota","type":"observation","summary":"floats","detail":"x","floats":[6.666666666666667,1.6216216216216217,1e20,1e16,0.0001,0.00001,1.5e-7,5.5,100.0,2.0,0.1],"ts":"2026-01-01T00:00:02+00:00"}"#,
        // writer-supplied id + seq (both get overwritten/recomputed by the tool)
        r#"{"actor":"lucidota","type":"action","summary":"spoof attempt","id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","seq":1,"ts":"2026-01-01T00:00:03+00:00"}"#,
        // duplicate content of append #1 apart from ts (same canonical id)
        r#"{"actor":"lucidota","device":"vm","chat":"main","type":"action","summary":"diff one","detail":"plain","verdict":1,"refs":[],"ts":"2026-01-01T00:00:04+00:00"}"#,
        // explicit access levels
        r#"{"actor":"lucidota","type":"action","summary":"op entry","access":"operator","ts":"2026-01-01T00:00:05+00:00"}"#,
        r#"{"actor":"lucidota","type":"action","summary":"shared entry","access":"shareable","ts":"2026-01-01T00:00:06+00:00"}"#,
        // empty object (all defaults)
        r#"{"ts":"2026-01-01T00:00:07+00:00"}"#,
        // nested containers, big int, negative int, bool/null detail
        r#"{"actor":"a","type":"system","summary":"nested","detail":{"deep":[true,false,null,{"n":1795299537746,"m":-42}]},"ts":"2026-01-01T00:00:08+00:00"}"#,
        // non-string access value (RBAC must treat as private)
        r#"{"actor":"a","type":"action","summary":"weird access","access":5,"ts":"2026-01-01T00:00:09+00:00"}"#,
    ];
    for a in appends {
        both(&py_home, &rs_home, &[a]);
    }

    // --- reads over the full copied history + the new appends ---
    let reads: &[&[&str]] = &[
        &["read", "--as", "owner", "--limit", "50"],
        &["read", "--as", "operator", "--limit", "37"],
        &["read", "--as", "shareable", "--limit", "1000"],
        &["read", "--as", "owner", "--grep", "floats"],
        &["read", "--as", "owner", "--grep", "ÜÑÏ"],
        &["read", "--as", "owner", "--seq", "17455"],
        &["read", "--as", "owner", "--seq", "614"], // legacy duplicate seq
        &["read", "--as", "owner", "--id", "a8ac6eba"],
        &["read", "--as", "shareable", "--grep", "diff one"],
        &["read", "--as", "owner", "--limit", "3", "--grep", "the"],
        &["read", "--as", "owner", "--limit", "-1"], // negative limit: Python shows exactly 1
    ];
    for r in reads {
        both(&py_home, &rs_home, r);
    }

    // --- id-backfill over the whole file ---
    both(&py_home, &rs_home, &["id-backfill"]);

    // --- error paths: exit codes ---
    both(&py_home, &rs_home, &["read", "--as", "bogus"]);
    both(&py_home, &rs_home, &["read"]);
    both(&py_home, &rs_home, &["frobnicate"]);
    both(&py_home, &rs_home, &["{not json"]);
    both(&py_home, &rs_home, &["search", "anything", "--as", "owner"]); // no embeddings in sandbox

    // --- final state must be byte-identical ---
    let py_file = py_home.join("ledger/ledger-0001.jsonl");
    let rs_file = rs_home.join("ledger/ledger-0001.jsonl");
    assert_eq!(
        sha256_file(&py_file),
        sha256_file(&rs_file),
        "ledger files diverged"
    );
    assert_eq!(
        std::fs::read(&py_file).unwrap(),
        std::fs::read(&rs_file).unwrap(),
        "ledger file bytes diverged"
    );
    assert_eq!(
        dump_id_index(&py_home),
        dump_id_index(&rs_home),
        "id-index contents diverged"
    );

    // --- appends WITHOUT writer ts: bytes differ only in the ts value ---
    let a = r#"{"actor":"lucidota","type":"action","summary":"no-ts append"}"#;
    let p = run_py(&py_home, &[a]);
    let r = run_rs(&rs_home, &[a]);
    assert_eq!(out_text(&p), out_text(&r), "no-ts append stdout");
    let py_bytes = std::fs::read(&py_file).unwrap();
    let rs_bytes = std::fs::read(&rs_file).unwrap();
    let py_last = py_bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .last()
        .unwrap();
    let rs_last = rs_bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .last()
        .unwrap();
    let mut pv: serde_json::Value =
        serde_json::from_slice(py_last).unwrap();
    let mut rv: serde_json::Value =
        serde_json::from_slice(rs_last).unwrap();
    let pts = pv["ts"].as_str().unwrap().to_string();
    let rts = rv["ts"].as_str().unwrap().to_string();
    // Python isoformat shape: YYYY-MM-DDTHH:MM:SS[.ffffff]+00:00
    for t in [&pts, &rts] {
        assert!(t.ends_with("+00:00") && t.len() == 25 || t.len() == 32, "ts shape: {}", t);
    }
    pv.as_object_mut().unwrap().insert("ts".into(), "TS".into());
    rv.as_object_mut().unwrap().insert("ts".into(), "TS".into());
    assert_eq!(pv, rv, "no-ts append differs beyond ts");
    // Whole files identical once the final lines' ts is normalized:
    assert_eq!(py_bytes.len(), rs_bytes.len(), "file sizes diverged after no-ts append");

    let _ = std::fs::remove_dir_all(&py_home);
    let _ = std::fs::remove_dir_all(&rs_home);
}

#[test]
fn rotation_and_empty_embed_backfill() {
    if !py_ledger().exists() {
        eprintln!("SKIP: ledger.py absent");
        return;
    }
    // Rotation: a >=10GB active file (sparse — the size check precedes any
    // read, so no real 10GB of IO) must push the append to ledger-0002.
    let py_home = sandbox("rot-py");
    let rs_home = sandbox("rot-rs");
    for home in [&py_home, &rs_home] {
        let f = std::fs::File::create(home.join("ledger/ledger-0001.jsonl")).unwrap();
        f.set_len(store::TEN_GB).unwrap();
        drop(f);
    }
    let entry = r#"{"actor":"fleet","type":"action","summary":"post-rotation","ts":"2026-01-01T00:00:00+00:00"}"#;
    let p = run_py(&py_home, &[entry]);
    let r = run_rs(&rs_home, &[entry]);
    assert_eq!(p.status.code(), r.status.code());
    assert_eq!(out_text(&p), out_text(&r), "rotation stdout");
    assert!(out_text(&p).contains("file=ledger-0002.jsonl"), "{}", out_text(&p));
    assert!(out_text(&p).contains("seq=1"), "{}", out_text(&p));
    assert_eq!(
        std::fs::read(py_home.join("ledger/ledger-0002.jsonl")).unwrap(),
        std::fs::read(rs_home.join("ledger/ledger-0002.jsonl")).unwrap(),
        "ledger-0002 bytes diverged"
    );
    // The 10GB file must be untouched (still exactly TEN_GB, still sparse zeros).
    for home in [&py_home, &rs_home] {
        let meta = std::fs::metadata(home.join("ledger/ledger-0001.jsonl")).unwrap();
        assert_eq!(meta.len(), store::TEN_GB);
    }
    let _ = std::fs::remove_dir_all(&py_home);
    let _ = std::fs::remove_dir_all(&rs_home);

    // embed-backfill with zero entries: exact no-work output, no model needed.
    // Python imports ~/workspace/ledger-upgrade/embed at command start
    // (before any work), so the sandboxes get the production-shaped path
    // via symlink; without it Python dies with ModuleNotFoundError even
    // for zero work — an import-order fact recorded in the port report.
    let py_home = sandbox("emb-py");
    let rs_home = sandbox("emb-rs");
    for home in [&py_home, &rs_home] {
        let link_dir = home.join("workspace");
        std::fs::create_dir_all(&link_dir).unwrap();
        std::os::unix::fs::symlink(
            real_home().join("workspace/ledger-upgrade"),
            link_dir.join("ledger-upgrade"),
        )
        .unwrap();
    }
    both(&py_home, &rs_home, &["embed-backfill"]);
    let _ = std::fs::remove_dir_all(&py_home);
    let _ = std::fs::remove_dir_all(&rs_home);
}

/// Concurrency: parallel writers must not interleave or lose entries, and
/// seq must stay glued to the physical line number (seq == line count).
/// Runs three fleets: Python-only, Rust-only, and MIXED (the transition
/// scenario — both tools appending to one file through the same flock).
#[test]
fn concurrent_appends_never_interleave_or_lose() {
    if !py_ledger().exists() {
        eprintln!("SKIP: ledger.py absent");
        return;
    }
    fn fleet(tag: &str, workers: &[(&str, u32)]) -> PathBuf {
        // workers: (impl, count of appends for that worker slot)
        let home = sandbox(tag);
        let mut handles = Vec::new();
        let mut total = 0u32;
        for (wi, (kind, count)) in workers.iter().enumerate() {
            total += count;
            let home_c = home.clone();
            let kind = kind.to_string();
            let count = *count;
            handles.push(std::thread::spawn(move || {
                for i in 0..count {
                    let entry = format!(
                        r#"{{"actor":"fleet","type":"action","summary":"fleet {} {} {}","seq_probe":{}}}"#,
                        kind, wi, i, i
                    );
                    let o = if kind == "py" {
                        run_py(&home_c, &[&entry])
                    } else {
                        run_rs(&home_c, &[&entry])
                    };
                    assert!(o.status.success(), "append failed: {}", String::from_utf8_lossy(&o.stderr));
                    assert!(out_text(&o).starts_with("ok seq="), "bad stdout: {}", out_text(&o));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        // Verify: exact line count, every line parses, seq == line number,
        // unique ids.
        let file = home.join("ledger/ledger-0001.jsonl");
        let text = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len() as u32, total, "{}: line count", tag);
        let mut ids = HashSet::new();
        for (i, line) in lines.iter().enumerate() {
            let v: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("{}: torn line {}: {}", tag, i + 1, e));
            assert_eq!(
                v["seq"].as_u64().unwrap(),
                (i + 1) as u64,
                "{}: seq != line number at line {}",
                tag,
                i + 1
            );
            assert!(ids.insert(v["id"].as_str().unwrap().to_string()), "{}: dup id", tag);
        }
        home
    }

    let py_workers: Vec<(&str, u32)> = (0..6).map(|_| ("py", 15)).collect();
    let h = fleet("conc-py", &py_workers);
    let _ = std::fs::remove_dir_all(&h);

    let rs_workers: Vec<(&str, u32)> = (0..6).map(|_| ("rs", 15)).collect();
    let h = fleet("conc-rs", &rs_workers);
    let _ = std::fs::remove_dir_all(&h);

    let mut mixed: Vec<(&str, u32)> = Vec::new();
    for _ in 0..3 {
        mixed.push(("py", 15));
        mixed.push(("rs", 15));
    }
    let h = fleet("conc-mixed", &mixed);
    let _ = std::fs::remove_dir_all(&h);
}
