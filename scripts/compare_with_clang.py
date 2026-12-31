#!/usr/bin/env python3
"""Compare "Go to Definition" with what clang says, on real code.

Clang resolves every identifier of the given files the way a compiler does; the
server is asked for the definition at the same places. Needs the `libclang`
package. The code to compare is not part of this repository.

  python3 -I scripts/compare_with_clang.py FOLDER --server PATH \\
      --clang-arg=-Iinc --clang-arg=-DCHIP=5 [--prefer GLOB] FILE...

Result classes: `first` (the first result), `in list`, `declared` (clang only
saw the declaration, which "Go to Declaration" finds), `macro body` (a line of a
`#define` with that name, which clang does not report), `outside` (not in
FOLDER), `WRONG`, `NONE`.
"""
import argparse
import collections
import json
import re
import subprocess
import tempfile
import threading
import time
from pathlib import Path
from urllib.parse import unquote, urlparse
from urllib.request import url2pathname

from clang import cindex
from clang.cindex import CursorKind as K

USES = (K.MEMBER_REF_EXPR, K.DECL_REF_EXPR, K.TYPE_REF, K.MACRO_INSTANTIATION, K.MEMBER_REF)


class Server:
    def __init__(self, path, root, storage, options):
        self.p = subprocess.Popen([path, "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.id = 0
        self.answers = {}
        self.ready = threading.Event()
        self.cond = threading.Condition()
        threading.Thread(target=self.read, daemon=True).start()
        folder = {"uri": root.as_uri(), "name": "ws"}
        self.request("initialize", {
            "processId": None, "rootUri": folder["uri"], "capabilities": {}, "workspaceFolders": [folder],
            "initializationOptions": {"storagePath": storage, **options},
        })
        self.send({"method": "initialized", "params": {}})

    def read(self):
        while True:
            size = 0
            while (line := self.p.stdout.readline().strip()):
                if line.lower().startswith(b"content-length:"):
                    size = int(line.split(b":")[1])
            if not size:
                return
            m = json.loads(self.p.stdout.read(size))
            if m.get("method") == "cNavLite/status" and m["params"]["state"] == "ready":
                self.ready.set()
            if "id" in m and "method" not in m:
                with self.cond:
                    self.answers[m["id"]] = m.get("result")
                    self.cond.notify_all()

    def send(self, m):
        data = json.dumps({"jsonrpc": "2.0", **m}).encode()
        self.p.stdin.write(b"Content-Length: %d\r\n\r\n%s" % (len(data), data))
        self.p.stdin.flush()

    def request(self, method, params):
        self.id += 1
        self.send({"id": self.id, "method": method, "params": params})
        with self.cond:
            if not self.cond.wait_for(lambda: self.id in self.answers, 120):
                raise SystemExit(f"no answer to {method}")
            return self.answers.pop(self.id)

    def goto(self, what, uri, line, col):
        at = {"textDocument": {"uri": uri}, "position": {"line": line - 1, "character": col}}
        found = self.request(f"textDocument/{what}", at) or []
        found = [found] if isinstance(found, dict) else found
        return [(url2pathname(unquote(urlparse(f["uri"]).path)), f["range"]["start"]["line"] + 1) for f in found]


def in_macro(place, name):
    """Whether the line belongs to a `#define` that contains the name: clang
    only tells where the macro is used."""
    path, n = place
    lines = Path(path).read_text("utf-8", "replace").splitlines()
    k = n - 1
    while k > 0 and lines[k - 1].rstrip().endswith("\\"):
        k -= 1
    return name in lines[n - 1] and re.match(r"\s*#\s*define\b", lines[k]) is not None


def uses(path, args):
    """(line, column) -> (kind, name, places) for all identifiers clang resolves."""
    tu = cindex.Index.create().parse(str(path), args=args, options=0x01)  # with macros
    text = path.read_bytes()
    out = {}

    def visit(cursor):
        for c in cursor.get_children():
            at = c.location
            if at.file is None or at.file.name != str(path):
                continue
            r = c.referenced if c.kind in USES else None
            if r is not None and r.location.file is not None and r.spelling:
                name = r.spelling.encode()
                implicit = r.type.kind == cindex.TypeKind.FUNCTIONNOPROTO and not r.is_definition()
                if text[at.offset:at.offset + len(name)] == name and not implicit:
                    found = out.setdefault((at.line, at.column), (r.kind.name, r.spelling, set()))[2]
                    decls = [r.get_definition() or r, r.canonical]
                    if r.kind == K.TYPEDEF_DECL:
                        decls.append(r.underlying_typedef_type.get_declaration())  # `typedef struct X {} X;`
                    for d in decls:
                        if d.location.file is not None:
                            found.add((str(Path(d.location.file.name).resolve()), d.location.line))
            visit(c)

    visit(tu.cursor)
    return text, out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("folder", type=Path)
    ap.add_argument("files", nargs="+", type=Path)
    ap.add_argument("--server", required=True)
    ap.add_argument("--clang-arg", action="append", default=[])
    ap.add_argument("--prefer", action="append", default=[])
    ap.add_argument("--show", type=int, default=5, help="examples per class")
    ap.add_argument("--show-lists", action="store_true", help="also examples where the first result is another one")
    a = ap.parse_args()
    root = a.folder.resolve()
    count, examples, times = collections.Counter(), collections.defaultdict(list), []
    with tempfile.TemporaryDirectory() as storage:
        s = Server(a.server, root, storage, {"threads": 4, "preferPaths": a.prefer})
        s.ready.wait()
        for path in (f.resolve() for f in a.files):
            text, found = uses(path, a.clang_arg)
            lines = text.split(b"\n")
            uri = path.as_uri()
            s.send({"method": "textDocument/didOpen", "params": {"textDocument": {
                "uri": uri, "languageId": "c", "version": 1, "text": text.decode("utf-8", "replace")}}})
            for (line, col), (kind, name, want) in sorted(found.items()):
                if not any(Path(p).is_relative_to(root) for p, _ in want):
                    count[kind, "outside"] += 1
                    continue
                col = len(lines[line - 1][:col - 1].decode("utf-8", "replace"))
                t = time.perf_counter()
                got = s.goto("definition", uri, line, col)
                times.append(1000 * (time.perf_counter() - t))
                if got and got[0] in want:
                    result = "first"
                elif want & set(got):
                    result = "in list"
                elif want & set(s.goto("declaration", uri, line, col)):
                    result = "declared"
                elif got and in_macro(got[0], name):
                    result = "macro body"
                else:
                    result = "WRONG" if got else "NONE"
                count[kind, result] += 1
                if result in ("WRONG", "NONE") or a.show_lists and result == "in list":
                    examples[kind, result].append(f"{name} at {path.relative_to(root)}:{line}, clang: {min(want)}, got: {got[:2]}")
            s.send({"method": "textDocument/didClose", "params": {"textDocument": {"uri": uri}}})
        s.p.stdin.close()
        s.p.wait()
    for (kind, result), n in sorted(count.items()):
        print(f"{kind:24} {result:10} {n}")
    times.sort()
    print(f"{len(times)} requests, p50 {times[len(times) // 2]:.2f} ms, p95 {times[len(times) * 95 // 100]:.2f} ms")
    for (kind, result), rows in sorted(examples.items()):
        print(f"== {kind} {result}: {len(rows)}")
        for r in rows[:a.show]:
            print("  ", r)


if __name__ == "__main__":
    main()
