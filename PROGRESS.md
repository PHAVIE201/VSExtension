# PROGRESS

Development log: decisions, measurements and review notes. Newest version first.

## v1.0.0 (in progress, branch `feature/v1.0.0`)

### Where to continue
| Task | Status |
|---|---|
| 1. Bare macros lose the next declaration | ✅ done |
| 2. Bug hunt | ⏳ next |
| 3. Features (trailing doc comments, member chains, `preferPaths`) | – |
| 4. Optimization (v0.2.0 vs v1.0.0) | – |
| 5. Hardening | – |
| 6. Final review, release docs, PR | – |

### Task 1: macros that break the parse
Root cause: tree-sitter sees the text before preprocessing. `FSP_HEADER` alone on a line is read as
the start of a declaration, so the `typedef enum { ... }` after it becomes an error node: its
constants vanish and a junk symbol `typedef` appears. The same mechanism lost much more:
`__IOM uint32_t CTRL;` indexed a field `uint32_t`, attribute macros between `struct` and the tag or
after a declarator, `#if` in the middle of a statement, macros used as statements without `;`.

Fix: a new pass, `server/src/dialect.rs`, between the lexer and the parser. It groups tokens into
statements and uses the grammar of C, not a list of names, to decide which identifiers can only be
macros (C never has two plain identifiers in front of a declared name, nor a plain identifier in
front of `typedef`). Those are blanked in place, so no position moves. A statement that is valid C is
left alone (GNU style return types, K&R, `TEST(...) {}`, multi-line declarations).

The pass also: keeps one branch of a conditional that splits a construct and remembers the function
names of the dropped branches; removes `extern "C" { }` wrappers; records function headers so that a
function whose body cannot be parsed is not lost; computes the split points of huge files.

Tests: `tests/dialect.rs` (27, of which 14 of the first 19 failed on v0.2.0), `tests/macros.rs`
(end to end, both red on v0.2.0), unit tests in `dialect.rs` (valid C unchanged, hostile input).

Measured with `scripts/accuracy.py` (an independent scanner, default settings) on a clone of
github.com/renesas/fsp kept outside this repository; "missing" = found by the scan, not by the index:

| | `ra/fsp/inc` v0.2.0 | v1.0.0 | `ra/fsp/src` v0.2.0 | v1.0.0 |
|---|---|---|---|---|
| enum constants | 256 | 0 | 0 | 0 |
| typedefs | 231 | 0 | 16 | 0 |
| struct/union/enum tags | 13 | 1 (a) | 3 | 3 (a) |
| fields | 136 | 29 (a) | 173,718 | 140 (a) |
| function definitions | 0 | 0 | 54 | 0 |
| prototypes | 0 | 0 | 22 | 6 (a) |
| macros | 0 | 0 | 0 | 0 |

(a) Checked by hand: errors of the scan, not of the index (`uint32_t : 5;` read as a field,
`BLE_PACKED_OPTION` read as a tag).

`jpeg_api_t` and `sce_key_injection_api_t` are found with default settings and with
`extraKeywords: ["FSP_HEADER", "FSP_FOOTER"]`; both settings now give identical numbers.
Also compared, symbol by symbol, with v0.2.0 on zlib, coreutils, lwIP, FreeRTOS, CMSIS 5, CppUTest,
GoogleTest and Lua (all outside this repository).

## v0.2.0

### Scope (Definition of Done)
| Item | Status |
|---|---|
| Unity macro navigation both ways, settings respected | ✅ `tests/unity.rs` |
| Hover preview: functions, macros, enums, fields | ✅ `tests/hover.rs`, `hover.rs` unit tests |
| Call hierarchy incoming / outgoing | ✅ `tests/calls.rs` |
| New icon (SVG + PNG), English-only UI and docs | ✅ `assets/`, `scripts/export-icon.mjs`, manifest check |
| Status bar quick pick | ✅ `cNavLite.menu` (status bar click) |
| Safety test, RAM within +20%, latency targets | ✅ see "Benchmarks" |
| CI green, VSIX built, PR opened | see "Release" |

### Baseline (v0.1.0, measured at the start of this work)
Test suite: 77 tests, all green. Benchmark (`scripts/bench.py`, generated repo of 5,000 files /
487 MB / 7.49 M symbols, 2 threads, VM with 4 vCPU):

| Metric | v0.1.0 |
|---|---|
| First index | 47.4 s (CPU 90.6 s) |
| Peak RSS while indexing | 325 MB |
| Idle RSS after first index | 282 MB |
| Idle RSS after cache load | 260 MB |
| RSS after 1,000 definitions | 302 MB |
| Definition p50 / p95 / max | 0.40 / 25.6 / 117 ms |
| Cache load | 1.0 s (190 MB file) |
| Idle CPU | 0.0 % |

The README of v0.1.0 reports 38.0 s for the first index; this VM is slower today (same binary,
same repository), so v0.2.0 is compared with the baseline measured here.

