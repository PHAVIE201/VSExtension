# PROGRESS

Development log: decisions, measurements and review notes. Newest version first.

## v1.0.0 (in progress, branch `feature/v1.0.0`)

### Where to continue
| Task | Status |
|---|---|
| 1. Bare macros lose the next declaration | ✅ done |
| 2. Bug hunt | ✅ done |
| 3. Features (trailing doc comments, member chains, `preferPaths`) | ✅ done |
| 4. Optimization (v0.2.0 vs v1.0.0) | ✅ done |
| 5. Hardening | ✅ done |
| 6. Final review, release docs | ✅ done |
| Release: PR to `main` (merge and tag: by the owner) | see "Release" below |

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

### Rule Zero: the user's repository is never changed
**a) Every write, process start and VS Code API that changes something** (printed by
`python3 scripts/check_rule_zero.py --list`; everything else in `server/src` and `client/src` only
reads):

| Where | Call | Why it is allowed |
|---|---|---|
| `server/src/storage.rs` | `fs::create_dir_all` | creates `storageUri`, after the check that it is outside every workspace folder |
| | `File::create_new` | the temporary cache file `c-nav-lite.index.<pid>.tmp` in `storageUri` |
| | `fs::rename` | temporary file → `c-nav-lite.index` in `storageUri` |
| | `fs::remove_file` | these two file names in `storageUri` only |
| `client/src/storage.ts` | `fs.unlinkSync` | Clear Cache while no server runs: `c-nav-lite.index` in `storageUri` only |
| `client/src/extension.ts` | `spawn(bin, ["--stdio"], { shell: false })` | the extension's own server, the only process |

VS Code write APIs used (`applyEdit`, `WorkspaceEdit`, `workspace.fs`, `TextEditor.edit`, `save`,
`WorkspaceConfiguration.update`, `onWill...`, edit providers): **none**. The language client library
would apply edits a server asks for; the server never does, and the client answers such a request
with "not applied" (`refuseEdits`).

**b)** `storage.rs` compares real paths (links resolved) before anything is created and before every
write, refuses a folder inside a workspace folder and a workspace folder that cannot be resolved, and
is checked again when workspace folders change. Tests: 7 unit tests in `storage.rs`,
`tests/safety.rs` (`storage_inside_workspace_is_refused`), 3 in `client/test/storage.test.mjs`.

**c)** `scripts/check_rule_zero.py` runs in CI on both systems. File system calls are checked against
a list of allowed ones, so an unknown call fails, too; new dependencies fail until they are added to
the list. `--self-test` proves that 46 kinds of violations are found.

**d)** `client/test/e2e` starts a real VS Code (Linux: stable and 1.82.0; Windows: stable) with the
packaged extension on a throw-away workspace with `.git`, `.vscode`, hidden, ignored, read-only and
temporary files. It uses every feature on every identifier, edits without saving, all commands, all
settings, crashes the server four times, rebuilds, then compares paths, SHA-256, sizes, modes,
owners, link counts, file ids, mtime, **ctime** (changes with any write, rename, chmod or `touch`)
and, on Windows, attributes. `tests/safety.rs` does the same for the server alone.

**e)** `tests/updates.rs` (`files_can_be_changed_renamed_and_deleted_while_indexing`) and the
`updates` suite of the end-to-end tests, both on Windows and Linux.

Removed because of Rule Zero: the client of v0.2.0 made the server binary executable (`chmod`) if an
installer had dropped the bit. That is a write outside `storageUri`; now the log says what to do.

What an extension cannot prevent: the operating system may record when a file or folder was last *read*
(access time; on Linux by default at most once a day, on Windows usually switched off), as for every
program that opens it: the compiler, git, VS Code itself. It is not compared by the tests. No other
time stamp changes.

### Task 2: bug table
"Red" = the test was run against v0.2.0 and failed there.

