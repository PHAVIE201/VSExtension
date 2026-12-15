# CLAUDE.md — C Nav Lite (summary of the requirements, for later sessions)

## Goal
VS Code extension **"C Nav Lite"** (id `c-nav-lite`): tag-parser style navigation for embedded
C/C++ (CAN/LIN/FlexRay firmware for Renesas MCUs; GHS/IAR/CC-RH compilers; register headers of
tens of MB). No build, no `compile_commands.json`. Provided: definition, declaration, outline,
workspace symbols, references, hover preview (v0.2.0) and name-based call hierarchy (v0.2.0).
NOT provided: completion, diagnostics, formatting, rename, semantic tokens, code lens, inlay hints.
Priorities: **safety > lightweight > fast > features**. Runs on the remote side (Remote-SSH to
Windows x64).

## Architecture
- `server/`: Rust, crate `c-nav-lite-server` (lib `c_nav_lite`), synchronous `lsp-server` +
  `lsp-types`, `tree-sitter` + `tree-sitter-c` (+ `tree-sitter-cpp`, switchable with `cppParser`).
  `#![forbid(unsafe_code)]`. One server process per window; no child processes.
- `client/`: minimal TypeScript (`vscode-languageclient`): starts the server (low priority),
  passes settings, status bar (click: quick pick), 4 commands. `extensionKind: ["workspace"]`,
  activation `onLanguage:c/cpp`.
- Platform VSIX with the binary: `win32-x64` (required) + `linux-x64`.
- `assets/icon.svg` (source) → `assets/icon-128.png`, `icon-256.png` via `scripts/export-icon.mjs`.

## Features
definition (functions, globals, macros, struct/union/enum, typedef, enum constants, fields incl.
nested register structs/bitfields, locals/parameters by scope, `#include`, macro-declared names
such as `TEST(Group, Name)`), declaration, documentSymbol, workspace/symbol (prefix + fuzzy, max
200), references (token match, max 500, can be disabled), hover (definition lines ≤ 8 + doc
comment ≤ 6, LRU 64, files read on demand), call hierarchy (call sites indexed as `Call` symbols,
≤ 200 per level), definition fallback (top-level occurrences, ≤ 20).
Ranking: local scope > same file > same folder > directly included > rest; definition >
declaration; test/sample/example folders last. At most 50 results (Peek).

## Index & cache
Extensions .c .h .cpp .hpp .cc .hh .inc; honours `.gitignore`; skips `.git .svn .vs .vscode .cache
node_modules build out Debug Release` + `exclude` globs. Reads BYTES (no UTF-8 assumption), LSP
UTF-16 positions, CRLF. Skips files > `maxFileSizeMB` (64). `#define` lexer independent of the
parse. Bounded thread pool (`threads`, default 2). Incremental updates (watched files, didSave,
didOpen, mtime+size, 300 ms debounce). ONE binary cache file in `context.storageUri` (version +
checksum, tmp + rename, at most every 30 s). NEVER write into the repository.

## Performance targets
Repo of ~5,000 files / ~500 MB (some 20–50 MB headers): first index < 60 s (2 threads), cache load
< 2 s, idle RAM < 300 MB (and within +20% of v0.1.0), definition p95 < 50 ms, 0% idle CPU.

## Safety (mandatory)
Read-only on the repository; no network, no telemetry, no child process besides the server, no
reads outside the workspace (no symlinks), no formatter/keybinding/settings changes. Server crash →
client restarts it at most 3 times, then a quiet warning. `cargo audit`, `cargo deny`, `npm audit`
in CI. Test data: only self-written or generated C.

## Settings (`cNavLite.`)
enable, exclude, fileExtensions, maxFileSizeMB, threads, lowPriority, references.enable,
references.maxResults, workspaceSymbol.maxResults, deprioritizeFolders, logLevel, cppParser,
extraKeywords, definitionMacros, macroHeuristic, definitionFallback, hover.enable,
callHierarchy.enable. All UI text in English, one short sentence per setting.

## Process
Log decisions and benchmark numbers in PROGRESS.md. Release: bump the version in
`client/package.json` (+ `server/Cargo.toml`), merge into `main`; `release.yml` builds both VSIX,
creates tag `v<version>` and the GitHub Release.

## Useful commands
- `cd server && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --release`
- `python3 scripts/make_testdata.py` (regenerate testdata), `python3 scripts/gen_fake_repo.py` +
  `python3 scripts/bench.py` (benchmark)
- `cd client && npm ci && npm run lint && npm run build && npx vsce package --target linux-x64`
