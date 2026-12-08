# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

`dbcli` is a single-binary Rust CLI (crate `dbcli`, edition 2021, Rust 1.85+) that lets AI agents query MySQL, PostgreSQL, Redis, and SQLite through one parameter set and a stable JSON contract. It is not an MCP server: every invocation is a short-lived process; there is no interactive shell, connection pooling, or streaming.

This repository is the Rust port of `db-cli-go` and is intended to have the same behavior and public contract.

Two behaviors define the project:

- **SQL is read-only by default.** Only DQL runs unless `--allow-ops` explicitly enables other operation classes.
- **Redis is not classified.** All non-empty Redis commands are allowed; `--allow-ops` is ignored for Redis.

## Commands

```bash
cargo build --release               # build (target/release/dbcli or dbcli.exe)
cargo test                          # full test suite
cargo test config::tests            # single module
cargo test allow_ops_categories     # single test by name
cargo fmt --all -- --check          # format check
cargo clippy --all-targets -- -D warnings
make build / make test / make lint  # Makefile wrappers
make check                          # lint + test
```

The SQLite driver uses `rusqlite` with the `bundled` feature, so a local C compiler is required. No external database is needed for `cargo test`; SQLite tests use `tempfile::TempDir` and driver tests cover pure helpers.

## Request flow

`main.rs` only collects `std::env::args()`, sets an empty panic hook, calls `cmd::root::run(&args)`, and exits with its return code.

`src/cmd/root.rs`:

1. `run` locks stdin/stdout and detects whether stdout is a TTY, then calls `run_with`.
2. `run_with` writes into an in-memory buffer through `execute_with_recovery`; `catch_unwind` converts panics into a single `INTERNAL` JSON error.
3. `execute` parses flags with clap. Port defaults are **not** clap defaults: `config::normalize` fills them after `--type` is known.
4. `--help` / `--schema` short-circuit before required-argument validation.
5. Resolve password: `--pwd` > `DBCLI_PWD` > `--pwd-file` > `--pwd -` (stdin).
6. `config::normalize` produces `Config` (type aliases, port/user defaults, `--allow-ops` parsing, `read_only`).
7. `guard::check_with_ops(cfg.db_type, cfg.query, cfg.allow_ops)` runs **before connecting**.
8. `driver::create` → `open_guarded` (Ping + session hardening) → `exec_guarded` → `output::write_success` / `output::write_failure`.
9. Exit codes: `0` success (including truncation/help/schema), `1` business error, `2` `INVALID_ARGS`.

## Two-layer read-only model (critical)

Layer 1 — `src/guard.rs`:

- First-keyword classification into `dql/dml/ddl/dcl/tcl/utility`; `all` expands to everything and permits unrecognized statements.
- Default only DQL passes; disallowed SQL is rejected before any connection and returned as `QUERY_DENIED` with `error.manual_sql`.
- `WITH`/`EXPLAIN` bodies are scanned for write keywords (EXPLAIN option words like `ANALYZE`/`BUFFERS` are skipped first). Multi-statement SQL and `SELECT ... INTO OUTFILE/DUMPFILE` are always rejected; locking reads require `dml`.
- Redis only checks that the command is non-empty.

Layer 2 — drivers:

- When `cfg.read_only` is true: MySQL `SET SESSION TRANSACTION READ ONLY`, PostgreSQL `SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY`, SQLite opens `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`.
- `config::normalize` sets `read_only=false` if any non-`dql` SQL class is allowed; it is always false for Redis.
- SQLite also refuses to auto-create a missing file in read-only mode.
- The `--read-only` flag is accepted for compatibility but has no effect; write access is controlled solely by `--allow-ops`.

When adding or recategorizing a statement, keep these in sync: `sql_category` in `src/guard.rs`, `ALLOW_OPS` in `src/config.rs`, the `read_only` computation in `src/config.rs`, `--allow-ops` docs in `src/cmd/help.rs`, README, and tests. The guard is best-effort keyword matching; do not remove the session-level layer.

## Output and contract

- JSON shapes live in `src/output/mod.rs`; the error envelope and codes live in `src/error.rs`; error classification lives in `src/driver/mod.rs`.
- `columns`/`rows` are always arrays (empty when a statement returns no result). Redis uses a different shape (`result`), and `HGETALL` becomes an object.
- `src/cmd/help.rs` builds `--help` and `--schema`; `args_doc()` is shared by both. `--help` emits text on a TTY and JSON when piped (overridable with `--format json|text`). Version lives in that file.
- Field names, error codes, `manual_sql`, and exit codes are the public API: change them only with matching help/schema/README/test updates.

## Driver notes

- MySQL/PostgreSQL/SQLite share `ResultSet`, JSON value conversion, and `classify_message` / `classify_io`. Each driver maps vendor errors to CLI error codes.
- `exec` uses query semantics for every statement, including DML/DDL (DDL returns empty `columns`/`rows`).
- Session hardening is applied only while `read_only` is true, except timeouts/row limits which are always set.
- SQLite uses a `progress_handler` to enforce `--timeout`; it is cleared after each statement.
- Redis uses the `redis` crate; arrays are capped by `--max-rows` before JSON conversion. `split_command` supports single/double quotes and backslash escapes.
- Connections are held in `Option<...>` and explicitly dropped in `close()`; RAII also closes them if a panic unwinds.

## Testing conventions

- `src/cmd/root.rs` tests drive `run_with` with memory buffers; SQLite fixtures are seeded by opening `SQLiteDriver` directly with `read_only=false`, because the CLI path is read-only by default.
- Guard tests are table-driven and assert both allowed and denied queries per class.
- Avoid adding tests that require a live MySQL/PostgreSQL/Redis instance to the default `cargo test` run.

## Style

- Comments and user-facing messages are in Chinese; use standard Rust doc comments (`///`, `//!`).
- Keep `--help` text, JSON help/schema, README, and actual behavior consistent.
- Binaries, `target/`, `*.db`, and coverage artifacts are gitignored.
