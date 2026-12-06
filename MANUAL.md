**ledger-rs — Manual**

Version: 1.0.0
Updated: 2026-11-24
Changelog: → 8
Content: CC0 1.0. Code samples: MIT.

This manual covers ledger-rs at `~/workspace/ledger-rs`: the Rust port of `~/ledger/ledger.py`, the estate's append-only ledger writer and reader. The Python implementation remains authoritative until cutover; see → 1.3. When this manual and the code disagree, the code wins; see → 1.6.

# 1 Overview

ledger-rs mirrors the Python ledger's command surface one-to-one in Rust (package `ledger-rs` 0.1.0, edition 2021, binary name `ledger`). It appends entries, reads them back under role clearance, searches, and backfills ids and embeddings. Storage contract: → 2. Commands: → 3.

## 1.1 What ledger-rs is

A single Rust binary built from `src/main.rs` with a library split into `src/pyjson.rs` (Python-compatible JSON serialization and canonical ids) and `src/store.rs` (locked append, indexes, scanning, access control). It resolves the ledger directory from `$HOME` exactly like Python's `os.path.expanduser("~/ledger")`, which is what makes sandboxed differential testing against `ledger.py` possible.

## 1.2 What it is not

It is not a new ledger format and not a replacement authority yet. It writes the same files and indexes as the Python writer so the two implementations can be differentially tested against each other; see → 7.1.

## 1.3 Authority and cutover

`ledger.py` remains authoritative until cutover. Until then, ledger-rs is judged by parity: same append contract, same ids, same read verdicts. Any divergence is a ledger-rs bug by definition.

## 1.4 Layout

| Path | What it is |
|---|---|
| `~/workspace/ledger-rs/Cargo.toml` | Package `ledger-rs` 0.1.0; deps include serde, serde_json, sha2, fs2, rusqlite (bundled), chrono, libc |
| `~/workspace/ledger-rs/src/main.rs` | CLI and command surface (554 lines at authoring) |
| `~/workspace/ledger-rs/src/lib.rs` | Library root: `pub mod pyjson; pub mod store;` |
| `~/workspace/ledger-rs/src/pyjson.rs` | Python-compatible dumps and canonical id (214 lines) |
| `~/workspace/ledger-rs/src/store.rs` | Append, indexes, scan, access (343 lines) |
| `~/workspace/ledger-rs/tests/differential.rs` | Differential tests against the Python behaviour (369 lines) |
| `~/workspace/ledger-rs/tests/pyjson_vectors.rs` | Serialization vector tests (120 lines) |
| `~/workspace/ledger-rs/tests/vectors.json` | Shared test vectors |

## 1.5 The ledger it writes

The ledger directory holds append-only `ledger-NNNN.jsonl` files: one JSON entry per line, timestamped, attributed, never deleted. The estate rule behind the format is in → 6.1.

## 1.6 Where the truth lives

Precedence: `src/` over this manual, `ledger.py` over `src/` on any parity question (→ 1.3), and the differential tests in → 7.1 over recollection.

# 2 Storage contract

An append is a locked, indexed, fire-and-forget-mirrored write. Nothing in this section is optional.

## 2.1 Append

`append_locked` in `store.rs` appends one entry under a file lock (the `fs2` dependency), returning the file number, sequence, and size. The CLI prints `ok seq=<n> id=<first 16 chars> file=ledger-<NNNN>.jsonl size=<bytes>` on success and exits 1 with `ledger: append failed: <error>` on failure.

## 2.2 Canonical ids

An entry's id is the canonical id computed in `pyjson.rs` (`canonical_id`) over the Python-compatible canonical serialization (`py_dumps`, with float formatting matched to Python's repr in `py_float_repr`). Ids must match the Python writer byte-for-byte or differential tests fail; see → 7.2.

## 2.3 Indexes

Two SQLite indexes (via bundled rusqlite) sit beside the JSONL files: the id index (`index_id` records id, file name, and sequence after every append; an index failure exits 1) and the embedding index used by search and `embed-backfill`. Their paths resolve from the ledger directory in `store.rs`.

## 2.4 The live mirror

