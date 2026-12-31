// End-to-end tests in a real VS Code, on throw-away workspaces.
//
//   node test/e2e/run.mjs [extension folder] [suite...]
//
// The extension folder must contain bin/ and out/ (default: this one; CI uses
// the unpacked VSIX). VSCODE_BIN: an installed VS Code instead of a
// download. VSCODE_VERSION: the version to download (default: stable).
import { spawn, spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { compare, snapshot } from "./snapshot.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const extension = resolve(process.argv[2] ?? join(here, "..", ".."));
const chosen = process.argv.slice(3);
const TIMEOUT_MS = 240_000;

/** Self-written sources that use every kind of symbol. */
const FILES = {
  "app/main.c": `#include "driver.h"
#include "../inc/regs.h"

static int counter;

int main(void)
{
    drv_config_t cfg = { .channel = 1 };
    if (drv_open(&cfg) != DRV_OK) {
        return DRV_ERR_BUSY;
    }
    REG_UART->CTRL.BIT.ENABLE = 1u;
    counter = DRV_MAX(counter, LIMIT);
    return counter;
}
`,
  "app/driver.h": `#ifndef DRIVER_H
#define DRIVER_H
#define DRV_HEADER DRV_CPP_HEADER
#define LIMIT 10
#define DRV_MAX(a, b) ((a) > (b) ? (a) : (b))
DRV_HEADER
/** Result of a call. */
typedef enum e_drv_err { DRV_OK = 0, DRV_ERR_BUSY = 1 } drv_err_t;
typedef struct st_drv_config { int channel; } drv_config_t;
/** Opens the driver. */
drv_err_t drv_open(drv_config_t const * p_cfg);
#endif
`,
  "app/driver.c": `#include "driver.h"

/* \u00e4\u00f6 */
static int check(drv_config_t const * p_cfg) { return p_cfg->channel; }

drv_err_t drv_open(drv_config_t const * p_cfg)
{
    return check(p_cfg) ? DRV_OK : DRV_ERR_BUSY;
}
`,
  "inc/regs.h": `typedef struct { union { unsigned WORD; struct { unsigned ENABLE : 1; } BIT; } CTRL; } uart_t;\r\n#define REG_UART ((volatile uart_t *) 0x40001000u)\r\n`,
  "app/shell.cpp": `class Shell {\npublic:\n  int run(int n);\n};\nint Shell::run(int n) { return n; }\n`,
  "build/generated.c": "int generated;\n",
  "ignored/skipped.c": "int skipped;\n",
  ".gitignore": "ignored/\n",
  ".hidden/secret.c": "int hidden;\n",
  "tmp/~temp.c.swp": "binary\0data",
  "docs/readme.txt": "no code\n",
};

function makeWorkspace(root, name, settings) {
  const ws = join(root, name);
  const all = { ...FILES, ".vscode/settings.json": JSON.stringify(settings, null, 2) + "\n" };
  for (let i = 0; i < 300; i++) {
    all[`gen/unit_${i}.c`] = `int unit_${i}_run(int x)\n{\n    return x + ${i};\n}\n`;
  }
  for (const [rel, text] of Object.entries(all)) {
    mkdirSync(dirname(join(ws, rel)), { recursive: true });
    writeFileSync(join(ws, rel), text);
  }
  chmodSync(join(ws, "app/driver.c"), 0o444);
  if (process.platform !== "win32") {
    writeFileSync(join(root, "outside.c"), "int outside_symbol;\n");
    symlinkSync(join(root, "outside.c"), join(ws, "app", "link.c"));
  }
  const git = (...args) => {
    const id = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "core.autocrlf=false", "-c", "gc.auto=0"];
    const r = spawnSync("git", [...id, ...args], { cwd: ws, encoding: "utf8" });
    if (r.status !== 0) {
      throw new Error(`git ${args.join(" ")}: ${r.stderr}`);
    }
  };
  git("init", "-q");
  git("add", "-A");
  git("commit", "-q", "-m", "test");
  return ws;
}

async function vscode() {
  if (process.env.VSCODE_BIN) {
    return process.env.VSCODE_BIN;
  }
  const { downloadAndUnzipVSCode } = await import("@vscode/test-electron");
  return downloadAndUnzipVSCode({
    version: process.env.VSCODE_VERSION ?? "stable",
    cachePath: join(tmpdir(), "c-nav-lite-vscode"),
  });
}

