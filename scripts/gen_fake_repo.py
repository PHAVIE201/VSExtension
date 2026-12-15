#!/usr/bin/env python3
"""Generate a large, fake embedded C repository for benchmarking C Nav Lite.

Everything is synthetic (no proprietary content). Default shape mirrors the
target workload: ~5,000 files, ~500 MB in total, a few register headers of
20-50 MB with nested register structs / unions / bitfields and thousands of
macros, plus driver-like modules that use them.

Usage:
  python3 scripts/gen_fake_repo.py OUT_DIR [--modules 2495] [--scale 1.0] [--calls 0]

--calls N adds N function calls to every generated function body (the
default repository has none; N=3 gives a call-heavy variant for measuring
the call hierarchy index).
"""
import argparse
import os
import random

HUGE_HEADERS_MB = [20, 30, 40, 50, 30]


def reg_header(path, idx, target_mb, rnd):
    """Renesas-iodefine-like register header of about target_mb MB."""
    target = int(target_mb * 1024 * 1024)
    out = []
    size = 0
    guard = f"IODEFINE_{idx}_H"
    head = f"#ifndef {guard}\n#define {guard}\n#include \"types.h\"\n/* Synthetic register definitions #{idx}. */\n"
    out.append(head)
    size += len(head)
    p = 0
    while size < target:
        name = f"st_h{idx}_p{p}"
        regs = []
        nregs = rnd.randint(8, 24)
        for r in range(nregs):
            bits = []
            used = 0
            b = 0
            while used < 32:
                w = min(rnd.choice([1, 1, 1, 2, 3, 4, 8]), 32 - used)
                if rnd.random() < 0.15:
                    bits.append(f"            uint32 :{w};\n")
                else:
                    bits.append(f"            uint32 B{b}_R{r}:{w};\n")
                    b += 1
                used += w
            regs.append(
                "    union\n    {\n        uint32 UINT32;\n"
                "        struct\n        {\n            uint16 L;\n            uint16 H;\n        } UINT16;\n"
                "        struct\n        {\n" + "".join(bits) + f"        }} BIT;\n    }} R{r};\n"
            )
        block = [f"struct {name}\n{{\n", *regs, "};\n"]
        base = 0xF0000000 + p * 0x1000
        block.append(f"#define H{idx}P{p} (*(volatile struct {name} *)0x{base:08X}uL)\n")
        for r in range(nregs):
            block.append(f"#define H{idx}P{p}R{r} H{idx}P{p}.R{r}.UINT32\n")
            for k in range(rnd.randint(2, 6)):
                block.append(f"#define H{idx}P{p}_R{r}_MSK{k} (0x{1 << k:08X}uL)\n")
        text = "".join(block)
        out.append(text)
        size += len(text)
        p += 1
    out.append(f"#endif /* {guard} */\n")
    with open(path, "w", newline="\n") as f:
        f.write("".join(out))
    return p


