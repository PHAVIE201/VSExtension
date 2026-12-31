#!/usr/bin/env python3
"""Rule Zero check: the extension must never change the user's repository.

Fails if an API that writes to disk, starts a process, opens a connection or
changes documents or settings appears in non-test code outside the two storage
modules (`server/src/storage.rs`, `client/src/storage.ts`), and in these if it
is not one of the few calls they need. File system calls are checked against a
list of allowed ones, so that new or unknown calls fail, too.

  python3 scripts/check_rule_zero.py              check, exit code 1 on a violation
  python3 scripts/check_rule_zero.py --list       also print every allowed write and spawn
  python3 scripts/check_rule_zero.py --self-test  check that violations are found
"""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# --- server -----------------------------------------------------------------

RUST_STORAGE = "server/src/storage.rs"
# `fs::NAME` that only read.
RUST_FS_READ = {"File", "Metadata", "DirEntry", "FileType", "read", "read_dir", "metadata", "symlink_metadata", "canonicalize"}
RUST_FS_STORAGE = RUST_FS_READ | {"create_dir_all", "rename", "remove_file"}
RUST_FILE_READ = {"open"}
RUST_FILE_STORAGE = {"open", "create_new"}
RUST_FORBIDDEN = [
    (r"\bunsafe\b", "unsafe code"),
    (r"\bOpenOptions\b", "OpenOptions can open for writing"),
    (r"\bCommand\b", "starts a process"),
    (r"\bprocess\s*::\s*(?!exit\b|id\b)\w+", "process API"),
    (r"\bnet\s*::", "network API"),
    (r"\b(TcpStream|TcpListener|UdpSocket|UnixStream|UnixListener)\b", "network API"),
    (r"\.\s*(set_len|set_permissions|set_times|set_modified|set_readonly|set_mode)\s*\(", "changes a file"),
    (r"\.\s*(try_lock|lock_shared|try_lock_shared|share_mode|access_mode|custom_flags)\s*\(", "can lock a file"),
    (r"\b(symlink|symlink_file|symlink_dir|hard_link|set_current_dir|chown|lchown)\s*\(", "changes the file system"),
    (r"\bextern\s+\"", "foreign function"),
    (r"\b(include|include_bytes|include_str)\s*!", "build-time file access"),
    (r"\buse\s+std\s*::\s*(fs|process)\s*(::\s*(\*|self\s+as)|\s+as\b)", "hides the file system API behind another name"),
]
# What the server is built from; a new entry needs a look at what it can do.
RUST_DEPENDENCIES = {
    "crossbeam-channel", "globset", "hashbrown", "ignore", "lsp-server", "lsp-types", "memchr", "serde", "serde_json",
    "tree-sitter", "tree-sitter-c", "tree-sitter-cpp",
}

# --- client -----------------------------------------------------------------

TS_STORAGE = "client/src/storage.ts"
TS_MODULES = {
    "fs", "os", "path", "child_process", "vscode", "vscode-languageclient/node", "./storage", "./watch",
}
TS_FS_READ = {"existsSync"}
TS_FS_STORAGE = {"realpathSync", "lstatSync", "unlinkSync"}
TS_FORBIDDEN = [
    (r"\b(require|eval|Function|fetch|WebSocket|XMLHttpRequest)\s*\(", "loads code or uses the network"),
    (r"\bimport\s*\(", "loads code"),
    (r"\b(exec|execFile|fork|spawnSync|execSync|execFileSync)\s*\(", "starts a process"),
    (r"\bshell\s*:(?!\s*false\b)", "starts a shell"),
    (r"\b(applyEdit|WorkspaceEdit|TextEdit|SnippetString|insertSnippet)\b", "edits documents"),
    (r"\.\s*(edit|save|saveAs|saveAll|update|setTextDocumentLanguage|updateWorkspaceFolders)\s*\(", "changes documents or settings"),
    (r"\bworkspace\s*\.\s*fs\b", "file system API that can write"),
    (r"\bonWill\w+", "hook before saving, renaming, ..."),
    (r"\bregister\w*(Format|CodeAction|Rename|Completion|DocumentPaste|DocumentDrop|FileSystem|TaskProvider|Notebook|CustomEditor)\w*", "provider that can edit"),
    (r"\b(createTerminal|openExternal|executeTask|createTestController|createWebviewPanel)\b", "outside this extension's job"),
    (r"\b(globalState|workspaceState|globalStorage\w*|logUri|secrets)\b", "stores data outside storageUri"),
    (r"\bexecuteCommand\s*\((?!\s*pick\.command\s*\))", "runs other commands"),
]