| # | Symptom | Cause | Fix | Test (red on v0.2.0 unless noted) |
|---|---|---|---|---|
| 1 | F12 on `FSP_SUCCESS` finds nothing; junk symbol `typedef` | bare macro in front of a declaration breaks the parse | `dialect.rs` | `macros.rs`, `dialect.rs` |
| 2 | Register fields indexed as `uint32_t` | `__IOM uint32_t CTRL;`: qualifier macro read as the type | `dialect.rs` | `dialect.rs` |
| 3 | Functions lost around `#if` in a header, body or argument list | both branches reach the parser and the braces do not match | keep one branch, remember the other names | `dialect.rs` |
| 4 | `lua_State *(lua_newthread)(...)`, `API type_t (name)(...)`, `f OF((args))` not found or read as variables | ambiguous without knowing the types | parentheses dropped before parsing | `dialect.rs` |
| 5 | C++ headers named `.h`: methods and classes missing, junk `public` | always parsed as C | C++ if the file uses it outside `#ifdef __cplusplus` | `cpp_headers_named_h`, `lexer.rs` |
| 6 | F12, hover, references dead on names the parser never sees (removed macros) | they were blanked before the lookup | fall back to the raw text | `macros.rs` |
| 7 | `#define /* c */ X`, `#define \` + newline, parameter lists over several lines: macro missing or without type | directive ended at the first line | `lexer.rs` | `defines_in_every_notation` |
| 8 | C++ raw strings and strings continued with `\` + CRLF: rest of the file misread | not known to the lexer | `lexer.rs` | `literals_that_span_lines` |
| 9 | `int x @ REG_ADDR;` (IAR): `REG_ADDR` missing from references | blanked before it was reported | `lexer.rs` | `placement_addresses_are_identifiers` |
| 10 | UTF-8 files with BOM: column off by one in line 1; UTF-16 files not indexed | bytes read as they are | decode by BOM | `byte_order_marks` |
| 11 | K&R parameters, C++ default arguments, range-for, catch, conditions, lambdas, variables under `case`: jump to a global of another file | not known as scopes | `find_local` | `scopes.rs` |
| 12 | A local `extern int x;` or prototype hides the definition | treated like a local variable | used only if nothing else is found | `scopes.rs` |
| 13 | Parameter of a function-like macro: jump to an unrelated global | directives had no scope | `macro_param` | `scopes.rs` |
| 14 | Enum constants, types and fields declared inside a function not found | bodies searched for calls only | index them (not in the outline) | `scopes.rs` |
| 15 | `obj.method()` prefers fields of other types; `R_CAN(n)->CFG` offers every `CFG` | methods and macros with arguments not resolved | `resolve.rs` | `scopes.rs` |
| 16 | Wrong lines when another open file has unsaved changes (definition, hover, symbols, calls, references) | index used although the text differs | live text of every changed document | `editing.rs` |
| 17 | References miss new uses in unsaved files | skipped by the bloom filter of the saved file | open documents are always searched | `editing.rs` |
| 18 | Old hover text after closing and reopening a file | cache key was the document version, which starts over | own counter | `editing.rs` |
| 19 | Half a file indexed after Rebuild or a settings change during indexing | an aborted parse was stored as complete | aborted results are dropped | `updates.rs` |
| 20 | Symbols of a file disappear while a compiler or git holds it | a failed read counted as "deleted" | keep the old entry, retry 5 times | `updates.rs` |
| 21 | Adding and removing workspace folders quickly: one change lost | the new list was built from the indexer's old one | the server keeps the list | `updates.rs` |
| 22 | A folder copied, moved or renamed is not indexed | only events of single files were handled | folders are walked; client watches creations | `updates.rs`, e2e |
| 23 | Changed `.gitignore` has no effect until a rebuild | rules read once | full comparison when an ignore file changes | `updates.rs`, e2e |
| 24 | No update at all while a long build writes files | every event restarted the 300 ms wait, in the server and in the client library; the library can also drop events while sending | at most 2 s; own collection of events in `watch.ts` | `updates.rs` |
| 25 | Files changed in the first seconds after a window opened stay old | VS Code starts watching after the extension started | folders compared again 10 s later | e2e |
| 26 | `.gitignore` that is a link was followed; `.git` file could point outside | library behaviour | own reader, never through links | `scan.rs` (not run on v0.2.0) |
| 27 | `C:\Repo` and `c:\repo` treated as different folders | string comparison | compare normalized paths | `scan.rs`, Windows part in CI (not run on v0.2.0) |
| 28 | `*.C`, `*.H` changes not noticed | watcher patterns are case-sensitive | `[cC]` patterns | e2e |
| 29 | Status bar stays at "indexing" after an internal error; no index if a thread cannot start | not handled | status reset, fallback to one thread | review only |
| 30 | A reference search cannot be cancelled and blocks hover; an error in it leaves the request unanswered | one worker without cancellation | two workers, one answer per request in every case | `server.rs` unit tests |
| 31 | One invalid setting resets all settings | the whole object was rejected | read value by value | `config.rs` |
| 32 | Two servers or none after quick settings changes | start and stop could overlap | queue | e2e (passed or failed by chance on v0.2.0) |
| 33 | Rebuild Index does nothing after repeated crashes | the dead client was kept | starts a new server | e2e |
| 34 | Server binary that cannot be started: uncaught exception in the extension host | no `error` listener | reported in the log and status bar | review only |
| 35 | The storage folder was created before it was checked | order | `storage.rs` | `storage.rs` |
| 36 | Hover shows the trailing comment of the previous member as documentation | every comment above counted | `hover.rs` | `trailing_doc_comments` |
| 37 | `(p + 1)->x`, `(c ? a : b)->x`, `fp()->x`, `MACRO(n).x` offer every `x` | only simple expressions had a type | `resolve.rs`, member chains in macro bodies (`lexer.rs`) | `members.rs` |
| 38 | Macros that select a member of their argument (`#define G(L) (L->l_g)`): member of a wrong type | the parameter was looked up as a global name | the argument decides (`call_types`) | `styles.rs` |
| 39 | `.field = x` in initializers goes to fields of other types | type of the initialized object not used | `designator_containers` | `designated_initializers` |
| 40 | Locals used inside `LIST_FOREACH(x) { }` or `CASE(OP) { }` not found | the block looks like a nested function and ended the scope search | `find_local_at` | `styles.rs` |
| 41 | `typedef unsigned char uint8_t;`, `size_t`, `bool`: never found | the grammar reads these names as built-in types | `extract.rs`, `dialect.rs` | `styles.rs` |
| 42 | A macro, type or enum constant private to another `.c` file wins over the header | ranked by folder only | names of other source files after headers | `styles.rs` |
| 43 | Members declared by a macro (`IP_PCB;` in a struct): jump to a field of the same name in another struct | the index has no such member, everything else was offered | search the `#define` bodies near the type; members of other types are no answer in C | `styles.rs`, `members_in_macro_bodies` |
| 44 | Only one alternative of an `#if` typedef considered for its members | best include tier only | best of each type | `styles.rs` |
| 45 | `f(T *conn LOCK_PARAM)`: `conn` unknown, `LOCK_PARAM` taken for the parameter; the same in arguments | macro after the last name | `dialect.rs` | `styles.rs` |
| 46 | `struct item * LIST_VOLATILE next;`: field `next` missing | qualifier macro after `*` | `dialect.rs` | `styles.rs` |
| 47 | `static TASK_FUNCTION(task, arg) { }`: `task` missing, `arg` indexed as the function and as the caller of all calls inside; junk variable `PRIVILEGED_FUNCTION` | the parser reads the macro as a type | `dialect.rs`; arguments the body uses are parameters | `styles.rs`, `calls.rs` |
| 48 | K&R functions that return a pointer: parameters not found | not in the grammar | `dialect.rs` | `styles.rs` |
| 49 | Test and sample folders are not ranked last in workspace symbols | order not applied there | `features.rs` | `prefer.rs` |
| 50 | Assembler functions (`#pragma inline_asm f`, `__ASM void f(void) { ... }`) disturb the code after them | the body is not C | `dialect.rs` blanks the body, the function stays | `dialect.rs` (`assembler_functions`) |
| 51 | A function with `label:` directly before `#endif` is lost | a label needs a statement in C | `dialect.rs` | `dialect.rs` (`labels_before_directives`) |
| 52 | F12 or fallback inside an open header of 20 MB takes 100-300 ms and blocks other requests | the whole text was scanned twice on the main thread | parse only the part around the cursor (16 KB), scan once | measured below |
| 53 | F12 inside very deep nesting (4,000 levels, generated code) takes up to 7 s (v0.2.0 too) | walking to the parent node starts at the root every time (O(n^2)) | walk down once (`path_to` in `resolve.rs`) | `hardening.rs` (`requests_in_endless_nesting`) |
| 54 | The outline of such a file may exceed the nesting that a JSON reader accepts | the outline nested without a limit | at most 32 levels (`features.rs`) | same test |
| 55 | A file with very deeply nested `struct` in a function body takes 30 s to index (0.3 MB, 20,000 levels) | as bug 53, in the walk over function bodies | the kinds of the nodes around the current one are kept (`extract.rs`) | `hardening.rs` (`endless_nesting`) |
| 56 | An open file whose content is no code can block the server for 30 s after every change (v0.2.0 too) | the error recovery of tree-sitter takes quadratic time or worse on some garbage; the limit was made for the background index | 5 s for open documents, which then use what the index knows | `hardening.rs` (`requests_in_text_that_is_no_code`) |
| 57 | References of a macro parameter also list the same name in the code after the macro, if the last line of the macro ends with `\` and an empty line follows | the search for the end of the directive looked at the last character of all text before it, not of the line | only the line itself counts (`macro_param` in `resolve.rs`) | `scopes.rs` (`macro_parameters`) |
| 58 | F12 on a parameter of a prototype or function pointer (`int f(int key);`) jumps to an unrelated global `key` of another file (v0.2.0 too); hover and references likewise | only parameters of function definitions were known as local names | the parameter list is a scope of its own (`find_local_in` in `resolve.rs`). Open: prototypes inside a function body are still looked up as before | `scopes.rs` (`parameters_of_prototypes`) |
| 59 | Files above 2 MB lose the first enum constant after `#else` if the constant before it has no comma | such files are parsed in parts, for which `#if` lines are blanked: `TWO = 2` and `ONE = 3` became neighbours | a comma in place of the `#` (`dialect.rs`) | `tests/dialect.rs`: every snippet is now also checked in a file of more than 2 MB |
| 60 | The first request after opening a header of 2-8 MB blocks the server for 1-3 s (v0.2.0 too) | the whole text was parsed again although the index has its symbols | the symbols come from the index as long as the text is what was indexed; only the part around the cursor is parsed (`docs.rs`) | `editing.rs` (`big_open_headers`) |

