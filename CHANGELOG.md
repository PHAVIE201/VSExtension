# Changelog

Format: [Keep a Changelog](https://keepachangelog.com/). Versions: [SemVer](https://semver.org/).

## [0.2.0] - 2026-12-15

### Added
- Definition-like macros: names declared by `TEST(Group, Name)`, `TEST_GROUP(Group)`,
  `TEST_GROUP_RUNNER(Group)` and similar (Unity, GoogleTest) are indexed, so F12 on
  `RUN_TEST_CASE(Group, Name)` / `RUN_TEST_GROUP(Group)` finds them.
  Settings: `definitionMacros`, `macroHeuristic`.
- Definition fallback: when nothing is found, top-level occurrences of the name are listed
  (max 20). Setting: `definitionFallback`.
- Hover preview: definition lines, doc comment, location; full `#define`s, enum values,
  field types and bitfield widths. Setting: `hover.enable`.
- Call hierarchy (incoming / outgoing), name-based. Setting: `callHierarchy.enable`.
- Status bar menu: Rebuild Index, Show Stats, Show Log, Clear Cache.
- New icon.

### Changed
- All user interface text and documentation in English.
- Status bar shows `C Nav: 5,000 files`; tooltip has file and symbol counts and the last
  index time.
- Command "Show Index Stats" renamed to "Show Stats".
- Cache format version 3 (old caches are rebuilt once).

## [0.1.0] - 2026-12-15

### Added
- Rust language server (tree-sitter-c / tree-sitter-cpp, `#![forbid(unsafe_code)]`),
  bundled in platform VSIX packages (`win32-x64`, `linux-x64`).
- Go to Definition / Declaration for functions, globals, macros, struct/union/enum,
  typedefs, enum constants, fields (nested register structs, bitfields, `p->a.b.c`),
  locals and parameters, `#include`.
- Outline, Go to Symbol in Workspace, Find All References (bounded).
- Ranking: local scope, same file, same folder, included files, rest; definitions first;
  test/sample folders last.
- Handling of GHS/IAR/CC-RH keywords, AUTOSAR macros, Shift-JIS/Latin-1 files, CRLF, huge
  headers.
- Incremental updates and a single-file cache in the extension storage.
- CI (Linux, Windows) and release workflow.
