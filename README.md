# C Nav Lite

Fast, lightweight Go to Definition for large embedded C/C++ codebases. No build, no
`compile_commands.json`.

## Features

- **Go to Definition / Declaration** (F12): functions, globals, macros, structs, enums,
  typedefs, fields of nested register structs (`RSCAN0.C0CFG.BIT.BRP`), locals, `#include`.
  Bare and attribute macros (`FSP_HEADER`, `__IOM`) need no configuration.
- **Test macros**: `RUN_TEST_CASE(Group, Name)` jumps to `TEST(Group, Name)` (Unity, GoogleTest
  and any `MACRO(a, b) { ... }`).
- **Hover preview**: definition, doc comment (also `///<` after the name), full `#define`, enum
  value, bitfield width.
- **Call hierarchy** (Shift+Alt+H) and **Find All References**, name-based.
- **Outline** and **Go to Symbol in Workspace** (Ctrl+T).

Handles GHS / IAR / CC-RH keywords, AUTOSAR macros, Shift-JIS / Latin-1 files, CRLF and register
headers of tens of MB. Works next to the Microsoft C/C++ extension or clangd.

## Install

1. Download `c-nav-lite-win32-x64-<version>.vsix` (or `linux-x64`) from
   [Releases](https://github.com/PHAVIE201/VSExtension/releases).
2. Extensions view → `...` → **Install from VSIX...**.
3. **Remote-SSH**: connect first, then install. The extension runs on the remote machine; pick
   the VSIX for the remote OS.
4. Open a `.c` / `.h` file. The status bar shows `C Nav: indexing 1234/5000`, then
   `C Nav: 5,000 files`. Click it for Rebuild Index, Show Stats, Show Log, Clear Cache.

The index cache is one file in the extension's workspace storage, never in your repository.

## Settings

| Setting | Default | Description |
|---|---|---|
| `cNavLite.enable` | `true` | Enable C Nav Lite. |
| `cNavLite.exclude` | `[]` | Extra glob patterns to skip (added to `.gitignore` and the built-in list). |
| `cNavLite.fileExtensions` | `c h cpp hpp cc hh inc` | File extensions to index. |
| `cNavLite.maxFileSizeMB` | `64` | Skip larger files. |
| `cNavLite.threads` | `2` | Indexing threads. |
| `cNavLite.lowPriority` | `true` | Run the server at below-normal priority. |
| `cNavLite.references.enable` | `true` | Enable Find All References. |
| `cNavLite.references.maxResults` | `500` | Maximum number of references. |
| `cNavLite.workspaceSymbol.maxResults` | `200` | Maximum number of workspace symbols. |
| `cNavLite.deprioritizeFolders` | `test tests sample samples example examples` | Results in these folders rank lower. |
| `cNavLite.preferPaths` | `[]` | Globs of files whose results rank first, e.g. `["src/rh850"]`. |
| `cNavLite.logLevel` | `error` | `error`, `info` or `debug`. |
| `cNavLite.cppParser` | `true` | Use the C++ grammar for `.cpp/.hpp/.cc/.hh`. |
| `cNavLite.extraKeywords` | `[]` | Compiler keywords to ignore; `"__attr()"` also drops arguments. |
| `cNavLite.definitionMacros` | `TEST IGNORE_TEST TEST_GROUP TEST_SETUP TEST_TEAR_DOWN TEST_GROUP_RUNNER TEST_F TEST_P` | Macros that define their identifier arguments. |
| `cNavLite.macroHeuristic` | `true` | Treat any top-level `IDENT(a, b) { ... }` the same way. |
| `cNavLite.definitionFallback` | `true` | If nothing is found, list top-level occurrences of the name. |
| `cNavLite.hover.enable` | `true` | Hover preview. |
| `cNavLite.callHierarchy.enable` | `true` | Call hierarchy. |

## Limitations

- Name-based lookup, not a compiler: no overload resolution; templates and namespaces only
  roughly.
- `#if` / `#ifdef` are not evaluated: symbols in every branch are indexed (Peek lists them). Where
  branches split a statement, only the first one is read.
- Names built by macros (`##`) are not expanded; only definition-like macro invocations are
  recognized.
- Field chains use cheap type inference; when it fails, all fields with that name are offered.
- Hover is empty where F12 only finds plain occurrences of a name or a field declared by a macro.
- Call hierarchy only sees direct calls `f(...)`, not calls through pointers.
- The first request after opening a file, and after every change of its text, parses the file: about
  0.3 s per MB. Files above 2 MB are only parsed around the cursor until they are edited.
- Symlinks are skipped.

## Safety

- Read-only: never creates, changes, locks or deletes files in the workspace, never edits open
  documents or settings, never runs git. The only write is the cache file in the extension storage.
  CI rejects any other write or process start in the code, and compares a workspace byte for byte
  (and its timestamps) after using every feature in a real VS Code on Windows and Linux.
- No network, no telemetry, no child processes besides the bundled server.
- Never reads outside the workspace folders. (Reading a file may update its access time. The operating
  system does that for every program.)
- Rust server with `#![forbid(unsafe_code)]`; `cargo audit`, `cargo deny` and `npm audit` in CI.

## Performance

Generated repository (`scripts/gen_fake_repo.py`): 5,000 files, 487 MB, five 20–50 MB register
headers, 7.5 M symbols. Server release build, 2 indexing threads, Linux VM with 4 vCPU.

Both versions were measured in turn on the same machine, median of 3 runs.

| Metric | Target | v0.2.0 | v1.0.0 |
|---|---|---|---|
| First index | < 60 s | 63.2 s | 35.9 s |
| Reload from cache | < 2 s | 0.9 s | 0.5 s |
| Peak RAM during the index | ≤ v0.2.0 | 323 MB | 300 MB |
| Idle RAM after first index | ≤ v0.2.0 | 283 MB | 280 MB |
| Idle RAM after cache load | ≤ v0.2.0 | 260 MB | 258 MB |
| Cache file | ≤ v0.2.0 | 190 MB | 190 MB |
| Go to Definition p50 / p95 / max | p95 < 50 ms | 0.6 / 37.2 / 124 ms | 0.5 / 36.1 / 120 ms |
| Hover p95 | — | 38.4 ms | 38.4 ms |
| Call hierarchy (prepare + incoming + outgoing) p95 | — | 10.0 ms | 10.0 ms |
| Idle CPU | 0 % | 0.0 % | 0.0 % |

The generated code above contains no function calls. With `--calls 3` (about 1.1 M call sites)
v1.0.0 uses 303 MB idle (v0.2.0: 305 MB) and answers definitions with p95 37.4 ms. Most slow requests
are the first request on a newly opened file (parsing it).

Real repositories are usually much smaller. The FSP sources of Renesas (3,817 files, 166 MB): first
index 6 s (v0.2.0: 15 s), 58-170 MB idle after the first index (median 114 MB; v0.2.0: 135 MB), 39 MB after
a cache load, definition p95 8 ms.

Reproduce:

```bash
python3 scripts/gen_fake_repo.py /tmp/fake
```

```bash
(cd server && cargo build --release) && python3 scripts/bench.py /tmp/fake
```

## Build from source

```bash
cd server && cargo test --release && cargo build --release
```

```bash
cd client && npm ci && mkdir -p bin && cp ../server/target/release/c-nav-lite-server bin/ && npx vsce package --target linux-x64
```

Releases: merging a new `version` (in `client/package.json`) into `main` builds both VSIX
packages and publishes a GitHub Release with tag `v<version>`.

License: [MIT](LICENSE).