Checked and found right: no deadlock between the locks (always filter, then index), the cache is
replaced in one step, Rust opens files on Windows so that others can write, rename and delete them.

Real code (`scripts/check_features.py`, clones outside this repository, random identifiers): FSP
`ra/fsp/inc` and lwIP, 400 identifiers each, and all of `ra/fsp` with 150: every definition,
declaration, reference, hover, outline and call hierarchy answer compared with a simple reading of
the files. No wrong place; references identical except in `#error` lines, which the simple reading
skips. Hover is empty where only the fallback (occurrences) answers F12, as designed.

### Comparison with clang
`scripts/compare_with_clang.py` lets clang resolve every identifier of real files and asks the server
for the definition at the same place. No list of names, no hand-made samples; bugs 38-48 were found
this way. "Not right" = the place clang names is not among the results.

| Project (outside this repository) | Requests | Not right in v0.2.0 | Not right in v1.0.0 | What is left |
|---|---|---|---|---|
| FSP, 74 files of `ra/fsp/src` | 29,267 | 2,362 | 33 | 32 libc functions without source, 1 `#if` alternative |
| lwIP core, api, netif | 16,664 | 632 | 129 | 35 enum constants pasted by X-macros, 94 `#if` alternatives of one file |
| Lua | 24,559 | 865 | 5 | `#if` alternatives |
| zlib | 9,952 | 1,519 | 44 | `#if` alternatives |
| FreeRTOS kernel | 6,365 | 351 | 21 | 20 libc functions, 1 difference in the line counted |

