#!/usr/bin/env python3
"""Compare the C Nav Lite index with an independent, much simpler scan.

The scan below shares no code and no idea with the server (no syntax tree):
it removes comments, strings and preprocessor lines, then walks the tokens
counting braces. It reads the sources only; nothing is written.

Usage:
  (cd server && cargo build --release --example dump)
  python3 scripts/accuracy.py DIR [--dump PATH] [--ext h,c] [--keywords A,B]
                              [--show 20] [--kinds enumconst,typedef,...]

"missing" = found by the scan, not in the index (same file, same name, same
kind). "extra" = in the index, not found by the scan. Both lists need a look
by a human: the scan is naive as well.
"""
import argparse
import collections
import multiprocessing
import os
import re
import subprocess
import sys

TOKEN = re.compile(r"[A-Za-z_]\w*|\d[\w.]*|\S")
IDENT = re.compile(r"[A-Za-z_]\w*\Z")
KEYWORDS = set(
    "auto break case char const continue default do double else enum extern float for goto if "
    "inline int long register restrict return short signed sizeof static struct switch typedef "
    "union unsigned void volatile while _Bool _Alignas _Atomic _Noreturn _Static_assert "
    "__inline __inline__ __asm __asm__ asm __volatile__ __extension__ __attribute__ __attribute "
    "__restrict __declspec bool".split()
)


def clean(text):
    """Blank comments and literals; return (code, directives [(line, text)])."""
    out = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if c == "/" and text[i + 1 : i + 2] == "*":
            j = text.find("*/", i + 2)
            j = n if j < 0 else j + 2
            out.append("".join("\n" if x == "\n" else " " for x in text[i:j]))
            i = j
        elif c == "/" and text[i + 1 : i + 2] == "/":
            j = i
            while j < n and not (text[j] == "\n" and text[j - 1] != "\\"):
                j += 1
            out.append("".join("\n" if x == "\n" else " " for x in text[i:j]))
            i = j
        elif c in "\"'":
            j = i + 1
            while j < n and text[j] != c and text[j] != "\n":
                j += 2 if text[j] == "\\" else 1
            j = min(j + (1 if j < n and text[j : j + 1] == c else 0), n)
            out.append('"' + " " * (j - i - 1) if c == '"' else "0" + " " * (j - i - 1))
            i = j
        else:
            out.append(c)
            i += 1
    lines = "".join(out).split("\n")
    code, directives, cont = [], [], False
    for no, l in enumerate(lines, 1):
        if cont or l.lstrip().startswith("#"):
            directives.append((no, l, cont))
            cont = l.rstrip().endswith("\\")
            code.append("")
        else:
            code.append(l)
    return code, directives


def first_branches(directives, nlines):
    """Lines inside `#else` / `#elif` branches and `#if 0`: their braces would
    be counted twice, so the scan skips them (and only them)."""
    skip = [False] * (nlines + 2)
    stack = []
    marks = {no: l.strip() for no, l, cont in directives if not cont}
    active = 0
    for no in range(1, nlines + 1):
        d = marks.get(no)
        if d:
            w = re.match(r"#\s*(\w+)\s*(.*)", d)
            k = w.group(1) if w else ""
            if k in ("if", "ifdef", "ifndef"):
                zero = k == "if" and w.group(2).strip() == "0"
                stack.append(zero)
                active += zero
            elif k in ("else", "elif") and stack:
                if not stack[-1]:
                    stack[-1] = True
                    active += 1
            elif k == "endif" and stack:
                active -= stack.pop()
        skip[no] = active > 0
    return skip