After a successful append the CLI fires the best-effort live mirror: a throttled spawn of `~/workspace/system/ledger-sync.py` (90 s throttle, state in `/tmp/ledger-sync-throttle`). All mirror errors are swallowed exactly as in Python; the push never breaks the local append.

# 3 Commands

The command surface is mirrored 1:1 from `ledger.py`, per the doc comment in `src/main.rs`.

## 3.1 Append an entry

`ledger '<json entry>'` appends the entry (→ 2.1). The entry is a single JSON object argument.

## 3.2 Read

`ledger read --as ROLE [--seq N] [--id HEX] [--grep STR] [--limit N]` reads entries visible to the role (→ 4). Roles are `owner`, `operator`, and `shareable`.

## 3.3 Search

`ledger search "query" --as ROLE [--top-k N]` searches entries visible to the role, ranked, using the embedding index in → 2.3.

## 3.4 Backfills

`ledger id-backfill` backfills canonical ids. `ledger embed-backfill [--limit N]` backfills embeddings. Both operate on the resolved ledger directory (→ 1.1).

## 3.5 Usage errors

Any other invocation prints the usage line naming all five command forms and exits nonzero. A scan failure prints `ledger: <error>` and exits 1 (`fatal_scan` in `main.rs`).

# 4 Access control

Reads and searches are role-gated. An entry nobody may see is not returned, not counted, and not leaked through search ranking.

## 4.1 Roles and clearance

`role_clearance` in `store.rs` maps a role name to a clearance level; an unknown role maps to no clearance. `access_level` reads an entry's access marker. `can_see(role, access)` is the single gate both read (→ 3.2) and search (→ 3.3) pass through.

## 4.2 Scanning

`scan_entries` walks the JSONL files in order and yields entries, surfacing a `ScanError` on malformed state rather than silently skipping. Callers treat a scan error as fatal (→ 3.5).

# 5 Serialization parity

Parity lives or dies in `pyjson.rs`: Rust must emit exactly the bytes Python would emit for the same value, or canonical ids diverge.

## 5.1 Python-compatible dumps

`py_dumps` serializes with Python's key ordering, separators, escaping (`escape_into`, with an ensure-ascii mode), and float representation (`py_float_repr`). serde_json is used with `preserve_order` and `float_roundtrip` features for the same reason.

## 5.2 Vectors

`tests/vectors.json` pins input-to-output serialization pairs. `tests/pyjson_vectors.rs` runs them; a vector failure is a parity failure, handled per → 1.3.

# 6 Doctrine

The ledger is the estate's shared brain: append-only, timestamped, attributed. ledger-rs inherits the doctrine; it does not renegotiate it.

## 6.1 Append-only

Entries are never edited or deleted in place. A correction is a new entry that supersedes the old one. The 10 GB guardrail and rotation procedure belong to the ledger doctrine around `ledger.py`, not to this binary.

## 6.2 Ternary record

Claims recorded in the ledger carry proven, disproven, or unknown standing. The binary enforces format and access; standing is the writer's responsibility.

# 7 Verification

Parity is proven by tests, not asserted by this manual.

## 7.1 Differential tests

`tests/differential.rs` runs ledger-rs against the Python behaviour on the same inputs, made possible by the `$HOME` resolution in → 1.1. Run with `cargo test` in `~/workspace/ledger-rs`.

## 7.2 What a failure means

A differential or vector failure means ledger-rs diverges from the authoritative Python writer (→ 1.3). The fix lands in ledger-rs; the Python behaviour does not move to match.

## 7.3 Troubleshooting

`ledger: append failed` means the locked append failed (lock contention or an unwritable ledger directory). `ledger: id index failed` means the append landed but indexing failed — the entry exists, the index does not; re-run `id-backfill` (→ 3.4) after fixing the cause. Usage output means the invocation matched none of the five forms in §3.

# 8 Changelog

## 8.1 1.0.0 — 2026-11-24

First manual. Authored from `Cargo.toml`, `src/main.rs`, `src/pyjson.rs`, `src/store.rs`, and the tests in → 1.4. Records the parity rule (→ 1.3) as the manual's central claim.