coreutils was used too, but clang lacks its generated headers, so its numbers say little. "`#if`
alternative": two definitions in one file under `#if`/`#else`; without a build there is no way to know
which one is active, the first is offered. Speed in this run, definition p95: FSP 11.7 ms → 0.6 ms.

### Task 3: features
- **Trailing comments in hover**: `///<`, `//!<`, `/**< */`, `/*!< */` for fields, enum constants and
  macros, over several lines too (`hover.rs`, `trailing_doc_comments`).
- **Member chains**: `tests/members.rs` with generated device headers (300 CMSIS style units with
  anonymous unions and `_b` bit fields, 200 `iodefine.h` style units), all with the same field names:
  every chain must give exactly one result. Also through macros with arguments, function results,
  conditional and arithmetic expressions and designated initializers.
- **`cNavLite.preferPaths`** (globs, default `[]`, relative to each workspace folder; a folder name
  also covers everything below it). Matching files rank first in definition, declaration, workspace
  symbols, references and call hierarchy. One preferred match = direct jump. A definition in the
  current file still wins, because it is what the compiler uses. The setting is not part of the cache
  key: changing it does not re-index (`tests/prefer.rs`).

### Task 4: optimization
First measurement after Task 3 (one run): better answers had a price, index +16 %, idle RAM +28 MB
(member chains of register macros were stored as one new string each), cache +5 MB, cache load +60 %.
All above the limits. Profile (`examples/profile.rs`, 12.7 MB of modules): parser 80 %, symbols 15 %,
lexer 3 %, `dialect.rs` 3 %. A large part of the text never gives a symbol. Done:
- `compact.rs`: the index parses a short form of the text, without comments, directives, initializers
  of globals and statements that contain neither a call nor a type. Half of the text is left; modules
  went from 5.5 to 11.2 MB/s, a 20 MB register header from 4.4 to 3.8 s. An open document is still
  parsed as a whole, because every identifier in it can be asked for.