/** Run one suite; returns the lines it printed. */
function runVsCode(bin, suite, ws, profile) {
  const args = [
    ws,
    `--extensionDevelopmentPath=${extension}`,
    `--extensionTestsPath=${join(here, "suites.cjs")}`,
    `--user-data-dir=${join(profile, "user")}`,
    `--extensions-dir=${join(profile, "extensions")}`,
    "--disable-workspace-trust",
    "--disable-updates",
    "--disable-gpu",
    "--skip-welcome",
    "--skip-release-notes",
    "--no-sandbox",
  ];
  const env = { ...process.env, C_NAV_LITE_SUITE: suite, C_NAV_LITE_ROOT: dirname(ws) };
  if (process.platform !== "win32") {
    env.HOME = profile; // VS Code also creates folders in the home folder
  }
  delete env.ELECTRON_RUN_AS_NODE;
  return new Promise((done) => {
    let text = "";
    const child = spawn(bin, args, { env, stdio: ["ignore", "pipe", "pipe"] });
    const timer = setTimeout(() => {
      text += "\nTIMEOUT\n";
      child.kill("SIGKILL");
    }, TIMEOUT_MS);
    child.stdout.on("data", (d) => (text += d));
    child.stderr.on("data", (d) => (text += d));
    child.on("close", (code) => {
      clearTimeout(timer);
      done({ code, text });
    });
  });
}

/** Files the extension keeps in the profile, below its own folder. */
function stored(profile) {
  const base = join(profile, "user", "User");
  return readdirSync(base, { recursive: true, withFileTypes: true })
    .filter((e) => e.isFile())
    .map((e) => relative(base, join(e.parentPath ?? e.path, e.name)))
    .filter((f) => /phavie201\.c-nav-lite/i.test(f))
    .map((f) => f.replace(/^.*phavie201\.c-nav-lite[\\/]/i, ""));
}

const suites = [
  // The workspace must not change at all.
  { name: "readonly", unchanged: true },
  // The test itself changes files; the index must follow.
  { name: "updates", unchanged: false },
].filter((s) => chosen.length === 0 || chosen.includes(s.name));

const tmp = realpathSync(mkdtempSync(join(tmpdir(), "c-nav-lite-e2e-")));
const bin = await vscode();
let failed = false;
for (const { name, unchanged } of suites) {
  const root = join(tmp, name);
  const profile = join(root, "profile");
  const ws = makeWorkspace(root, "ws", { "cNavLite.logLevel": "info" });
  mkdirSync(join(profile, "user", "User"), { recursive: true });
  // VS Code's own git support updates .git/index.
  writeFileSync(
    join(profile, "user", "User", "settings.json"),
    JSON.stringify({ "git.enabled": false, "telemetry.telemetryLevel": "off", "extensions.autoUpdate": false })
  );
  const before = snapshot(ws);
  const started = Date.now();
  const { code, text } = await runVsCode(bin, name, ws, profile);
  const lines = text.split(/\r?\n/).filter((l) => l.startsWith("[e2e]"));
  console.log(`== ${name}: exit code ${code}, ${((Date.now() - started) / 1000).toFixed(0)} s`);
  console.log(lines.join("\n"));
  const problems = [];
  if (code !== 0 || !lines.some((l) => l.includes("suite passed"))) {
    problems.push("the suite failed", ...text.split(/\r?\n/).slice(-40));
  }
  if (unchanged) {
    const diff = compare(before, snapshot(ws));
    problems.push(...diff.map((d) => `workspace changed: ${d}`));
    console.log(`workspace: ${Object.keys(before).length} entries compared, ${diff.length} differences`);
  }
  const extra = stored(profile).filter((f) => f !== "c-nav-lite.index");
  console.log(`storage: ${stored(profile).join(", ") || "(empty)"}`);
  problems.push(...extra.map((f) => `unexpected file in the storage folder: ${f}`));
  for (const p of problems) {
    console.error(`FAIL ${p}`);
  }
  failed ||= problems.length > 0;
}
if (existsSync(tmp)) {
  rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}
process.exit(failed ? 1 : 0);