def module_files(m, nmods, periphs, rnd, c_kb, h_kb, calls=0):
    mod = f"Mod{m:04d}"
    h = [f"#ifndef {mod.upper()}_H\n#define {mod.upper()}_H\n#include \"types.h\"\n"]
    h.append(f"#define {mod.upper()}_MAX_CH {rnd.randint(1, 16)}u\n")
    h.append(f"typedef struct {mod}_Cfg_tag\n{{\n    uint32 id;\n    uint8 mode;\n    uint16 timeout;\n    struct {{ uint32 tx; uint32 rx; uint32 err; }} cnt;\n}} {mod}_CfgType;\n")
    h.append(f"typedef enum\n{{\n    {mod.upper()}_IDLE = 0,\n    {mod.upper()}_BUSY,\n    {mod.upper()}_ERROR\n}} {mod}_StateType;\n")
    h.append(f"extern {mod}_CfgType {mod}_Cfg[{mod.upper()}_MAX_CH];\n")
    nfun = 0
    funcs = []
    size_h = sum(len(x) for x in h)
    while size_h < h_kb * 1024:
        fn = f"{mod}_Func{nfun}"
        funcs.append(fn)
        line = f"uint32 {fn}(uint8 ch, const {mod}_CfgType *cfg);\n#define {mod.upper()}_F{nfun}_LIMIT ({nfun}u * 4u)\n"
        h.append(line)
        size_h += len(line)
        nfun += 1
    h.append("#endif\n")

    c = [f"#include \"{mod.lower()}.h\"\n#include \"iodefine_{rnd.randrange(len(periphs))}.h\"\n"]
    c.append(f"{mod}_CfgType {mod}_Cfg[{mod.upper()}_MAX_CH];\nstatic {mod}_StateType {mod}_State;\nstatic uint32 counter;\n")
    size_c = sum(len(x) for x in c)
    k = 0
    while size_c < c_kb * 1024:
        fn = funcs[k % len(funcs)] if k < len(funcs) else f"{mod}_Helper{k}"
        hidx = rnd.randrange(len(periphs))
        pidx = rnd.randrange(periphs[hidx])
        other = f"Mod{rnd.randrange(nmods):04d}_Func0"
        extra = "".join(
            f"    counter += Mod{rnd.randrange(nmods):04d}_Func{rnd.randrange(2)}(ch, NULL_PTR);\n"
            if j % 2 == 0 or not funcs else f"    counter += {funcs[rnd.randrange(len(funcs))]}(ch, cfg);\n"
            for j in range(calls)
        )
        body = (
            f"uint32 {fn}(uint8 ch, const {mod}_CfgType *cfg)\n{{\n"
            f"    uint32 counter = 0u;\n    uint32 i;\n    {mod}_CfgType *p = &{mod}_Cfg[ch];\n"
            f"    for (i = 0u; i < {mod.upper()}_MAX_CH; i++)\n    {{\n"
            f"        counter += cfg->cnt.tx + p->cnt.rx;\n"
            f"        H{hidx}P{pidx}.R0.BIT.B0_R0 = (uint32)(i & 1u);\n"
            f"        p->cnt.err = H{hidx}P{pidx}R1;\n    }}\n"
            f"    if ({mod}_State == {mod.upper()}_ERROR)\n    {{\n        counter = 0u; /* reset */\n    }}\n"
            f"    (void){other};\n{extra}"
            f"    return counter + p->timeout;\n}}\n\n"
        )
        c.append(body)
        size_c += len(body)
        k += 1
    return "".join(h), "".join(c)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("--modules", type=int, default=2495)
    ap.add_argument("--scale", type=float, default=1.0, help="scale huge headers and module sizes")
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--calls", type=int, default=0, help="function calls added to every function body")
    args = ap.parse_args()
    rnd = random.Random(args.seed)
    os.makedirs(os.path.join(args.out, "include"), exist_ok=True)
    with open(os.path.join(args.out, "include", "types.h"), "w", newline="\n") as f:
        f.write("#ifndef TYPES_H\n#define TYPES_H\ntypedef unsigned char uint8;\ntypedef unsigned short uint16;\ntypedef unsigned long uint32;\n#endif\n")
    periphs = []
    for i, mb in enumerate(HUGE_HEADERS_MB):
        periphs.append(reg_header(os.path.join(args.out, "include", f"iodefine_{i}.h"), i, mb * args.scale, rnd))
    for m in range(args.modules):
        d = os.path.join(args.out, "src", f"grp{m // 50:02d}", f"mod{m:04d}")
        os.makedirs(d, exist_ok=True)
        h, c = module_files(m, args.modules, periphs, rnd, c_kb=100 * args.scale, h_kb=30 * args.scale, calls=args.calls)
        with open(os.path.join(d, f"mod{m:04d}.h"), "w", newline="\n") as f:
            f.write(h)
        with open(os.path.join(d, f"mod{m:04d}.c"), "w", newline="\n") as f:
            f.write(c)
    tdir = os.path.join(args.out, "tests")
    os.makedirs(tdir, exist_ok=True)
    for t in range(4):
        with open(os.path.join(tdir, f"stub{t}.c"), "w", newline="\n") as f:
            f.write(f"#include \"mod{t:04d}.h\"\nuint32 Mod{t:04d}_Func0(uint8 ch, const Mod{t:04d}_CfgType *cfg) {{ (void)ch; (void)cfg; return 0u; }}\n")
    total = 0
    count = 0
    for root, _, files in os.walk(args.out):
        for fn in files:
            total += os.path.getsize(os.path.join(root, fn))
            count += 1
    print(f"generated {count} files, {total / (1024 * 1024):.0f} MB in {args.out}")


if __name__ == "__main__":
    main()