def strip(text: str, rust: bool, keep_strings: bool) -> str:
    """Blank comments (and strings), keeping line numbers."""
    out = []
    i, n = 0, len(text)
    blank = lambda s: "".join("\n" if c == "\n" else " " for c in s)
    while i < n:
        if text.startswith("//", i):
            j = text.find("\n", i)
            j = n if j < 0 else j
            out.append(blank(text[i:j]))
        elif text.startswith("/*", i):
            j, depth = i + 2, 1
            while j < n and depth:
                if text.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                elif rust and text.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                else:
                    j += 1
            out.append(blank(text[i:j]))
        elif rust and (m := re.match(r'(?<!\w)b?r(#*)"', text[i:])) and not (i and (text[i - 1].isalnum() or text[i - 1] == "_")):
            end = text.find('"' + m[1], i + m.end())
            j = n if end < 0 else end + 1 + len(m[1])
            out.append(text[i:j] if keep_strings else '"' + blank(text[i + 1:j - 1]) + '"')
        elif rust and text[i] == "'" and (m := re.match(r"'(\\x[0-9a-fA-F]{2}|\\u\{[0-9a-fA-F]+\}|\\.|[^\\'])'", text[i:])):
            j = i + m.end()
            out.append(blank(text[i:j]))
        elif text[i] == '"' or (not rust and text[i] in "'`"):
            q, j = text[i], i + 1
            while j < n and text[j] != q:
                j += 2 if text[j] == "\\" else 1
            j = min(j + 1, n)
            # Code inside `${...}` stays visible.
            out.append(text[i:j] if keep_strings or q == "`" else q + blank(text[i + 1:j - 1]) + q)
        else:
            out.append(text[i])
            j = i + 1
        i = j
    return "".join(out)


def without_tests(code: str) -> str:
    """Blank `#[cfg(test)]` items of stripped Rust code."""
    for m in reversed(list(re.finditer(r"#\[cfg\((all\()?test\b[^\]]*\]", code))):
        i = m.end()
        depth = 0
        while i < len(code):
            if code[i] == "{":
                depth += 1
            elif code[i] == "}":
                depth -= 1
                if depth == 0:
                    i += 1
                    break
            elif code[i] == ";" and depth == 0:
                i += 1
                break
            i += 1
        body = "".join("\n" if c == "\n" else " " for c in code[m.start():i])
        code = code[:m.start()] + body + code[i:]
    return code


class Report:
    def __init__(self):
        self.errors, self.allowed = [], []

    def at(self, name, code, pos, what, ok=False):
        line = code.count("\n", 0, pos) + 1
        (self.allowed if ok else self.errors).append(f"{name}:{line}: {what}")


def check_rust(name: str, text: str, r: Report):
    code = without_tests(strip(text, True, False))
    storage = name == RUST_STORAGE
    for pattern, why in RUST_FORBIDDEN:
        for m in re.finditer(pattern, code):
            r.at(name, code, m.start(), f"`{m[0].strip()}`: {why}")
    fs_ok = RUST_FS_STORAGE if storage else RUST_FS_READ
    file_ok = RUST_FILE_STORAGE if storage else RUST_FILE_READ

    def seen(m, call, ok, reads):
        if call not in ok:
            r.at(name, code, m.start(), f"`{m[0]}` is not one of the allowed calls")
        elif call not in reads:
            r.at(name, code, m.start(), f"`{m[0]}`", ok=True)

    for m in re.finditer(r"\bfs\s*::\s*(\w+)", code):
        # `std::os::windows::fs::MetadataExt`: attributes, read-only.
        seen(m, m[1], fs_ok | {"MetadataExt"}, RUST_FS_READ | {"MetadataExt"})
    for m in re.finditer(r"\bfs\s*::\s*\{([^}]*)\}", code):
        for item in re.findall(r"\w+", m[1]):
            if item not in RUST_FS_READ | {"self"}:
                r.at(name, code, m.start(), f"`use fs::{item}` is not allowed")
    for m in re.finditer(r"\bFile\s*::\s*(\w+)", code):
        seen(m, m[1], file_ok, RUST_FILE_READ)