- `extract.rs`: a macro chain such as `H0P0.R0.UINT32` is stored as two strings that repeat a lot
  instead of one that does not.
- `symbols.rs`: an own hash table for names (4 bytes per slot, 6 bits of the hash inside). Less memory,
  and the cache loads about a third faster than in v0.2.0.
- `resolve.rs`, `features.rs`: open headers of tens of MB are parsed around the cursor only (16 KB),
  and scanned once instead of twice (bug 52).

Not done: leaving out function bodies as a whole. It would cut the parser time by another 40-55 %, but
calls and types inside them would need a second, home-made parser. Keeping the syntax trees of huge
open headers: not needed with 16 KB parts, and it costs RAM.

How it was checked that the short form loses nothing: `dump --check` compares the symbols of the whole
text (`-`) with those of the short form (`+`) on about 6,600 real files. FSP -0/+14, lwIP -9/+26,
FreeRTOS -90/+6 (junk from assembler sources of the PIC and SDCC ports), CMSIS 5 -10/+11, GoogleTest
-35/+13, zlib -0/+1, Lua, coreutils, CppUTest no difference. What is left is in code that the parser
cannot read in either form. All snippets of `tests/dialect.rs` run in both forms.

`scripts/bench.py`, same machine (Linux VM, 4 vCPU, 2 indexing threads), 3 runs each in turn, median.
Generated repositories of 5,000 files and 487 MB, without and with 1.1 M call sites:

