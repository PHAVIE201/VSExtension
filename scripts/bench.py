#!/usr/bin/env python3
"""Benchmark the C Nav Lite server on a (generated) repository.

Measures, through the real LSP protocol:
  * first indexing time (initialize -> "ready")
  * peak and idle memory of the server process (Linux: /proc)
  * idle CPU usage over a few seconds after indexing
  * Go to Definition latency (p50 / p95 / max) for random identifiers
  * hover and call hierarchy (prepare + incoming + outgoing) latency
  * restart time with the disk cache (initialize -> "ready")

Usage:
  python3 scripts/bench.py REPO [--server PATH] [--threads 2] [--queries 1000]
"""
import argparse
import json
import os
import random
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import queue
from urllib.parse import quote

IDENT = re.compile(rb"[A-Za-z_][A-Za-z0-9_]*")


def uri(path):
    return "file://" + quote(os.path.abspath(path).replace("\\", "/"), safe="/:")


class Lsp:
    def __init__(self, server, root, storage, threads):
        # Same environment as the VS Code client gives the server on Linux.
        env = dict(os.environ)
        if sys.platform.startswith("linux"):
            env.setdefault("MALLOC_MMAP_THRESHOLD_", "262144")
            env.setdefault("MALLOC_TRIM_THRESHOLD_", "262144")
        self.p = subprocess.Popen(
            [server, "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env
        )
        self.q = queue.Queue()
        self.id = 0
        threading.Thread(target=self._reader, daemon=True).start()
        self.t0 = time.perf_counter()
        self.request(
            "initialize",
            {
                "processId": None,
                "rootUri": uri(root),
                "capabilities": {},
                "workspaceFolders": [{"uri": uri(root), "name": "bench"}],
                "initializationOptions": {"storagePath": storage, "threads": threads, "logLevel": "error"},
            },
        )
        self.notify("initialized", {})

    def _reader(self):
        out = self.p.stdout
        while True:
            line = out.readline()
            if not line:
                return
            n = 0
            while line.strip():
                if line.lower().startswith(b"content-length:"):
                    n = int(line.split(b":")[1])
                line = out.readline()
            self.q.put(json.loads(out.read(n)))

    def send(self, msg):
        b = json.dumps(msg).encode()
        self.p.stdin.write(b"Content-Length: %d\r\n\r\n" % len(b) + b)
        self.p.stdin.flush()

    def notify(self, method, params):
        self.send({"jsonrpc": "2.0", "method": method, "params": params})

    def request(self, method, params):
        self.id += 1
        rid = self.id
        self.send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        while True:
            m = self.q.get(timeout=600)
            if m.get("id") == rid and "method" not in m:
                return m.get("result")

    def wait_ready(self):
        seen_indexing = False
        while True:
            m = self.q.get(timeout=1800)
            if m.get("method") == "cNavLite/status":
                st = m["params"]["state"]
                if st == "indexing":
                    seen_indexing = True
                elif st == "ready" and seen_indexing:
                    return time.perf_counter() - self.t0

    def proc_status(self):
        vals = {}
        try:
            with open(f"/proc/{self.p.pid}/status") as f:
                for line in f:
                    k, _, v = line.partition(":")
                    if k in ("VmRSS", "VmHWM"):
                        vals[k] = int(v.split()[0]) / 1024.0
        except OSError:
            pass
        return vals

    def cpu_seconds(self):
        try:
            with open(f"/proc/{self.p.pid}/stat") as f:
                parts = f.read().rsplit(")", 1)[1].split()
            return (int(parts[11]) + int(parts[12])) / os.sysconf("SC_CLK_TCK")
        except OSError:
            return float("nan")

    def shutdown(self):
        self.request("shutdown", None)
        self.notify("exit", None)
        self.p.wait(timeout=60)


def pick_queries(repo, n, rnd):
    files = []
    for root, _, fs in os.walk(repo):
        for f in fs:
            if f.endswith(".c"):
                files.append(os.path.join(root, f))
    rnd.shuffle(files)
    qs = []
    for path in files[: max(1, n // 5)]:
        data = open(path, "rb").read()
        text = data.decode("utf-8", "replace")
        lines = text.split("\n")
        cands = []
        for li, line in enumerate(lines):
            if line.lstrip().startswith(("#", "/*", "//")):
                continue
            for m in IDENT.finditer(line.encode()):
                cands.append((li, m.start() + 1))
        rnd.shuffle(cands)
        for li, col in cands[:5]:
            qs.append((path, text, li, col))
    return qs[:n]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("repo")
    ap.add_argument("--server", default=os.path.join(os.path.dirname(__file__), "..", "server", "target", "release", "c-nav-lite-server"))
    ap.add_argument("--threads", type=int, default=2)
    ap.add_argument("--queries", type=int, default=1000)
    ap.add_argument("--json", help="write raw results here")
    ap.add_argument("--keep-cache", help="copy the cache file here (for analysis)")
    args = ap.parse_args()
    rnd = random.Random(7)
    storage = tempfile.mkdtemp(prefix="cnav-bench-")
    res = {}
    try:
        files = sum(len(f) for _, _, f in os.walk(args.repo))
        size = sum(os.path.getsize(os.path.join(r, x)) for r, _, fs in os.walk(args.repo) for x in fs)
        biggest = max(os.path.getsize(os.path.join(r, x)) for r, _, fs in os.walk(args.repo) for x in fs)
        res["repo"] = {"files": files, "mb": round(size / 2**20), "largest_mb": round(biggest / 2**20, 1)}

        # 1. Cold indexing
        lsp = Lsp(args.server, args.repo, storage, args.threads)
        cpu0 = lsp.cpu_seconds()
        res["index_s"] = round(lsp.wait_ready(), 2)
        res["index_cpu_s"] = round(lsp.cpu_seconds() - cpu0, 1)
        stats = lsp.request("cNavLite/stats", None)
        res["symbols"] = stats["symbols"]
        res["index_bytes_mb"] = round(stats["indexBytes"] / 2**20)
        res["index_breakdown_mb"] = {
            k: round(stats.get(k + "Bytes", 0) / 2**20) for k in ("symbol", "name", "file")
        }
        time.sleep(3)  # let the first cache write happen
        st = lsp.proc_status()
        res["peak_rss_mb"] = round(st.get("VmHWM", float("nan")))
        # Idle CPU
        c1 = lsp.cpu_seconds()
        time.sleep(5)
        res["idle_cpu_pct"] = round((lsp.cpu_seconds() - c1) / 5 * 100, 2)
        res["idle_rss_mb"] = round(lsp.proc_status().get("VmRSS", float("nan")))

        # 2. Definition latency
        qs = pick_queries(args.repo, args.queries, rnd)
        opened = {}
        lat = []
        found = 0
        for path, text, li, col in qs:
            u = uri(path)
            if u not in opened:
                lsp.notify("textDocument/didOpen", {"textDocument": {"uri": u, "languageId": "c", "version": 1, "text": text}})
                opened[u] = True
                # Like an editor with at most 20 tabs: close the oldest.
                while len(opened) > 20:
                    old = next(iter(opened))
                    del opened[old]
                    lsp.notify("textDocument/didClose", {"textDocument": {"uri": old}})
            t = time.perf_counter()
            r = lsp.request("textDocument/definition", {"textDocument": {"uri": u}, "position": {"line": li, "character": col}})
            lat.append((time.perf_counter() - t) * 1000)
            if r:
                found += 1
        lat.sort()
        res["definition"] = {
            "queries": len(lat),
            "with_result": found,
            "p50_ms": round(statistics.median(lat), 2),
            "p95_ms": round(lat[int(len(lat) * 0.95) - 1], 2),
            "max_ms": round(lat[-1], 2),
        }
        # Hover and call hierarchy on the same positions (second pass).
        def pct(v):
            v.sort()
            return {"queries": len(v), "p50_ms": round(statistics.median(v), 2),
                    "p95_ms": round(v[int(len(v) * 0.95) - 1], 2), "max_ms": round(v[-1], 2)}
        hov, chl, with_hover, with_items = [], [], 0, 0
        for path, text, li, col in qs[:400]:
            u = uri(path)
            if u not in opened:
                lsp.notify("textDocument/didOpen", {"textDocument": {"uri": u, "languageId": "c", "version": 1, "text": text}})
                opened[u] = True
                while len(opened) > 20:
                    old = next(iter(opened))
                    del opened[old]
                    lsp.notify("textDocument/didClose", {"textDocument": {"uri": old}})
            pos = {"textDocument": {"uri": u}, "position": {"line": li, "character": col}}
            t = time.perf_counter()
            h = lsp.request("textDocument/hover", pos)
            hov.append((time.perf_counter() - t) * 1000)
            with_hover += 1 if h else 0
            t = time.perf_counter()
            items = lsp.request("textDocument/prepareCallHierarchy", pos)
            if items:
                with_items += 1
                lsp.request("callHierarchy/incomingCalls", {"item": items[0]})
                lsp.request("callHierarchy/outgoingCalls", {"item": items[0]})
            chl.append((time.perf_counter() - t) * 1000)
        res["hover"] = dict(pct(hov), with_result=with_hover)
        res["call_hierarchy"] = dict(pct(chl), with_items=with_items)
        # register-field query in a big header context
        ws_t = time.perf_counter()
        lsp.request("workspace/symbol", {"query": "Func1"})
        res["workspace_symbol_ms"] = round((time.perf_counter() - ws_t) * 1000, 1)
        res["rss_after_queries_mb"] = round(lsp.proc_status().get("VmRSS", float("nan")))
        lsp.shutdown()
        cache_file = os.path.join(storage, "c-nav-lite.index")
        res["cache_mb"] = round(os.path.getsize(cache_file) / 2**20, 1)
        if args.keep_cache:
            shutil.copyfile(cache_file, args.keep_cache)

        # 3. Warm start from cache
        lsp = Lsp(args.server, args.repo, storage, args.threads)
        res["warm_start_s"] = round(lsp.wait_ready(), 2)
        stats = lsp.request("cNavLite/stats", None)
        res["cache_load_ms"] = stats.get("cacheLoadMs")
        time.sleep(1)
        res["warm_idle_rss_mb"] = round(lsp.proc_status().get("VmRSS", float("nan")))
        res["warm_peak_rss_mb"] = round(lsp.proc_status().get("VmHWM", float("nan")))
        lsp.shutdown()
    finally:
        shutil.rmtree(storage, ignore_errors=True)
    print(json.dumps(res, indent=2))
    if args.json:
        with open(args.json, "w") as f:
            json.dump(res, f, indent=2)


if __name__ == "__main__":
    sys.exit(main())
