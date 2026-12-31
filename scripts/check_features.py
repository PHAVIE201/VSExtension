#!/usr/bin/env python3
"""Use every navigation feature on real code and compare the answers with an
independent, simple reading of the same files (comments and strings removed,
identifiers split by a regular expression).

  python3 -I scripts/check_features.py FOLDER --server PATH [--samples 300] [--seed 1] [--show 10]

FOLDER is any checkout of C code outside this repository; it is only read (the
server's cache goes to a temporary folder). Prints one line per feature:
number of requests, mismatches, median and p95 time.
"""
import argparse
import collections
import json
import os
import random
import re
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

WORD = re.compile(rb"(?<!\w)[A-Za-z_]\w*")
NOISE = re.compile(rb'//(?:\\\r?\n|[^\r\n])*|/\*.*?\*/|"(?:\\.|[^"\\\r\n])*"|\'(?:\\.|[^\'\\\r\n])*\'', re.S)
SKIP_DIRS = {".git", ".svn", ".vs", ".vscode", ".cache", "node_modules", "build", "out", "Debug", "Release"}
EXTENSIONS = (".c", ".h", ".cpp", ".hpp", ".cc", ".hh", ".inc")


def blank(m):
    return re.sub(rb"[^\r\n]", b" ", m[0])


class Lsp:
    def __init__(self, server, root, storage):
        self.p = subprocess.Popen([server, "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.id = 0
        self.answers = {}
        self.ready = threading.Event()
        self.cond = threading.Condition()
        threading.Thread(target=self.read, daemon=True).start()
        uri = Path(root).as_uri()
        self.request("initialize", {
            "processId": None, "rootUri": uri, "capabilities": {},
            "workspaceFolders": [{"uri": uri, "name": "ws"}],
            "initializationOptions": {"storagePath": storage, "threads": 4, "references": {"maxResults": 100000}},
        })
        self.notify("initialized", {})

    def read(self):
        out = self.p.stdout
        while True:
            n = 0
            while (line := out.readline().strip()):
                if line.lower().startswith(b"content-length:"):
                    n = int(line.split(b":")[1])
            if not n:
                return
            m = json.loads(out.read(n))
            if m.get("method") == "cNavLite/status" and m["params"]["state"] == "ready":
                self.ready.set()
            if "id" in m and "method" not in m:
                with self.cond:
                    self.answers[m["id"]] = m
                    self.cond.notify_all()

    def send(self, m):
        b = json.dumps({"jsonrpc": "2.0", **m}).encode()
        self.p.stdin.write(b"Content-Length: %d\r\n\r\n" % len(b) + b)
        self.p.stdin.flush()

    def notify(self, method, params):
        self.send({"method": method, "params": params})

    def request(self, method, params):
        self.id += 1
        self.send({"id": self.id, "method": method, "params": params})
        with self.cond:
            if not self.cond.wait_for(lambda: self.id in self.answers, 120):
                sys.exit(f"no answer to {method}")
            m = self.answers.pop(self.id)
        if "error" in m:
            sys.exit(f"{method}: {m['error']}")
        return m["result"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("folder")
    ap.add_argument("--server", required=True)
    ap.add_argument("--samples", type=int, default=300)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--show", type=int, default=10)
    args = ap.parse_args()
    root = os.path.realpath(args.folder)
    raw, code, where = {}, {}, collections.defaultdict(list)
    for d, dirs, names in os.walk(root):
        dirs[:] = sorted(x for x in dirs if x not in SKIP_DIRS and not x.startswith("."))
        for n in sorted(names):
            if n.lower().endswith(EXTENSIONS):
                p = os.path.join(d, n)
                raw[p] = Path(p).read_bytes()
                code[p] = NOISE.sub(blank, raw[p])
    for p, text in code.items():
        # `#include <a/b.h>` and `#error text` are not code.
        text = code[p] = re.sub(rb"(?m)^[ \t]*#[ \t]*(?:include|error|pragma)\b[^\r\n]*", blank, text)
        for line, content in enumerate(re.split(rb"\r\n|\n|\r", text)):
            for m in WORD.finditer(content):
                where[m[0]].append((p, line, m.start()))
    rnd = random.Random(args.seed)
    with tempfile.TemporaryDirectory() as storage:
        lsp = Lsp(args.server, root, storage)
        t = time.time()
        if not lsp.ready.wait(600):
            sys.exit("indexing did not finish")
        print(f"{len(raw)} files indexed in {time.time() - t:.1f} s")
        opened = {}

        def uri(p):
            u = Path(p).as_uri()
            if p not in opened:
                if len(opened) > 20:
                    old = next(iter(opened))
                    lsp.notify("textDocument/didClose", {"textDocument": {"uri": opened.pop(old)}})
                opened[p] = u
                text = raw[p].decode("utf-8", "replace")
                lsp.notify("textDocument/didOpen", {"textDocument": {"uri": u, "languageId": "c", "version": 1, "text": text}})
            return u

        lines = {}

        def line_of(p, n):
            if p not in lines:
                lines[p] = re.split(rb"\r\n|\n|\r", raw[p])
            return lines[p][n]

        def word_at(u, r):
            p = os.path.realpath(re.sub("^file://", "", u.replace("%20", " ")))
            text = line_of(p, r["start"]["line"]).decode("utf-8", "replace")
            return text.encode("utf-16-le")[2 * r["start"]["character"]:2 * r["end"]["character"]].decode("utf-16-le").encode()

        times, bad, count = collections.defaultdict(list), collections.defaultdict(list), collections.Counter()

        def ask(feature, method, params):
            t0 = time.perf_counter()
            r = lsp.request(method, params)
            times[feature].append((time.perf_counter() - t0) * 1000)
            count[feature] += 1
            return r

        def pos(p, line, col):
            col = len(line_of(p, line)[:col].decode("utf-8", "replace").encode("utf-16-le")) // 2
            return {"textDocument": {"uri": uri(p)}, "position": {"line": line, "character": col}}

        keywords = set(b"""if for while switch return else do int void char long short unsigned signed float double typedef struct
            enum union const static extern defined sizeof volatile inline restrict goto break continue case default register auto bool
            define undef ifdef ifndef endif elif line""".split())
        names = [n for n in where if n not in keywords and len(n) > 2]
        # What a simple reading finds defined at the left margin.
        simple = {}
        for p, text in code.items():
            for m in re.finditer(rb"(?m)^[ \t]*#[ \t]*define[ \t]+(\w+)", text):
                simple.setdefault(m[1], "macro")
            for m in re.finditer(rb"(?m)^\}[ \t]*(\w+)[ \t]*;", text):
                simple.setdefault(m[1], "typedef")
            for m in re.finditer(rb"(?m)^(?:[\w*]+[ \t]+)+\**(\w+)[ \t]*\([^;{}]*\)\s*\{", text):
                if m[1] not in keywords:
                    simple[m[1]] = "function"
        for n in rnd.sample(names, min(args.samples, len(names))):
            p, line, col = rnd.choice(where[n])
            at = pos(p, line, col)
            show = f"{n.decode()} {os.path.relpath(p, root)}:{line + 1}"
            for feature, method in (("definition", "textDocument/definition"), ("declaration", "textDocument/declaration")):
                r = ask(feature, method, at) or []
                r = r if isinstance(r, list) else [r]
                wrong = [x for x in r if word_at(x["uri"], x["range"]) != n]
                if wrong or (not r and n in simple):
                    bad[feature].append(f"{show}: {'wrong place' if wrong else 'nothing found, but there is a ' + simple[n]}")
                if feature == "definition":
                    targets = r
            r = ask("hover", "textDocument/hover", at)
            text = r["contents"]["value"] if r else ""
            if targets and n.decode() not in text:
                bad["hover"].append(f"{show}: {text[:80]!r}")
            r = ask("references", "textDocument/references", {**at, "context": {"includeDeclaration": True}}) or []
            wrong = [x for x in r if word_at(x["uri"], x["range"]) != n]
            got = {(os.path.realpath(x["uri"][7:]), x["range"]["start"]["line"]) for x in r}
            want = {(f, ln) for f, ln, _ in where[n]}
            # Inside one function: fewer are right.
            local = len({f for f, _ in got}) == 1 and got < want
            if wrong or not (got == want or local):
                bad["references"].append(f"{show}: {len(got)} lines, expected {len(want)}; missing {sorted(want - got)[:2]} extra {sorted(got - want)[:2]}")
            r = ask("workspace symbols", "workspace/symbol", {"query": n.decode()}) or []
            if targets and n in simple and not any(s["name"].encode() == n for s in r):
                bad["workspace symbols"].append(show)
            wrong = [s["name"] for s in r if word_at(s["location"]["uri"], s["location"]["range"]) != s["name"].encode()]
            if wrong:
                bad["workspace symbols"].append(f"{show}: wrong place {wrong[:3]}")
        for p in rnd.sample(sorted(raw), min(args.samples // 3, len(raw))):
            if len(raw[p]) > 3_000_000:
                continue
            r = ask("outline", "textDocument/documentSymbol", {"textDocument": {"uri": uri(p)}}) or []
            seen, todo = set(), list(r)
            while todo:
                s = todo.pop()
                seen.add(s["name"].encode())
                todo += s.get("children") or []
                if word_at(uri(p), s["selectionRange"]) != s["name"].encode() and not s["name"].startswith("("):
                    bad["outline"].append(f"{os.path.relpath(p, root)}: {s['name']}")
            for m in re.finditer(rb"(?m)^(?:[\w*]+[ \t]+)+\**(\w+)[ \t]*\([^;{}]*\)\s*\{", code[p]):
                if m[1] not in keywords and m[1] not in seen:
                    bad["outline"].append(f"{os.path.relpath(p, root)}: {m[1].decode()} missing")
        functions = [n for n, k in simple.items() if k == "function"]
        for n in rnd.sample(functions, min(args.samples, len(functions))):
            defs = [w for w in where[n] if re.match(rb"(?:[\w*]+[ \t]+)+\**" + n + rb"[ \t]*\(", line_of(w[0], w[1])) and b";" not in line_of(w[0], w[1])]
            if not defs:
                continue
            item = ask("call hierarchy", "textDocument/prepareCallHierarchy", pos(*defs[0]))
            show = f"{n.decode()} {os.path.relpath(defs[0][0], root)}:{defs[0][1] + 1}"
            if not item:
                bad["call hierarchy"].append(f"{show}: no item")
                continue
            for c in ask("call hierarchy", "callHierarchy/incomingCalls", {"item": item[0]}) or []:
                for x in c["fromRanges"]:
                    if word_at(c["from"]["uri"], x) != n:
                        bad["call hierarchy"].append(f"{show}: caller {c['from']['name']}: wrong place")
            for c in ask("call hierarchy", "callHierarchy/outgoingCalls", {"item": item[0]}) or []:
                for x in c["fromRanges"]:
                    if word_at(item[0]["uri"], x) != c["to"]["name"].encode():
                        bad["call hierarchy"].append(f"{show}: callee {c['to']['name']}: wrong place")
            # Direct calls that a simple reading sees inside functions.
            calls = {(f, ln) for f, ln, col in where[n] if col > 0 and re.match(re.escape(n) + rb"[ \t]*\(", code[f].splitlines()[ln][col:]) and line_of(f, ln)[:1] in b" \t" and not re.search(rb"#|\\$", line_of(f, ln))}
            got = {(os.path.realpath(c["from"]["uri"][7:]), x["start"]["line"]) for c in lsp.request("callHierarchy/incomingCalls", {"item": item[0]}) or [] for x in c["fromRanges"]}
            # At most 4 calls of the same function are listed per caller.
            many = collections.Counter(f for f, _ in calls)
            missing = {(f, ln) for f, ln in calls - got if many[f] <= 4}
            if missing and len(got) < 150:
                bad["call hierarchy"].append(f"{show}: calls not listed: {[(os.path.relpath(f, root), ln + 1) for f, ln in sorted(missing)[:3]]}")
        lsp.notify("exit", None)
    for f in count:
        t = sorted(times[f])
        print(f"{f:18} {count[f]:5} requests {len(bad[f]):4} mismatches   median {t[len(t) // 2]:6.1f} ms   p95 {t[int(len(t) * 0.95)]:6.1f} ms")
        for b in bad[f][:args.show]:
            print(f"    {b}")


if __name__ == "__main__":
    main()
