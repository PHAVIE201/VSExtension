// Everything that can be observed about a folder without changing it.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { lstatSync, readdirSync, readFileSync, readlinkSync } from "node:fs";
import { join } from "node:path";

function entry(path, st) {
  const e = {
    type: st.isDirectory() ? "dir" : st.isSymbolicLink() ? "link" : "file",
    mode: st.mode.toString(8),
    size: st.isDirectory() ? "-" : String(st.size),
    owner: `${st.uid}:${st.gid}`,
    links: String(st.nlink),
    // A file that was replaced has another id.
    id: String(st.ino),
    mtime: String(st.mtimeNs),
    // Changes with every write, rename, chmod and timestamp change.
    ctime: String(st.ctimeNs),
    birthtime: String(st.birthtimeNs),
  };
  if (e.type === "link") {
    e.target = readlinkSync(path);
  } else if (e.type === "file") {
    e.sha256 = createHash("sha256").update(readFileSync(path)).digest("hex");
  }
  return e;
}

export function snapshot(root) {
  const out = {};
  const walk = (dir, rel) => {
    out[rel || "."] = entry(dir, lstatSync(dir, { bigint: true }));
    for (const name of readdirSync(dir).sort()) {
      const [path, r] = [join(dir, name), rel ? `${rel}/${name}` : name];
      const st = lstatSync(path, { bigint: true });
      if (st.isDirectory()) {
        walk(path, r);
      } else {
        out[r] = entry(path, st);
      }
    }
  };
  walk(root, "");
  if (process.platform === "win32") {
    // Read-only, hidden, system, archive, ...
    const r = spawnSync("attrib.exe", [join(root, "*"), "/s", "/d"], { encoding: "utf8" });
    out["(attributes)"] = { text: r.stdout };
  }
  return out;
}

/** Differences as readable lines; empty if the snapshots are identical. */
export function compare(before, after) {
  const lines = [];
  for (const k of new Set([...Object.keys(before), ...Object.keys(after)])) {
    const [a, b] = [before[k], after[k]];
    if (!a) {
      lines.push(`created: ${k}`);
    } else if (!b) {
      lines.push(`deleted: ${k}`);
    } else {
      for (const f of new Set([...Object.keys(a), ...Object.keys(b)])) {
        if (a[f] !== b[f]) {
          lines.push(`${k}: ${f} ${a[f]} -> ${b[f]}`);
        }
      }
    }
  }
  return lines;
}