### Decisions
1. **Branch**: `feature/v0.2.0` as requested (the push was accepted).
2. **Macro-declared symbols** are a new symbol kind (`MacroDecl`). Each identifier argument of a
   listed macro (`definitionMacros`) or of a top-level `IDENT(a, b) { ... }` (heuristic) is
   indexed; the **last** argument is the "definition" (`TEST(Group, Name)` defines `Name`), the
   others are secondary (references to the group). Three syntax forms are recognised, as
   tree-sitter sees them: a call statement optionally followed by a block (C), a function
   definition with a parenthesized declarator (`TEST_SETUP(G) {}` in C), and a function without
   return type whose parameters are bare type names (C++). The macro name itself is then no longer
   indexed as a function, so F12 on `TEST` goes to its `#define`.
3. **Group ranking**: among macro-declared results, those whose macro shares most `_`-separated
   words with the macro at the cursor win: `RUN_TEST_GROUP(G)` → `TEST_GROUP(G)` and
   `TEST_GROUP_RUNNER(G)`, not `TEST_SETUP(G)`. Generic, no Unity-specific table.
4. **"Both ways"**: F12 on the name inside `TEST(G, N)` returns that location (VS Code then offers
   the references), and Find All References lists the `RUN_TEST_CASE` lines.
5. **Fallback** runs on the request worker thread (never blocks the main loop), only for code
   identifiers (not keywords, comments or strings: a first version also fired inside comments and
   pushed p95 up through bloom false positives), within 400 files / 40 ms. "Top level" = brace
   depth 0, which the lexer now reports with each identifier. Order: lines starting with a
   definition macro, other code, preprocessor lines.
6. **Call sites are symbols** (`Call` kind: name = callee, container = calling function, line/col of
   the call) stored in the existing symbol store. This reuses the cache, the per-name chains,
   compaction and file ownership, and costs 20 bytes per kept call site. Only plain identifier
   calls `f(...)` are recorded (calls through pointers or fields are not); at most 4 sites per
   (caller, callee) pair per function. Calls inside a macro-declared body belong to the declared
   name (a test calling `Can_Init` shows up as caller `InitSetsResetMode`). Call sites never appear
   in definitions, references, outline, workspace symbols or symbol counts.
7. **Call hierarchy** is answered from the index (open documents with an up-to-date analysis
   replace their index entries). Outgoing targets: best `Function` symbol (definition, same file,
   same folder, non-test folder); names without a function (macros, function-pointer variables,
   library code) are skipped.
8. **Hover** resolves on the main thread (same path as F12) and builds the snippet on the worker:
   open documents from memory, other files streamed from disk up to 24 lines past the symbol
   (≤ 1,500 lines kept before it, ≤ 2 MB), after the same symlink / inside-workspace / size checks
   as references. Snippets are cached (LRU, 64 entries) keyed by file, position, kind and file
   stamp (mtime + size, or document version). Snippet rules: functions until `{` or `;`, GNU-style
   return type line included; macros with continuation lines; enum constants as `NAME = value`
   (explicit, or computed when the sequence consists of literals / earlier constants, unknown after
   an `#if` inside the enum); `typedef struct { ... } T;` from its head; struct bodies cut at 8
   lines; doc comment = block or `//` lines directly above (≤ 6 lines). Non-UTF-8 bytes are shown
   as U+FFFD.
9. **Status bar**: `$(compass) C Nav: indexing 1234/5000` / `$(compass) C Nav: 5,000 files`; the
   server's status notification now carries the symbol count and the last index duration. The quick
   pick command is registered but not contributed, so the palette keeps exactly four commands.
10. **Icon**: original SVG (navy tile, white "C" as compass ring, amber needle and target dot),
    exported with headless Chromium (Playwright) by `scripts/export-icon.mjs`; the 256 px PNG is
    copied into the VSIX at packaging time.
11. **Benchmark generator**: new `--calls N` option (default 0: the default repository is
    byte-for-byte unchanged, verified). The default generated code has no function calls at all, so
    a call-heavy variant (`--calls 3`) is measured too, with both versions.
12. Cache format version 3 (new symbol kinds); older caches are discarded and rebuilt once.

### Benchmarks
Same VM, same generated repositories, both binaries built from this repository
(`scripts/bench.py`, 2 threads).

Default repository (5,000 files, 487 MB, no function calls in the generated code):

| Metric | v0.1.0 | v0.2.0 | Change |
|---|---|---|---|
| First index | 47.4 s (CPU 90.6 s) | 49.6 s (CPU 100.5 s) | +5 % (call-site walk) |
| Peak RSS | 325 MB | 324 MB | 0 |
| Idle RSS | 282 MB | 282 MB | 0 % (limit +20 % = 338 MB) |
| Idle RSS after cache load | 260 MB | 259 MB | 0 % |
| RSS after the query runs | 302 MB | 302 MB | 0 % |
| Definition p50 / p95 / max | 0.40 / 25.6 / 117 ms | 0.40 / 30.1 / 125 ms | p95 within run-to-run noise (v0.1.0 measured 25.6 and 29.7 ms) |
| Hover p50 / p95 / max (400 positions) | — | 0.48 / 33.1 / 117 ms | |
| Call hierarchy prepare+incoming+outgoing p50 / p95 | — | 0.30 / 9.1 ms | |
| Cache file / load | 190 MB / 1.0 s | 190 MB / 0.8 s | |
| Idle CPU | 0.0 % | 0.0 % | |