| Metric | v0.2.0 | v1.0.0 | with calls v0.2.0 | v1.0.0 |
|---|---|---|---|---|
| First index | 63.2 s | 35.9 s | 58.9 s | 42.7 s |
| CPU time of the index | 123.5 s | 71.6 s | 115.6 s | 85.7 s |
| Peak RSS | 323 MB | 300 MB | 312 MB | 309 MB |
| Idle RSS | 283 MB | 280 MB | 305 MB | 303 MB |
| Idle RSS after cache load | 260 MB | 258 MB | 283 MB | 281 MB |
| RSS after the query runs | 303 MB | 301 MB | 326 MB | 325 MB |
| Cache file | 190.1 MB | 190.1 MB | 208.5 MB | 208.5 MB |
| Cache load | 913 ms | 477 ms | 864 ms | 508 ms |
| Definition p50 / p95 / max | 0.56 / 37.2 / 124 ms | 0.52 / 36.1 / 120 ms | 0.54 / 36.6 / 109 ms | 0.55 / 37.4 / 113 ms |
| Hover p95 | 38.4 ms | 38.4 ms | 36.0 ms | 37.5 ms |
| Call hierarchy p95 | 10.0 ms | 10.0 ms | 7.2 ms | 7.0 ms |
| Workspace symbol | 134 ms | 117 ms | 127 ms | 138 ms |
| Idle CPU | 0 % | 0 % | 0 % | 0 % |
| Symbols | 7,492,110 | the same | 7,374,848 | the same |

These are the runs of the final code. The speed of the shared machine changes: single runs of the first
index took 50-71 s with v0.2.0 and 34-46 s with v1.0.0. Two earlier rounds with nearly the same code gave
52.7 -> 32.4 s and 55.3 -> 38.7 s. Differences of 1-3 ms in the p95 values are noise.

Real code, `ra/fsp` of FSP (3,817 files, 166 MB), 3 runs each, median:

| Metric | v0.2.0 | v1.0.0 |
|---|---|---|
| First index | 15.3 s | 6.1 s |
| Peak RSS | 192 MB | 172 MB |
| Idle RSS after the first index, all 9 runs of three rounds | 135 MB (always) | 58-170 MB, median 114 |
| Idle RSS after cache load | 38 MB | 39 MB |
| Cache file | 24.9 MB | 25.0 MB |
| Definition p95 / max | 13.7 / 59 ms | 8.2 / 37 ms |
| Hover p95 | 9.4 ms | 2.7 ms |
| Call hierarchy p95 | 10.7 ms | 2.4 ms |

The idle RSS after the first index depends on whether the C library gives freed memory back to the
system; in 1 of 9 runs it kept 170 MB, more than v0.2.0. Asking for it (`malloc_trim`) needs unsafe code.
After the next start the index comes from the cache, without this difference.

The cache (+0.4 %) and the RAM after a cache load (+1 MB) are slightly higher on this code, because
v1.0.0 stores names that v0.2.0 lost. On the generated code, where both find the same names, they are
equal or lower.

- First request after opening a register header (bug 60, one run), v0.2.0 / v1.0.0: 1 MB 0.34 / 0.33 s,
  1.9 MB 0.64 / 0.62 s, 3 MB 1.18 / 0.08 s, 7.5 MB 2.76 / 0.15 s, 20 MB 0.26 / 0.28 s; the next one takes
  less than 10 ms. After every change of the text it is 0.3 s per MB again (up to 8 MB), as in v0.2.0.
- One open header of 20 MB (`iodefine` style): definition p50 107 → 14 ms, p95 298 → 105 ms; hover
  p50 104 → 9 ms, p95 128 → 19 ms; RSS 94 → 73 MB. The p95 above 50 ms is the first request after
  opening the file, which reads its 20 MB once.
