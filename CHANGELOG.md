# Changelog

Format: [Keep a Changelog](https://keepachangelog.com/). Versions: [SemVer](https://semver.org/).

## [1.0.0] - 2026-12-31

First stable release. Existing settings keep their names, defaults and meaning.

### Added
- Hover shows trailing Doxygen comments (`///<`, `//!<`, `/**< */`, `/*!< */`) of fields, enum
  constants and macros.
- Member chains through anonymous structs and unions, register macros (also with arguments or a
  member in the macro: `#define CFG(n) (UNIT.CH[n].CFG)`), function results, `(p + 1)->x`,
  `(c ? a : b)->x`, array elements and designated initializers (`.field = x`).
- Setting `preferPaths` (globs, default `[]`): matching files rank first; one preferred match is a
  direct jump.

### Fixed
- Enum constants, types, fields and functions lost after a bare macro (`FSP_HEADER` on its own
  line), around attribute and qualifier macros, `#if` in the middle of a statement and macros used
  without `;`. The junk symbol `typedef` is gone. `extraKeywords` is no longer needed for such
  macros; existing entries keep working.
- Wrong or missing results for K&R parameters, C++ range-for, catch and default arguments, macro
  parameters, local `extern` declarations, types declared inside functions, names in macros that
  the parser cannot read, C++ raw strings, line continuations with CRLF, UTF-8 files with BOM and
  UTF-16 files.
- Positions are right while files have unsaved changes, in the current and in other files.
- Files and folders that are moved, copied or changed by git or a build are always picked up, also
  during long builds and in the first seconds after opening a window.
- A file that cannot be read for a moment keeps its symbols.
- F12, hover and references on a parameter of a prototype or function pointer stay in its parameter list
  (they went to other symbols of that name).
- Files above 2 MB no longer lose an enum constant after `#else`.
- Rebuild Index works after repeated crashes; quick settings changes no longer leave two servers or
  none; one invalid setting no longer resets the others.
- Assembler functions (`#pragma inline_asm`, `__ASM`) no longer disturb the code after them.
- Generated code with thousands of nested levels no longer blocks the server for seconds. The outline
  shows at most 32 levels. An open file that is no code at all blocks it for at most 5 s (was 30 s).

The complete list (cause, fix, test) is in `PROGRESS.md`.

### Changed
- **Nothing is ever written outside the extension storage.** v0.2.0 made its server file executable
  if an installer had dropped that bit; now the log says what to do. Without a storage folder, or if
  it lies inside the workspace, the extension runs without a cache. CI checks this rule.
- Ranking: same folder and included, same folder, directly included, rest (was: same folder,
  included, rest). Macros, types and enum constants of another `.c`/`.cpp` file come after those of
  headers. Test and sample folders also rank last in Go to Symbol in Workspace.
- Fields: if the type of `x` in `x.field` is known, fields of other types are no longer offered in C.
  Of several `#if` alternatives of a type, the best match of each is offered.
- If a macro declares the field (`IP_PCB;` in a struct), F12 goes to the macro body.
- Types, fields and enum constants declared inside functions are indexed (not shown in the outline).
- `.h` and `.inc` files that contain C++ outside `#ifdef __cplusplus` are read as C++ (needs
  `cppParser`, as before for `.hpp`).
- `static MACRO(name, args) { }`: `name` is the definition, arguments used as variables in the body
  are parameters.
- Ignore rules: `.git/info/exclude` of the opened repository is honored, a submodule or nested
  repository only follows its own rules, rules ignore upper and lower case on Windows, and links are
  never followed. A changed `.gitignore` takes effect at once.
- The workspace is compared with the index once more 10 seconds after opening.
- The outline of files of 2 to 8 MB without unsaved changes is a flat list without members, as it already
  was above 8 MB.
- Go to Definition on a name without a definition (`definitionFallback`) lists members declared in
  macro bodies, and files that define the type first.
- Clear Cache also works while the server is not running. Rebuild Index starts a stopped server.
- Changing `preferPaths` or a setting that does not affect the index no longer re-indexes.
- Cache format version 4: old caches are replaced once, silently. The temporary file is called
  `c-nav-lite.index.<pid>.tmp`.

### Performance
- The index is built from a shortened text (no comments, tables and plain statements).
  First index about a third faster (63 → 36 s for 487 MB; FSP sources 15 → 6 s). RAM and cache size are
  not higher than in v0.2.0 on the same symbols (median); the cache loads in about 0.5 s instead of 0.9 s.
- F12 inside open headers of tens of MB: 14 ms instead of 107 ms (median).
- The first F12 after opening a header of 2 to 8 MB takes 0.1-0.2 s instead of 1-3 s.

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