def scan(text):
    """Set of (kind, name) plus the set of names seen in skipped branches."""
    code, directives = clean(text)
    found = {}
    skip = first_branches(directives, len(code))

    def add(kind, name, line):
        if IDENT.match(name) and name not in KEYWORDS:
            found.setdefault((kind, name), line)

    for no, l, cont in directives:
        m = None if cont else re.match(r"\s*#\s*define\s+([A-Za-z_]\w*)", l)
        if m:
            add("macro", m.group(1), no)
    toks = []
    for no, l in enumerate(code, 1):
        if not skip[no]:
            toks += [(t, no) for t in TOKEN.findall(l)]
    # Linkage blocks are transparent.
    clean_toks, i = [], 0
    while i < len(toks):
        if toks[i][0] == "extern" and i + 2 < len(toks) and toks[i + 1][0] == '"' and toks[i + 2][0] == "{":
            i += 3
            continue
        clean_toks.append(toks[i])
        i += 1
    statements(clean_toks, add)
    return found


def match_close(t, i, o, c):
    d = 0
    for j in range(i, len(t)):
        if t[j][0] == o:
            d += 1
        elif t[j][0] == c:
            d -= 1
            if d == 0:
                return j
    return len(t) - 1


def statements(t, add):
    i, n = 0, len(t)
    start = 0
    while i < n:
        w = t[i][0]
        if w == "{":
            j = match_close(t, i, "{", "}")
            head = t[start:i]
            if is_function(head):
                function(head, add, True)
                start = i = j + 1
                continue
            body(head, t[i + 1 : j], add)
            i = j + 1
            continue
        if w == "}":
            start = i = i + 1
            continue
        if w == "(":
            i = match_close(t, i, "(", ")") + 1
            continue
        if w == ";":
            declaration(t[start:i], add)
            start = i + 1
        i += 1


def strip_braces(t):
    out, d = [], 0
    for x in t:
        if x[0] == "{":
            d += 1
        elif x[0] == "}":
            d -= 1
            out.append(("{}", x[1]))
        elif d == 0:
            out.append(x)
    return out


def is_function(head):
    return bool(head) and head[-1][0] == ")" and not any(x[0] == "=" for x in head)


def function(head, add, define):
    # name = identifier before the first top-level "(" that follows a type
    for k, x in enumerate(head):
        if x[0] == "(":
            if k >= 2 and IDENT.match(head[k - 1][0]) and head[k - 1][0] not in KEYWORDS:
                add("funcdef" if define else "proto", head[k - 1][0], head[k - 1][1])
            return


def body(head, inner, add):
    words = [x[0] for x in head]
    if any(w == "=" for w in words):
        return  # initializer
    for k in range(len(words) - 1, -1, -1):
        if words[k] == "enum":
            if k + 1 < len(words):
                add("tag", words[-1], head[-1][1])
            start = 0
            d = 0
            for m in range(len(inner) + 1):
                w = inner[m][0] if m < len(inner) else ","
                if w in "({[":
                    d += 1
                elif w in ")}]":
                    d -= 1
                elif w == "," and (d == 0 or m == len(inner)):
                    if start < m:
                        add("enumconst", *inner[start])
                    start = m + 1
            return
        if words[k] in ("struct", "union"):
            if k + 1 < len(words):
                add("tag", words[-1], head[-1][1])
            members(inner, add)
            return


def members(t, add):
    i, start = 0, 0
    while i < len(t):
        w = t[i][0]
        if w == "{":
            j = match_close(t, i, "{", "}")
            body(t[start:i], t[i + 1 : j], add)
            i = j + 1
            continue
        if w == ";":
            for name, line in declarators(strip_braces(t[start:i])):
                add("field", name, line)
            start = i + 1
        i += 1


def declarators(t):
    """Names declared by `type a, *b[3], (*f)(int) : 4`."""
    out, d, part = [], 0, []
    parts = [part]
    for x in t:
        if x[0] in "([":
            d += 1
        if x[0] == "," and d == 0:
            part = []
            parts.append(part)
        else:
            part.append(x)
        if x[0] in ")]":
            d -= 1
    for p in parts:
        words = [x[0] for x in p]
        for k in range(len(words) - 2):
            if words[k] == "(" and words[k + 1] == "*":
                m = k + 1
                while m < len(words) and (words[m] == "*" or words[m] in KEYWORDS):
                    m += 1
                if m < len(words) and IDENT.match(words[m]):
                    out.append(p[m])
                break
        else:
            last = None
            for k, w in enumerate(words):
                if w in ("[", ":", "=", "__attribute__", "("):
                    break
                if IDENT.match(w) and w not in KEYWORDS:
                    last = p[k]
            if last and (len(p) > 1 or len(parts) > 1):
                out.append(last)
    return out


