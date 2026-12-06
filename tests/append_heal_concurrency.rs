//! Regression tests for the ledger append concurrency bug (torn lines),
//! mirroring the Python suite in the 2026-11-27 ledger repair.
//!
//! Defect class: a raw or interrupted append leaves a complete record
//! WITHOUT its trailing newline; the next canonical append glued onto
//! it, producing one physical line holding two complete JSON records
//! (ledger-0001 lines 22666, 22753, 22755, 22797). Fix: store.rs
//! `append_locked` terminates an unterminated tail under flock before
//! writing (byte-preserving heal), exactly as ledger.py now does.
//!
//! All tests run against temp dirs; the real ~/ledger is never touched.

use ledger_rs::store::append_locked;
use serde_json::{Map, Value};
use std::fs;
use std::io::Write;
use std::path::PathBuf;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ledger-rs-test-{}-{}",
        tag,
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn entry(actor: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("actor".to_string(), Value::String(actor.to_string()));
    m.insert(
        "summary".to_string(),
        Value::String("append regression test".to_string()),
    );
    m
}

fn read_lines(dir: &PathBuf) -> Vec<Vec<u8>> {
    let data = fs::read(dir.join("ledger-0001.jsonl")).unwrap();
    assert!(data.ends_with(b"\n"), "file must end with newline");
    data[..data.len() - 1]
        .split(|b| *b == b'\n')
        .map(|s| s.to_vec())
        .collect()
}

#[test]
fn heal_unterminated_tail() {
    let dir = temp_dir("heal");
    let raw = br#"{"actor":"raw-gremlin","seq":1,"summary":"unterminated"}"#;
    fs::write(dir.join("ledger-0001.jsonl"), raw).unwrap(); // no newline
    let mut e = entry("canonical");
    let (_n, seq, _size) = append_locked(&dir, &mut e).unwrap();
    assert_eq!(seq, 2);
    let lines = read_lines(&dir);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], raw.to_vec(), "raw record bytes modified");
    let second: Value = serde_json::from_slice(&lines[1]).unwrap();
    assert_eq!(second["seq"], Value::from(2));
    assert_eq!(second["actor"], Value::String("canonical".to_string()));
}

#[test]
fn interleave_raw_and_canonical() {
    let dir = temp_dir("interleave");
    let path = dir.join("ledger-0001.jsonl");
    fs::write(&path, b"").unwrap();
    for i in 0..20u64 {
        let raw = format!(
            "{{\"actor\":\"raw-gremlin\",\"seq\":{},\"summary\":\"raw {}\"}}",
            2 * i + 1,
            i
        );
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(raw.as_bytes()).unwrap(); // no newline
        drop(f);
        let mut e = entry("canonical");
        let (_n, seq, _s) = append_locked(&dir, &mut e).unwrap();
        assert_eq!(seq, 2 * i + 2);
    }
    let lines = read_lines(&dir);
    assert_eq!(lines.len(), 40);
    for (idx, ln) in lines.iter().enumerate() {
        let v: Value = serde_json::from_slice(ln).unwrap();
        if v["actor"] == Value::String("canonical".to_string()) {
            assert_eq!(v["seq"], Value::from((idx + 1) as u64));
        }
    }
}

#[test]
fn concurrent_canonical_appends() {
    let dir = temp_dir("concurrency");
    let mut handles = Vec::new();
    for w in 0..8 {
        let d = dir.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..25 {
                let mut e = entry(&format!("worker-{}", w));
                append_locked(&d, &mut e).unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let lines = read_lines(&dir);
    assert_eq!(lines.len(), 200);
    let mut seqs: Vec<u64> = lines
        .iter()
        .map(|ln| {
            let v: Value = serde_json::from_slice(ln).unwrap();
            v["seq"].as_u64().unwrap()
        })
        .collect();
    seqs.sort_unstable();
    assert_eq!(seqs, (1..=200).collect::<Vec<u64>>());
}
