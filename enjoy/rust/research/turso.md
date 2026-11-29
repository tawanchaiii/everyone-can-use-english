# Turso 0.8.4 as the DB layer for the Enjoy Rust port

Date: 2026-11-29. Scope: can `turso = "0.8.4"` open Enjoy's existing node-sqlite3/Sequelize files unchanged, and what does it cost.

Evidence labels: **measured** (I ran it), **source** (read in code or docs), **inferred** (reasoning, not run).

Primary sources used, all for the 0.8.4 tag:
- `COMPAT.md` and `docs/manual.md`, fetched from `https://raw.githubusercontent.com/tursodatabase/turso/v0.8.4/` (cited as COMPAT.md:N, manual.md:N).
- Crate sources unpacked by cargo from crates.io (cited as `turso-0.8.4/src/...`, `turso_core-0.8.4/...`). docs.rs renders these same files. I did not open docs.rs itself.
- A throwaway project at `/private/tmp/claude-501/-Users-champ-dev-github-everyone-can-use-english/7f99e25f-dee0-4294-b2dc-0e0aeda193c4/scratchpad/turso-research/proof` (outside the repo). All runs used copies of `~/Documents/EnjoyLibrary/local/enjoy_database_dev.sqlite`. The original was never opened by my code.

## 0. Build trap found first

`cargo build` with `rustc 1.100.0` (the current stable on this machine) fails inside `turso_core 0.8.4`:

```
error[E0308]: mismatched types
 --> turso_core-0.8.4/index_method/fts/directory.rs:345:36
 345 | buffer: DynVec::new_in(self.allocator.clone()),
     | expected `Global`, found `DynAllocator`
```

It builds and runs fine on `1.99.0` and `1.95` (measured, `cargo +1.99.0 build`). `turso_core/lib.rs:2-12` gates `allocator_api` behind `cfg(nightly)`. I did not find what turns that cfg on under 1.100 (inferred: a build-time toolchain probe misreads it). Action: pin `rust-toolchain.toml` to `1.99.0` until a turso release fixes it.

## 1. Can it open a node-sqlite3 file?

**Yes for reading and writing, but opening read-write silently converts the file from rollback-journal to WAL, one way.**

Facts about the existing file (measured with `sqlite3` 3.54.0 on a copy):
- `pragma journal_mode` = `delete`, `page_size` 4096, `encoding` UTF-8, `user_version` 0, `foreign_keys` 0.
- Header bytes 18-19 = `01 01` (legacy format).
- 33 tables, 12 unique indexes plus autoindexes, 0 triggers, 0 views, 0 `REFERENCES` clauses in any DDL.