def check_ts(name: str, text: str, r: Report, spawns: list):
    code = strip(text, False, False)
    with_strings = strip(text, False, True)
    storage = name == TS_STORAGE
    for pattern, why in TS_FORBIDDEN:
        for m in re.finditer(pattern, code):
            r.at(name, code, m.start(), f"`{m[0].strip()}`: {why}")
    for m in re.finditer(r"\bfrom\s+[\"']([^\"']+)[\"']|\bimport\s+[\"']([^\"']+)[\"']", with_strings):
        module = m[1] or m[2]
        if module not in TS_MODULES:
            r.at(name, code, m.start(), f"module `{module}` is not allowed")
    for m in re.finditer(r"import\s+([^;]*?)\s+from\s+[\"'](fs|child_process)[\"']", with_strings):
        want = "* as fs" if m[2] == "fs" else "{ spawn }"
        if m[1] != want:
            r.at(name, code, m.start(), f"import `{m[2]}` as `{want}`")
    allowed = TS_FS_STORAGE if storage else TS_FS_READ
    for m in re.finditer(r"\bfs\s*(\.\s*(\w+)|\[)", code):
        if m[2] not in allowed:
            r.at(name, code, m.start(), f"`{m[0]}` is not one of the allowed calls")
        elif m[2] == "unlinkSync":
            r.at(name, code, m.start(), f"`{m[0]}`", ok=True)
    for m in re.finditer(r"\bspawn\s*\(\s*(\w+)?", code):
        spawns.append(name)
        if m[1] != "bin" or "shell: false" not in code[m.start():m.start() + 200]:
            r.at(name, code, m.start(), "only the server binary may be started, without a shell")
        else:
            r.at(name, code, m.start(), "`spawn(bin, ...)`: the extension's own server", ok=True)


def check(files: dict) -> Report:
    r = Report()
    spawns = []
    for name, text in files.items():
        if name.endswith(".rs"):
            check_rust(name, text, r)
        elif name.endswith(".ts"):
            check_ts(name, text, r, spawns)
    for main in ("server/src/lib.rs", "server/src/main.rs"):
        if "#![forbid(unsafe_code)]" not in strip(files[main], True, False):
            r.errors.append(f"{main}: #![forbid(unsafe_code)] is missing")
    if len(spawns) != 1:
        r.errors.append(f"client: {len(spawns)} calls of spawn(), expected 1")
    if "refuseEdits(c);" not in strip(files["client/src/extension.ts"], False, False):
        r.errors.append("client/src/extension.ts: edits requested by the server are not refused")
    cargo = files["server/Cargo.toml"]
    if "server/build.rs" in files:
        r.errors.append("server/build.rs: no build script")
    names = set()
    # `[dependencies]`, `[dependencies.x]`, `[target.'cfg(..)'.dependencies]`, `[build-dependencies]`; not the ones of tests.
    for m in re.finditer(r"^\[([^\n]*)\][^\n]*\n(.*?)(?=^\[|\Z)", cargo, re.S | re.M):
        if (t := re.search(r"(?:^|[.\s])(build-)?dependencies(?:\.([\w-]+))?\s*$", m[1])):
            names |= {t[2]} if t[2] else set(re.findall(r"^\s*\"?([\w-]+)\"?\s*[=.]", m[2], re.M))
    for d in sorted(names - RUST_DEPENDENCIES):
        r.errors.append(f"server/Cargo.toml: unknown dependency `{d}`")
    deps = set(json.loads(files["client/package.json"]).get("dependencies", {}))
    for d in sorted(deps - {"vscode-languageclient"}):
        r.errors.append(f"client/package.json: unknown dependency `{d}`")
    return r


def load() -> dict:
    paths = [*ROOT.glob("server/src/**/*.rs"), *ROOT.glob("server/build.rs"), *ROOT.glob("client/src/**/*")]
    paths += [ROOT / "server/Cargo.toml", ROOT / "client/package.json"]
    return {p.relative_to(ROOT).as_posix(): p.read_text(encoding="utf-8") for p in sorted(paths) if p.is_file()}


