# C Nav Lite

Fast, lightweight Go to Definition for large embedded C/C++ codebases. No build, no
`compile_commands.json`.

## Features

- **Go to Definition / Declaration** (F12): functions, globals, macros, structs, enums,
  typedefs, fields of nested register structs (`RSCAN0.C0CFG.BIT.BRP`), locals, `#include`.
- **Test macros**: `RUN_TEST_CASE(Group, Name)` jumps to `TEST(Group, Name)` (Unity, GoogleTest
  and any `MACRO(a, b) { ... }`).
- **Hover preview**: definition, doc comment, full `#define`, enum value, bitfield width.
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
- `#if` / `#ifdef` are not evaluated: symbols in every branch are indexed (Peek lists them).
- Names built by macros (`##`) are not expanded; only definition-like macro invocations are
  recognized.
- Field chains use cheap type inference; when it fails, all fields with that name are offered.
- Call hierarchy only sees direct calls `f(...)`, not calls through pointers.
- Symlinks are skipped.

## Safety

- Read-only: never creates, changes or deletes files in the workspace. The only write is the
  cache file in the extension storage. A test checks the workspace byte for byte.
- No network, no telemetry, no child processes besides the bundled server.
- Never reads outside the workspace folders.
- Rust server with `#![forbid(unsafe_code)]`; `cargo audit`, `cargo deny` and `npm audit` in CI.

## Performance

Generated repository (`scripts/gen_fake_repo.py`): 5,000 files, 487 MB, five 20–50 MB register
headers, 7.5 M symbols. Server release build, 2 indexing threads, Linux VM with 4 vCPU.

| Metric | Target | v0.1.0 | v0.2.0 |
|---|---|---|---|
| First index | < 60 s | 47.4 s | 49.6 s |
| Reload from cache | < 2 s | 1.0 s | 0.8 s |
| Idle RAM after first index | ≤ v0.1.0 + 20 % | 282 MB | 282 MB |
| Idle RAM after cache load | — | 260 MB | 259 MB |
| Go to Definition p50 / p95 / max | p95 < 50 ms | 0.4 / 25.6 / 117 ms | 0.4 / 30.1 / 125 ms |
| Hover p50 / p95 | — | — | 0.5 / 33.1 ms |
| Call hierarchy (prepare + incoming + outgoing) p50 / p95 | — | — | 0.3 / 9.1 ms |
| Idle CPU | 0 % | 0.0 % | 0.0 % |
| VSIX (linux-x64) | < 10 MB | 1.9 MB | 2.0 MB |

The generated code above contains no function calls. With `--calls 3` (about 1.1 M call sites)
v0.2.0 uses 306 MB idle (v0.1.0: 280 MB, +9 %) and answers definitions with p95 30.4 ms.
p95 values vary by about ±5 ms between runs; most slow requests are the first request on a
newly opened file (parsing it).

Real repositories are usually much smaller: a 6,000-file firmware repo uses about 35 MB.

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