What Turso did (measured):
- `Builder::new_local(path).build()` then `PRAGMA journal_mode` returned `wal`. After the run the header was `02 02` and a `work.sqlite-wal` file existed. `sqlite3` 3.54 still opened it, `integrity_check` = `ok`, row counts unchanged.
- The code that does this: `turso_core-0.8.4/database.rs:2069-2086` ("Convert Legacy to WAL mode", sets `read_version` and `write_version` to Wal). Docs say the same: manual.md:635 "Legacy SQLite databases are automatically converted to WAL mode when opened." COMPAT.md:1041-1042 says rollback-journal mode will not be supported.
- Read-only open does not convert: `Builder::new_local(p).read_only(true)` reported `delete` and left the header at `01 01` (measured; source `database.rs:2074-2078`, "Running in Legacy mode").
- WAL needs `-wal` and `-shm` sidecar files next to the db. Anything that copies, syncs, or backs up only the `.sqlite` file while the app runs will miss data.
- Turso reports `sqlite_version()` = 3.50.4 (COMPAT.md:4-6). The files were written by SQLite 3.54.0 (macOS system sqlite3 in my shell; Enjoy's bundled node sqlite3 version was not checked). The format is the same.

Rollback path: Electron's node-sqlite3 opens a WAL file fine, so going back to the Electron app does not break (inferred from SQLite WAL support plus my `sqlite3` CLI check). COMPAT.md:66-71 guarantees "go back to SQLite" and "access a database created with SQLite". COMPAT.md:72 says mixed SQLite and Turso in multi-process scenarios are unsupported, so never run Electron and the Rust app on the same file at once.

## 2. SQL inventory (from `enjoy/src/main`)

Database files:
- Main: `enjoy_database.sqlite` / `enjoy_database_dev.sqlite` (`settings.ts:58-65`), opened once by `new Sequelize({dialect:"sqlite", storage})` at `db/index.ts:119`. The learning module (`learning/storage.ts`, `learning/job-runner.ts`) and local-study (`db/local-study-repository.ts`) reuse the same Sequelize instance. **No second app database.**
- Read-only dictionaries opened directly with node `sqlite3`: `bilingual-store.ts:19` (`en-vi.sqlite`, `vi-en.sqlite`, `SELECT data FROM entries WHERE word = ?`, OPEN_READONLY) and `dict.ts:55` (`<name>/<name>.sqlite`, `SELECT definition FROM definitions WHERE id=(SELECT definition_id FROM words WHERE word=?)`). No dictionary file exists on this machine, so these were not run (inferred: a read-only open plus a scalar subquery is within what I measured).

Column types in the live DDL (measured): `UUID`, `VARCHAR(255)`, `TEXT`, `JSON`, `DATETIME`, `NUMBER`, `FLOAT`, `INTEGER`, `TINYINT(1)`. Under SQLite rules `UUID`, `JSON`, `DATETIME`, `NUMBER` and `TINYINT(1)` get NUMERIC/INTEGER affinity by name match, not a special type. Defaults include `DEFAULT '{}'`, `'[]'`, `DEFAULT NULL`, and a JSON literal `DEFAULT '{"level":"A2","illustrations":false}'`.

| Feature | Where Enjoy uses it |
|---|---|
| Primary keys, `NOT NULL`, `DEFAULT`, inline `UNIQUE` | every table; `md5 ... UNIQUE` on videos/audios |
| Unique indexes (composite) | `chat_members_chat_id_user_id`, 11 `uq_*` indexes in `1788701024340-create-learning-studio.js`, `1788876000000-create-local-study-data.js` |
| Foreign keys | none in DDL; `PRAGMA foreign_keys = false` issued at `db/index.ts:226`; associations are Sequelize-level only |
| ALTER TABLE | `ADD COLUMN` (several migrations, including `1788789600000-add-learning-map-brief.js:19-27` with NOT NULL DEFAULT), `RENAME COLUMN` and `changeColumn` in `1726781106038-modify-chat.js` (Sequelize emulates these with create-backup-table, copy, drop, rename), `DROP COLUMN` (down migration, line 65) |
| Transactions | `sequelize.transaction()` in about 15 call sites; managed transaction with SQLITE_BUSY retry loop at `db/local-study-repository.ts:36-47` |
| Savepoints | none written by hand; Sequelize does not emit them for these call sites |
| Triggers, views, FTS, collations | none |
| Upserts / RETURNING | no `ON CONFLICT` or `RETURNING` written by hand. Sequelize 6 on sqlite emits `RETURNING *` on `INSERT/UPDATE` (inferred from Sequelize behaviour, not re-read this session) |
| LIKE | `Op.like` with `%q%` in videos, audios, documents, chats, chat-agents, chat-messages handlers, and `local-study-repository.ts:211-213,405-408` |
| GROUP BY | `videos-handler.ts:38`, `audios-handler.ts:38` (`group:["Video.id"]` with LEFT OUTER JOIN), `notes-handler.ts:20-47`, `recordings-handler.ts:144-365` |
| Aggregates and functions | `COUNT`, `SUM`, `MAX` (`recordings-handler.ts:144-365`), `DATE(created_at)` aliased as `date` and grouped/ordered by alias (`:169-172`, `:218-222`) |
| Operators | `Op.in`, `Op.notIn`, `Op.between` on text-stored dates, `Op.lte` with a Date, `Op.not`, `Op.or`, `Op.and` |
| ORDER BY | `updatedAt DESC`, `date ASC`, multi-key (`job-runner.ts:69-70`) |
| Raw SQL | `VACUUM INTO $destination` (`migration-backup.ts:15`), plain `VACUUM` at startup (`db/index.ts:233`) and in `user-settings-handler.ts:35`, `cache-objects-handler.ts:56`; migration `SELECT ... JOIN ... LEFT JOIN` and `UPDATE ... bind $x` (`1788789600000...js:29-52`); `PRAGMA foreign_keys` |
| JSON | `JSON` columns hold text from `JSON.stringify`; the only SQL-level JSON use is none (parsing happens in JS, `parseJson` in the migration) |
| Migration bookkeeping | Umzug + `SequelizeMeta(name)` table, 21 rows present |

## 3. Support matrix in turso 0.8.4

| Feature | Status | Source and evidence |
|---|---|---|
| Open existing SQLite-format file | supported, converts to WAL | database.rs:2069-2086; measured |
| Rollback-journal modes (delete etc.) | missing, by design | COMPAT.md:1041-1051; manual.md:592 |
| Read-only open of rollback-journal file | supported, stays legacy | database.rs:2074; measured |
| Declared types UUID/JSON/DATETIME/NUMBER/TINYINT(1)/VARCHAR(255) | supported, affinity matches SQLite | COMPAT.md:878 "Affinity"; measured on 3 rows against `sqlite3` CLI, outputs identical (section 6) |
| `LIKE` | supported; ASCII case-insensitive like SQLite (`'abc' LIKE 'A%'` = 1, `'É' LIKE 'é'` = 0, same as sqlite3) | COMPAT.md:139; measured |
| `GROUP BY`, `HAVING`, `ORDER BY`, `LIMIT`, all JOIN kinds | supported | COMPAT.md:139-150; measured with the Sequelize-shaped query (LEFT OUTER JOIN + GROUP BY Video.id + backticked aliases `AS "transcription.id"`) |
| `COUNT/SUM/MAX`, `DATE()`, `datetime()`, `strftime()` | supported; `DATE()` parses Sequelize's `2026-11-29 13:12:10.021 +00:00` correctly | COMPAT.md:464-469; measured |
| `BETWEEN`, `IN`, `NOT IN`, `IS NULL` | supported | COMPAT.md:331-336; measured |
| JSON functions (`json_extract`, `json_set`, `->`, `->>`, `json_valid`) | supported | COMPAT.md:503-524; measured |
| Unique index, composite unique index, `CREATE/DROP INDEX` | supported | COMPAT.md:111,121; measured |
| Foreign keys | supported (`PRAGMA foreign_keys` works); no FKs exist in the data | COMPAT.md:241; measured `PRAGMA foreign_keys = false` OK |
| `ALTER TABLE ADD/DROP/RENAME COLUMN`, `RENAME TO` | supported, but rewrites the stored DDL text (section 6) | COMPAT.md:107; measured |
| Table rebuild (create new, `INSERT SELECT`, `DROP`, `RENAME TO`) | supported | measured on a copy, row count 9 preserved, `integrity_check` ok |
| Transactions `BEGIN/COMMIT/ROLLBACK`, `BEGIN IMMEDIATE` | supported | COMPAT.md:110; manual.md:166-176; measured INSERT+UPDATE+DELETE in one tx on the copy |
| Savepoints (`SAVEPOINT`, `RELEASE`, `ROLLBACK TO`) | supported, with a busy-while-writing restriction | COMPAT.md:136, 170-175; measured SAVEPOINT/RELEASE. manual.md:100-102 still lists "No savepoints, triggers, views, vacuum" and contradicts COMPAT.md; COMPAT.md matches what I measured |
| Triggers, views | supported (not needed by Enjoy); `INSTEAD OF` triggers and `CREATE VIEW IF NOT EXISTS` partial/missing | COMPAT.md:116-117,156-157 |
| Upsert `ON CONFLICT DO UPDATE` | supported | COMPAT.md:129; measured |
| `RETURNING` | supported | COMPAT.md:134; measured `DELETE ... RETURNING id` |
| Plain `VACUUM` | partial: errors unless `Builder::experimental_vacuum(true)` | COMPAT.md:151; measured `Parse error: VACUUM is an experimental feature`; with the flag it returned Ok and `integrity_check` stayed ok |
| `VACUUM INTO 'file'` | supported | COMPAT.md:151; measured (output file opened by sqlite3, integrity ok, WAL header) |
| FTS | different engine (Tantivy, Turso syntax); SQLite FTS3/4/5 missing | COMPAT.md:1150-1161. Enjoy uses none |
| Collations | partial: only built-ins (NOCASE works); custom collations missing; unknown names silently ignored | COMPAT.md:324; measured `'x'='X' COLLATE NOCASE` = 1 |
| `WITH RECURSIVE` | missing | COMPAT.md:152 (not used by Enjoy) |
| `WITHOUT ROWID` | experimental, insert-only | COMPAT.md:155 (not used by Enjoy) |
| Window functions | partial | COMPAT.md:153 (not used by Enjoy) |
| Text must be valid UTF-8 | difference: invalid bytes become U+FFFD | COMPAT.md:82-98 |
| `PRAGMA table_info` declared type | partial: reports `VARCHAR`, SQLite reports `VARCHAR(255)` | measured (section 6) |

## 4. Proof run

Project: `proof/` with `turso = "=0.8.4"`, `tokio = "1"`, `cargo +1.99.0 run -- ../work.sqlite`. Full stdout is in `run1.txt` in the same scratchpad directory. Key lines, exact:

(a) `SELECT type, name FROM sqlite_master WHERE type='table' ORDER BY name` returned 33 rows (`SequelizeMeta`, `asset_slots`, `audios`, ...).

(b) One SELECT per table (first row):
- `videos`: 1 row, `8054dd7d-e4fc-52a6-876d-dd50f89c87ad | NULL | 885cbbb1... | enjoy://library/videos/... | "Opus Just Lost To ..." | NULL | {"extname":".webm",...} | int(0) | int(0) | NULL | NULL | NULL | text("2026-11-29 13:12:10.021 +00:00") | ...`
- `audios`: 0 rows. `segments`: 0 rows (tables exist, empty in this file).
- `recordings`: 1 row, `duration` = `int(10936)`.
- `transcriptions`: 1 row, `state` = `finished`, `result` = JSON text starting `{"timeline":[...`.
- `user_settings`: 9 rows, first row key `profile`.

(c) Transaction on the copy:
```
BEGIN                  OK affected=0
INSERT user_settings   OK affected=1
UPDATE user_settings   OK affected=1
SELECT in tx           text("11111111-...") | text("zz_test") | text("changed")
DELETE user_settings   OK affected=1
COMMIT                 OK affected=0
count(*) user_settings int(9)      (unchanged from before)
```

Extra statements, same run: `ON CONFLICT(id) DO UPDATE` OK; `DELETE ... RETURNING id` returned the id; `ADD COLUMN`, `DROP COLUMN`, `RENAME COLUMN` both ways, `CREATE/DROP UNIQUE INDEX`, `SAVEPOINT`/`RELEASE` all OK; `VACUUM INTO` OK. Errors:
- `VACUUM` -> `Parse error: VACUUM is an experimental feature. Enable with --experimental-vacuum flag`
- `BEGIN CONCURRENT` -> `Transaction error: Concurrent transaction mode is only supported when MVCC is enabled`

Sequelize-shaped queries (`t2 sequelize`): LEFT OUTER JOIN + GROUP BY + LIKE + ORDER BY + LIMIT, `count/SUM` with BETWEEN, `DATE(...) AS date ... GROUP BY date ORDER BY date`, `MAX/COUNT ... GROUP BY`, `SequelizeMeta` listing, `pragma_table_info`: all returned correct rows. Constraint errors map to a typed error: `Constraint("UNIQUE constraint failed: user_settings.id")`, `Constraint("NOT NULL constraint failed: user_settings.updated_at")`.

After all runs, `sqlite3` 3.54 read the converted copy: `pragma integrity_check` = `ok`, `select count(*) from user_settings` = 9.

## 5. Concurrency and async

API (source `turso-0.8.4/src/lib.rs`, `connection.rs`):
- Async functions throughout: `Builder::build().await` (lib.rs:329), `Connection::query/execute/execute_batch/prepare` (connection.rs:124-367), `Rows::next().await`, `Transaction::commit().await`.
- Not tied to tokio. `tokio` is an optional dependency pulled only by the `sync` feature (Cargo.toml features, `sync = ["dep:tokio", ...]`); `build()` waits on IO with the crate's own `wait_async`. It ran under `#[tokio::main]` in my tests. Default features are `mimalloc` and `fts` (turn `mimalloc` off if Tauri should keep its own allocator; inferred, not tested).
- `Database` is `Clone` (an `Arc`), `connect()` is synchronous and returns an independent `Connection`. `Connection`, `Statement` assert `Send + Sync` (`lib.rs:70-78`, `assert_send_sync!`).

Concurrency model:
- Default is WAL: many readers, one writer at a time; a second writer gets `SQLITE_BUSY` (manual.md:174-176). There is no busy handler unless set: `Connection::busy_timeout(Duration)` (connection.rs:501).
- MVCC (`PRAGMA journal_mode = mvcc`, `BEGIN CONCURRENT`, snapshot isolation, row-level conflict -> `SQLITE_BUSY`) exists (manual.md:166-170, 583-592) but is labelled "not production ready so do not use it for critical data right now" (manual.md:590). MVCC logs live in a separate logical-log file and "if a database is written using MVCC and then opened again without MVCC, the changes are not visible unless first checkpointed" (manual.md:116). Do not use it on the user's real data.
- Same-connection restriction: only one active write statement per connection; a second returns BUSY (COMPAT.md:161-176). One tokio task = one connection avoids this.
- Multi-process access is not supported (manual.md:100 "No multi-process access"; experimental `.tshm` sidecar flag at manual.md:156 "not production ready").

Measured, 50 autocommit INSERTs per writer, one connection per tokio task, default multi-thread runtime, fresh file:

| writers | busy_timeout | ok | busy errors | elapsed |
|---|---|---|---|---|
| 1 | none | 50 | 0 | 9 ms |
| 8 | none | 29 | 371 | 7 ms |
| 8 | 5000 ms | 400 | 0 | 106 ms |
| 32 | 5000 ms | 1600 | 0 | 641 ms |

Explicit lock demo: c1 `BEGIN` + INSERT; c2 INSERT returned `Err("database is locked")` immediately; c2 SELECT count(*) during c1's tx returned `int(0)` (reader not blocked, sees snapshot); after c1 `COMMIT`, c2 INSERT succeeded.

Mapping to Enjoy: the main process currently funnels all handlers through one Sequelize connection (sqlite3 serialises them). In Rust, either keep one write connection behind a `tokio::sync::Mutex` or give each task a connection and set `busy_timeout` (5 s worked). Keep the existing retry-on-BUSY loop (`local-study-repository.ts:36-47`) for write transactions: a `BEGIN` deferred transaction that read and then fails to upgrade cannot auto-restart (manual.md:176).

## 6. Traps (silent data changes)

Checked by running identical statements through turso and `sqlite3` 3.54 on a table with Enjoy's declared types (`proof/src/bin/t2.rs affinity` vs `aff_sqlite.txt`). Output matched row for row, so these are parity items, not differences:
- `UUID` column given `'123'` stores `integer 123`; given `'0x10'` stays text. `NUMBER` given `'12.0'` stores integer 12. `INTEGER` given `'7.0'` stores 7, given `'abc'` stays text. `FLOAT` given `'3'` stores real 3. `VARCHAR(255)` given `5` stores text `'5'`. Same in both engines. Risk is in Enjoy's own data: an id that looks numeric silently becomes an integer in either engine.
- `DATETIME` values are **text** `YYYY-MM-DD HH:MM:SS.SSS +00:00` (Sequelize format; measured `typeof(created_at)` = text). Comparison and `BETWEEN` are string comparison. The Rust app must write exactly this format or range queries and `DATE()` grouping break. A numeric value (`1700000000000`) in a DATETIME column is stored as integer in both engines.
- Booleans are `TINYINT(1)` integers 0/1. The `turso::Value` enum has only `Null/Integer/Real/Text/Blob` (`value.rs:8-11`), so convert bool at the boundary.
- `JSON` columns are plain text with NUMERIC affinity; `json_valid` and `json_extract` work on them. Sequelize writes `JSON.stringify` output, so Rust must keep serialising compactly. Numeric-looking JSON like `123` would become an integer.
- `recordings.target_id` can hold the nil UUID `00000000-0000-0000-0000-000000000000` (text) in the dev file; leave as is.

Real differences from sqlite3 + Sequelize:
1. **WAL conversion** on first read-write open (section 1), including the new `-wal`/`-shm` files.
2. **Stored DDL is rewritten by ALTER**: after `DROP COLUMN` then `RENAME COLUMN`, `sqlite_master.sql` for `user_settings` changed from ``CREATE TABLE `user_settings` (`id` UUID NOT NULL PRIMARY KEY, `key` VARCHAR(255) ...`` to `CREATE TABLE user_settings (id UUID NOT NULL PRIMARY KEY, "key" VARCHAR (255) NOT NULL, ...)` (measured). Types survive, so affinity does not change, but any code that parses `sqlite_master.sql` text (Sequelize's `describeTable`, schema diffing) sees different text.
3. **`PRAGMA table_info` loses the length**: SQLite returns `VARCHAR(255)`, Turso returned `VARCHAR` (measured on an untouched copy of the dev file: `videos.name` is `VARCHAR` in Turso, `VARCHAR(255)` in `sqlite3`). Matters only if the Rust code compares declared types.
4. **Affected-row counts for DDL are wrong**: `DROP TABLE` returned 2, `ALTER ... DROP COLUMN` returned 9 (measured; `execute()` returns `n_change`, not reset for DDL). Do not use the return value of DDL.
5. **Startup `VACUUM`** (`db/index.ts:233`) needs `experimental_vacuum(true)`; the in-place path is flagged experimental (COMPAT.md:151). Suggest dropping it or running only `VACUUM INTO` backups.
6. **Result row order**: Turso does not promise the same order for queries without `ORDER BY` (manual.md:96, issue #2964). Enjoy's `GROUP BY` queries should add explicit `ORDER BY`.
7. **UTF-8 only; invalid bytes become U+FFFD** on read or string ops (COMPAT.md:82-98). Enjoy data is JSON/text from JS strings, so low risk (inferred).
8. `sqlite_version()` is 3.50.4 while files were made by newer SQLite. Query features added after 3.50.4 do not exist in Turso (none used).
9. COMPAT.md:76 treats deviations as bugs, and the repo is young (0.8.x). Pin the version `=0.8.4` and keep a copy-then-open test in CI.

## Not verified

- No dictionary `.sqlite` files exist locally; those two read-only paths were not run.
- Sequelize's own emitted SQL for `INSERT ... RETURNING *` and for `changeColumn` was not captured; I ran hand-written equivalents.
- Production `enjoy_database.sqlite` on this machine is 0 bytes; only the dev file was tested.
- Did not test the Rust code and live node-sqlite3 Electron holding the same file open at once (documented as unsupported, COMPAT.md:72).
- Crash recovery of a WAL file written by Turso and then opened by node-sqlite3 was not exercised.

## Verdict

**Usable with listed workarounds.** Turso 0.8.4 opens the existing Enjoy files, reads and writes every table I tried, and supports every SQL feature Enjoy's schema and queries use (LIKE, GROUP BY, aggregates, `DATE()`, unique indexes, transactions, savepoints, upserts, RETURNING, ALTER ADD/RENAME/DROP, `VACUUM INTO`). Workarounds:

1. Pin `rust-toolchain.toml` to 1.99.0 (1.100.0 does not compile `turso_core 0.8.4`).
2. Accept one-way conversion to WAL, ship and back up the `-wal`/`-shm` files with the db, and run the Rust and Electron apps only one at a time. Take a `VACUUM INTO` backup (works) before the first Rust open, as `migration-backup.ts` already does for migrations.
3. Set `busy_timeout` (5 s) on every connection, one connection per task, keep a BUSY retry for write transactions. Do not enable MVCC.
4. Write dates as `YYYY-MM-DD HH:MM:SS.SSS +00:00` text, booleans as 0/1, JSON as compact text, and keep id text unchanged, to match what the existing rows contain.
5. Replace startup `VACUUM` with nothing or `experimental_vacuum(true)`; add `ORDER BY` wherever `GROUP BY` output order matters.
6. Reimplement the Sequelize migrations in Rust by hand (Umzug + `SequelizeMeta`): keep the `SequelizeMeta` table so existing files are seen as migrated; do not rely on `PRAGMA table_info` declared lengths or on `sqlite_master.sql` text.