- While the first index runs (`lowPriority`): definition p50 1.2 ms, p95 26 ms, max 189 ms (v0.2.0:
  1.7 / 26 / 167 ms). A job that uses all 4 cores needs 2.83 s next to the index and 2.66 s alone.

### Task 5: hardening
`tests/hardening.rs`, all on Windows and Linux in CI:

| Case | Expected and seen |
|---|---|
| Files cut off at every kind of place; random damage, binary data, invalid UTF-8 | no crash; intact files keep right positions |
| LF, CRLF, CR only | the same symbols at the same lines (BOM and UTF-16: Task 2) |
| 26 kinds of nesting, 30,000 levels deep, many never closed | indexed; every request answered in less than 1 s (release build). Bugs 53 and 54 were found here |
| A line of 3 MB, a header of 30,000 structs, a file above `maxFileSizeMB` | right positions; the too large file is skipped |
| Damaged, cut off or old cache (each part of the file) | rebuilt silently, right answers, a valid file afterwards |
| Storage that is a file, or a folder in place of the cache file | no cache, everything else works, nothing removed |
| Two "branches": 200 of 300 files change, vanish or appear at once, with and without a running server | right answers after the update, no old jump |

Search for slow input: 2,300 generated files that repeat 1-4 random tokens (C, C++, directives, broken
quotes and comments), and 589 other files of the clones (PDF, ZIP, XML, assembler, ...) under a `.inc`
name. No crash; `lexer.rs`, `dialect.rs` and `compact.rs` stay below 2 ms per 40 KB; tree-sitter needs up to
its time limit (30 s in the background, 5 s for open documents) on a few of the generated ones, at most 3 s on
the real ones. Bug 55 was found this way.

By hand on Linux: a storage of 1 MB on a full disk (index works, no cache, the temporary file is
removed; an existing good cache is still loaded), and the real cache of v0.2.0 (replaced silently by
one of nearly the same size). `tests/safety.rs` renames and deletes files while the index runs.

### Task 6: final review
All of `server/src`, `client/src`, the scripts, the workflows and the end-to-end tests were read again,
Rule Zero first. No violation in the code. Found and fixed:
- `check_rule_zero.py` only looked at `[dependencies]` in `Cargo.toml`; a dependency under
  `[dependencies.x]`, `[target.'cfg(..)'.dependencies]` or `[build-dependencies]` was not checked. None
  existed.
- Bugs 55-60 in the table above.
- Possible overflow or panic on odd input (never seen in use): values of enum constants near 2^127 in the
  hover, a document URI with a non-ASCII character among its first 8 bytes.
- This file said that some optimizations had been tried and dropped. That was wrong, they had never been
  tried; the paragraph is gone.

Check of bug 60 (symbols from the index, text parsed in parts): with the limit of 2 MB set to 1 byte, so
that every open file is treated like a big one, the comparison with clang gives as many right answers for
its 86,807 requests as before, and the only tests that fail are the two that look at the nested outline.

Repeated on the final code: all tests, `scripts/accuracy.py`, `dump --check`, the comparison with clang,
`scripts/check_features.py` and the end-to-end tests. The numbers above did not change, except that hover
is empty less often (bug 58).

### Release
Version 1.0.0 in `client/package.json`, `client/package-lock.json`, `server/Cargo.toml`, `Cargo.lock`.
Merging the PR into `main` lets `release.yml` build both VSIX and create the tag `v1.0.0`.

Not tested, or only in part:
- Windows only on the CI machines (unit and integration tests, end-to-end tests in VS Code stable); not
  over Remote-SSH, not on a real firmware repository, no benchmark. All measurements are from Linux.
- Full disk: by hand on Linux only. Network drives, folders with junctions: not at all.
- The change of size and time when the clock of the file system is coarser than a second: not at all.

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