Call-heavy variant (`gen_fake_repo.py --calls 3`, ~1.1 M call sites kept):

| Metric | v0.1.0 | v0.2.0 | Change |
|---|---|---|---|
| First index | 48.9 s | 46.3 s | noise |
| Idle RSS | 280 MB | 306 MB | +9 % |
| Idle RSS after cache load | 258 MB | 283 MB | +10 % |
| Definition p95 | 24.3 ms | 30.4 ms | |
| Cache file | 189 MB | 209 MB | +10 % |

Latency investigation: the first v0.2.0 run showed p95 41.8 ms on the call-heavy repository. The
slow requests were Go to Definition on names without any definition (a comment word `reset`, and
`NULL_PTR`, which the generated repository uses everywhere but never defines): the fallback read
files until its budget ran out. Fixes: no fallback inside comments/strings, budget 20 ms / 200
files, and give up after 64 files without any top-level occurrence. Afterwards p95 is back to
the v0.1.0 level (per-query comparison: 29.9 ms vs 27.4 ms on the same queries).

Test suite: 99 tests (68 unit + 31 integration), all green; the safety test now also runs hover
and call hierarchy on every position it probes and still finds the workspace byte-for-byte
unchanged.

### Release
- PR: https://github.com/PHAVIE201/VSExtension/pull/3 (`feature/v0.2.0` → `main`). CI green on
  ubuntu-latest and windows-latest (fmt, clippy, tests, cargo audit, cargo deny, npm audit, VSIX
  packaging for linux-x64 and win32-x64).
- Tag: after the merge, `release.yml` sees version 0.2.0 without a `v0.2.0` tag and creates the
  tag and the GitHub Release with both VSIX. Manual alternative:
  `git tag -a v0.2.0 -m "C Nav Lite 0.2.0" origin/main && git push origin v0.2.0`.

## v0.1.0 (history)

Phases 0–10 completed: repository skeleton; minimal LSP server and client; tree-sitter symbol
extraction plus an independent `#define` lexer; parallel indexing with exclusions, `.gitignore`,
encodings and size limits; definition/declaration with local scopes, includes and field chains;
document/workspace symbols and bounded references; incremental updates and the disk cache; memory
and CPU tuning; safety tests, `cargo audit` / `cargo deny`, restart handling; release workflow,
README, CHANGELOG; three self-review rounds.

Main decisions:
1. `panic = "unwind"` (not `abort`) so that `catch_unwind` around each file and request keeps one
   bad file from killing the server.
2. A byte-offset-preserving "neutralization" pass before parsing: GHS/IAR/CC-RH keywords, IAR
   `@ addr`, `#pragma asm` blocks and AUTOSAR compiler abstraction macros (`FUNC`, `VAR`, `P2VAR`,
   ...) are rewritten in place to plain C. Setting `extraKeywords` for custom keywords.
3. Macros come from a separate lexer, so they are never lost when parsing fails.
4. Files over 2 MB are parsed in ~512 KB top-level chunks (bounded tree-sitter memory).
5. Definition results: only the best priority group, at most 50 (Peek).
6. References: a per-file bloom filter of identifiers, token scan on demand; locals are searched in
   their scope only.
7. Field chains: every field/variable/typedef/function stores its type name; nested anonymous
   structs get synthetic names (`st_rscan::C0CFG::BIT`); register macros carry a type hint.
8. Own binary cache format (magic, version, configuration fingerprint, 64-bit checksum).
9. Own URI ↔ path conversion (drive letters, UNC, percent-encoding), testable on Linux.
10. Symbol storage: one string arena, 20-byte symbols in fixed 64K chunks, per-name linked chains,
    no per-symbol file id (owner found by binary search over file ranges). 437 MB → 281 MB idle.
11. On Linux the client sets `MALLOC_MMAP_THRESHOLD_` / `MALLOC_TRIM_THRESHOLD_` (glibc otherwise
    keeps ~100 MB of indexing garbage).
12. MSRV 1.88; hashbrown 0.17 to avoid duplicate versions (`cargo deny`).
13. Releases: merging a new `version` into `main` makes `release.yml` build both VSIX, create the
    tag and the GitHub Release (the cloud environment cannot push tags).

Review rounds fixed: a shutdown race during cache load, deleted folders left in the index,
`../` includes, O(n²) columns on very long lines, client error handling, unbounded recursion on
absurdly nested structs (stack overflow), references following a file swapped for a symlink.