# (file, code that must be refused)
RUST_BAD = [
    'fn x() { std::fs::write("a", "b").ok(); }',
    'fn x() { fs::remove_dir_all("a"); }',
    "fn x() { let f = File::create(p)?; }",
    "fn x() { let f = std::fs::File::create_new(p)?; }",
    "fn x() { File::options().append(true); }",
    "fn x() { OpenOptions::new(); }",
    "fn x() { f.set_len(0); }",
    "fn x() { f.set_modified(t); }",
    "fn x() { f.try_lock()?; }",
    "use std::fs::{read, rename};",
    "use std::fs as files;",
    "use std::fs::*;",
    'fn x() { std::process::Command::new("git"); }',
    "use std::process::{Command, exit};",
    "fn x() { std::os::unix::fs::symlink(a, b); }",
    'fn x() { TcpStream::connect("x"); }',
    "fn x() { unsafe { } }",
    "#[cfg(test)]\nmod tests { fn ok() { fs::write(a, b); } }\nfn x() { fs::write(a, b); }",
]
RUST_GOOD = [
    "fn x() { let f = File::open(p)?; fs::metadata(p); std::process::exit(1); m.lock().x(); }",
    '// fs::write(a, b)\n/* fs::rename /* nested */ */ fn x() { let s = "fs::write(a)"; let c = \'"\'; let r = r#"File::create"#; }',
    "#[cfg(test)]\nmod tests { fn ok() { fs::write(a, b); Command::new(c); } }",
]
TS_BAD = [
    "fs.writeFileSync(a, b);",
    "fs.rmSync(a);",
    "fs.promises.rm(a);",
    'fs["unlinkSync"](a);',
    "const f = fs.unlinkSync;",
    'import { writeFileSync } from "fs";',
    'import * as p from "fs/promises";',
    'import * as h from "https";',
    'require("child_process").exec("x");',
    "vscode.workspace.applyEdit(e);",
    "new vscode.WorkspaceEdit();",
    "vscode.workspace.fs.delete(u);",
    'cfg().update("a", 1);',
    "editor.edit((b) => b.insert(p, t));",
    "document.save();",
    'vscode.commands.executeCommand("workbench.action.files.saveAll");',
    "vscode.workspace.onWillSaveTextDocument(f);",
    "const s = `${fs.rmSync(a)}`;",
    "spawn(bin, [], { shell: false });",
    "vscode.languages.registerRenameProvider(a, b);",
]
TS_GOOD = [
    '// fs.rmSync(a)\n/* applyEdit */ const a = "vscode.workspace.applyEdit(x)";',
    "if (fs.existsSync(a)) { b(); }",
]

CARGO_BAD = [
    '[dependencies.tempfile]\nversion = "3"',
    '[target.\'cfg(windows)\'.dependencies]\nwinapi = "0.3"',
    '[build-dependencies]\ncc = "1"',
]


def self_test(files: dict) -> list:
    failed = check(files).errors  # must be clean, or nothing below counts

    def run(name, code):
        return check({**files, name: files.get(name, "") + "\n" + code}).errors

    for code in RUST_BAD:
        if not run("server/src/scan.rs", code):
            failed.append(f"not found: {code}")
    for code in RUST_GOOD:
        failed += [f"wrongly refused: {code}: {e}" for e in run("server/src/scan.rs", code)]
    for code in TS_BAD:
        if not run("client/src/watch.ts", code):
            failed.append(f"not found: {code}")
    for code in TS_GOOD:
        failed += [f"wrongly refused: {code}: {e}" for e in run("client/src/watch.ts", code)]
    if not run(RUST_STORAGE, "fn x() { fs::remove_dir_all(p); }") or not run(TS_STORAGE, "fs.writeFileSync(a, b);"):
        failed.append("the storage modules may not do everything either")
    if not run("server/src/new.rs", "fn x() { fs::rename(a, b); }") or not run("client/src/new.ts", "fs.rmSync(a);"):
        failed.append("new files must be checked, too")
    for table in CARGO_BAD:
        if not check({**files, "server/Cargo.toml": files["server/Cargo.toml"] + "\n" + table}).errors:
            failed.append(f"not found: {table}")
    if not check({**files, "server/src/lib.rs": files["server/src/lib.rs"].replace("forbid", "warn")}).errors:
        failed.append("missing forbid(unsafe_code) not found")
    return failed


def main() -> int:
    files = load()
    if "--self-test" in sys.argv:
        failed = self_test(files)
        print("\n".join(failed) or f"self-test passed ({len(RUST_BAD) + len(TS_BAD) + len(CARGO_BAD) + 5} violations found)")
        return 1 if failed else 0
    r = check(files)
    if "--list" in sys.argv:
        print("\n".join(r.allowed))
    for e in r.errors:
        print(f"RULE ZERO: {e}", file=sys.stderr)
    print(f"{len(files)} files checked, {len(r.errors)} violations")
    return 1 if r.errors else 0


if __name__ == "__main__":
    sys.exit(main())
