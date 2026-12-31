// The client's only write: removing the cache file. Run with `node --test`.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";
import { buildSync } from "esbuild";

const src = join(dirname(fileURLToPath(import.meta.url)), "..", "src", "storage.ts");
const js = buildSync({ entryPoints: [src], bundle: true, write: false, format: "esm", platform: "node" }).outputFiles[0].text;
const { CACHE_FILE, removeCache } = await import(`data:text/javascript;base64,${Buffer.from(js).toString("base64")}`);

const tmp = realpathSync(mkdtempSync(join(tmpdir(), "c-nav-lite-")));
after(() => rmSync(tmp, { recursive: true, force: true }));

function folder(...parts) {
  const dir = join(tmp, ...parts);
  mkdirSync(dir, { recursive: true });
  return dir;
}

test("removes the cache file and nothing else", () => {
  const [ws, storage] = [folder("a", "ws"), folder("a", "storage")];
  writeFileSync(join(storage, CACHE_FILE), "x");
  writeFileSync(join(storage, "other"), "x");
  assert.equal(removeCache(storage, [ws]), true);
  assert.deepEqual(readdirSync(storage), ["other"]);
  assert.equal(removeCache(storage, [ws]), false);
  assert.equal(removeCache(join(tmp, "missing"), [ws]), false);
});

test("refuses a storage folder inside a workspace folder", () => {
  const ws = folder("b", "ws");
  const storage = folder("b", "ws", "..storage");
  writeFileSync(join(storage, CACHE_FILE), "x");
  assert.equal(removeCache(storage, [folder("b", "other"), ws]), false);
  assert.equal(removeCache(storage, [storage]), false);
  assert.equal(removeCache(join(ws, "..", "ws", "..storage"), [ws]), false);
  if (process.platform === "win32") {
    assert.equal(removeCache(storage.toUpperCase(), [ws]), false);
  }
  // A workspace folder that cannot be resolved: not safe to tell.
  assert.equal(removeCache(storage, [join(tmp, "b", "gone")]), false);
  assert.ok(existsSync(join(storage, CACHE_FILE)));
});

test("does not follow links", () => {
  const ws = folder("c", "ws");
  const inside = folder("c", "ws", "storage");
  writeFileSync(join(inside, CACHE_FILE), "x");
  const link = join(tmp, "c", "link");
  symlinkSync(inside, link, "junction");
  assert.equal(removeCache(link, [ws]), false);
  if (process.platform !== "win32") {
    const storage = folder("c", "storage");
    symlinkSync(join(inside, CACHE_FILE), join(storage, CACHE_FILE));
    assert.equal(removeCache(storage, [ws]), false);
  }
  assert.ok(existsSync(join(inside, CACHE_FILE)));
});