def declaration(t, add):
    if not t:
        return
    words = [x[0] for x in t]
    if "typedef" in words[:3]:
        for name, line in declarators(strip_braces(t[words.index("typedef") + 1 :])):
            add("typedef", name, line)
        return
    flat = strip_braces(t)
    fw = [x[0] for x in flat]
    if fw[-1] == ")" and "=" not in fw and "{}" not in fw:
        function(flat, add, False)


KIND = {
    "Macro": "macro",
    "MacroFn": "macro",
    "EnumConst": "enumconst",
    "Typedef": "typedef",
    "Struct": "tag",
    "Union": "tag",
    "Enum": "tag",
    "Field": "field",
}


def scan_file(f):
    with open(f, encoding="latin-1", newline=None) as h:
        return f, scan(h.read())


def run_dump(cmd, files):
    r = subprocess.run(cmd, input="\n".join(files), capture_output=True, encoding="latin-1", check=True)
    return r.stdout


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dir")
    here = os.path.dirname(os.path.abspath(__file__))
    ap.add_argument("--dump", default=os.path.join(here, "..", "server", "target", "release", "examples", "dump"))
    ap.add_argument("--ext", default="h,c")
    ap.add_argument("--keywords", default="")
    ap.add_argument("--show", type=int, default=20)
    ap.add_argument("--kinds", default="")
    args = ap.parse_args()
    exts = tuple("." + e for e in args.ext.split(","))
    files = sorted(
        os.path.join(r, f) for r, _, fs in os.walk(args.dir) for f in fs if f.lower().endswith(exts)
    )
    kw = [k for k in args.keywords.split(",") if k]
    jobs = os.cpu_count() or 1
    with multiprocessing.Pool(jobs) as pool:
        truths = dict(pool.imap_unordered(scan_file, files, chunksize=8))
        dumps = pool.starmap(run_dump, [([args.dump, *kw], files[k::jobs]) for k in range(jobs)])
    index = collections.defaultdict(dict)
    for l in "".join(dumps).split("\n"):
        if not l:
            continue
        path, kind, d, name, *rest = l.split("\t")
        k = KIND.get(kind)
        if kind == "Function":
            k = "funcdef" if d == "1" else "proto"
        if kind in ("Struct", "Union", "Enum") and d == "0":
            continue
        if k:
            index[path].setdefault((k, name), int(rest[2]))
    total, missing, extra = collections.Counter(), collections.defaultdict(list), collections.defaultdict(list)
    bad_files = set()
    wanted = set(filter(None, args.kinds.split(",")))
    for f in files:
        truth = truths[f]
        have = index[f]
        for (k, name), line in truth.items():
            total[k] += 1
            if (k, name) not in have:
                missing[k].append((f, line, name))
                bad_files.add(f)
        for (k, name), line in have.items():
            if (k, name) not in truth:
                extra[k].append((f, line, name))
    print(f"{len(files)} files, {len(bad_files)} with missing names")
    print(f"{'kind':10} {'scan':>8} {'missing':>8} {'extra':>8}")
    for k in ("macro", "enumconst", "typedef", "tag", "field", "funcdef", "proto"):
        print(f"{k:10} {total[k]:8} {len(missing[k]):8} {len(extra[k]):8}")
    for title, table in (("missing", missing), ("extra", extra)):
        for k, v in table.items():
            if wanted and k not in wanted:
                continue
            for f, line, name in v[: args.show]:
                print(f"{title}\t{k}\t{name}\t{os.path.relpath(f, args.dir)}:{line}")


if __name__ == "__main__":
    sys.exit(main())
