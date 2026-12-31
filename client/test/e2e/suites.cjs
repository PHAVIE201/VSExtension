// Runs inside VS Code's extension host (started by run.mjs).
const assert = require("node:assert/strict");
const cp = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");
const vscode = require("vscode");

const SERVER = "c-nav-lite-server";
const ws = () => vscode.workspace.workspaceFolders[0].uri.fsPath;
const file = (rel) => vscode.Uri.file(path.join(ws(), rel));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (m) => console.log(`[e2e] ${m}`);
const command = (name, ...args) => vscode.commands.executeCommand(name, ...args);

/** Retry `f` until it returns something truthy. */
async function until(what, f, ms = 30_000) {
  const end = Date.now() + ms;
  let last;
  for (;;) {
    try {
      const v = await f();
      if (v) {
        return v;
      }
    } catch (e) {
      last = e;
    }
    if (Date.now() > end) {
      throw new Error(`timeout: ${what}${last ? ` (${last})` : ""}`);
    }
    await sleep(100);
  }
}

async function at(rel, needle, offset = 0) {
  const doc = await vscode.workspace.openTextDocument(file(rel));
  const i = doc.getText().indexOf(needle);
  assert.ok(i >= 0, `${needle} not in ${rel}`);
  return { doc, uri: doc.uri, pos: doc.positionAt(i + offset) };
}

/** `file:line` of every definition of the name at `needle`. */
async function definitions(rel, needle, offset) {
  const { uri, pos } = await at(rel, needle, offset);
  const r = await command("vscode.executeDefinitionProvider", uri, pos);
  return r.map((l) => {
    const u = l.targetUri ?? l.uri;
    const range = l.targetSelectionRange ?? l.targetRange ?? l.range;
    return `${path.relative(ws(), u.fsPath).replaceAll("\\", "/")}:${range.start.line + 1}`;
  });
}

const goesTo = (rel, needle, offset, target) =>
  until(`${needle} -> ${target}`, async () => (await definitions(rel, needle, offset)).join() === target);

const working = () => goesTo("app/main.c", "drv_open", 0, "app/driver.c:6");

async function symbols(query) {
  const r = await command("vscode.executeWorkspaceSymbolProvider", query);
  return r.filter((s) => s.name === query);
}

/** Process ids of the server(s) of this window. */
function servers() {
  if (process.platform === "win32") {
    const q = `Get-CimInstance Win32_Process -Filter "ParentProcessId=${process.pid}" | Where-Object Name -like '${SERVER}*' | ForEach-Object ProcessId`;
    const r = cp.spawnSync("powershell.exe", ["-NoProfile", "-Command", q], { encoding: "utf8" });
    return r.stdout.split(/\s+/).filter(Boolean).map(Number);
  }
  const r = cp.spawnSync("ps", ["-o", "pid=,comm=", "--ppid", String(process.pid)], { encoding: "utf8" });
  return r.stdout
    .split("\n")
    .filter((l) => l.includes(SERVER.slice(0, 15)))
    .map((l) => parseInt(l, 10));
}

async function kill() {
  const [pid] = await until("server process", () => (servers().length > 0 ? servers() : undefined));
  process.kill(pid, "SIGKILL");
  await until("server gone", () => !servers().includes(pid));
}

/** Every navigation feature on every identifier of a file. */
async function useEverything(rel) {
  const doc = await vscode.workspace.openTextDocument(file(rel));
  const text = doc.getText();
  let results = 0;
  for (const m of text.matchAll(/[A-Za-z_]\w*/g)) {
    const pos = doc.positionAt(m.index);
    for (const p of [
      "vscode.executeDefinitionProvider",
      "vscode.executeDeclarationProvider",
      "vscode.executeReferenceProvider",
      "vscode.executeHoverProvider",
      "vscode.prepareCallHierarchy",
    ]) {
      const r = (await command(p, doc.uri, pos)) ?? [];
      results += r.length;
      if (p === "vscode.prepareCallHierarchy") {
        for (const item of r) {
          results += (await command("vscode.provideIncomingCalls", item)).length;
          results += (await command("vscode.provideOutgoingCalls", item)).length;
        }
      }
    }
  }
  results += ((await command("vscode.executeDocumentSymbolProvider", doc.uri)) ?? []).length;
  assert.ok(results > 0, rel);
  return results;
}

/** A valid value other than the default for every setting. */
const OTHER = {
  enable: false,
  exclude: ["**/docs/**"],
  fileExtensions: ["c", "h", "cpp"],
  maxFileSizeMB: 32,
  threads: 1,
  lowPriority: false,
  "references.enable": false,
  "references.maxResults": 10,
  "workspaceSymbol.maxResults": 10,
  deprioritizeFolders: ["gen"],
  logLevel: "debug",
  cppParser: false,
  extraKeywords: ["DRV_HEADER"],
  definitionMacros: ["CASE"],
  macroHeuristic: false,
  definitionFallback: false,
  "hover.enable": false,
  "callHierarchy.enable": false,
  preferPaths: ["app/**"],
};

async function readonly() {
  const files = ["app/main.c", "app/driver.h", "app/driver.c", "inc/regs.h", "app/shell.cpp"];
  await vscode.window.showTextDocument(file("app/main.c"));
  await working();

  await goesTo("app/main.c", "DRV_OK", 0, "app/driver.h:8");
  await goesTo("app/main.c", "ENABLE", 0, "inc/regs.h:1");
  await goesTo("app/main.c", "driver.h", 0, "app/driver.h:1");
  const { uri, pos } = await at("app/main.c", "drv_open");
  const hover = await command("vscode.executeHoverProvider", uri, pos);
  const text = hover.flatMap((h) => h.contents.map((c) => c.value)).join("\n");
  assert.ok(text.includes("drv_open(drv_config_t const * p_cfg)"), text);
  assert.equal((await symbols("skipped")).length, 0, "ignored file indexed");
  assert.equal((await symbols("outside_symbol")).length, 0, "symbolic link followed");
  log("definition, hover and symbols work");

  let n = 0;
  for (const f of files) {
    n += await useEverything(f);
  }
  log(`every feature on every identifier of ${files.length} files: ${n} results`);

  // Edited but not saved; then thrown away.
  const editor = await vscode.window.showTextDocument(file("app/driver.c"));
  const original = editor.document.getText();
  await editor.edit((e) => e.insert(new vscode.Position(0, 0), "int typed;\n\n"));
  await goesTo("app/main.c", "drv_open", 0, "app/driver.c:8");
  await useEverything("app/driver.c");
  await vscode.window.showTextDocument(editor.document);
  await command("workbench.action.files.revert");
  assert.equal(editor.document.getText(), original);
  log("unsaved changes are used and not saved");

  for (const c of ["rebuildIndex", "showStats", "showLog", "clearCache"]) {
    await command(`cNavLite.${c}`);
    await working();
  }
  const menu = command("cNavLite.menu");
  await sleep(300);
  await command("workbench.action.closeQuickOpen");
  await menu;
  log("all commands");

  const ext = vscode.extensions.all.find((e) => e.packageJSON.name === "c-nav-lite");
  const props = Object.keys(ext.packageJSON.contributes.configuration.properties);
  for (const key of props) {
    const name = key.replace("cNavLite.", "");
    assert.ok(name in OTHER, `no test value for ${key}`);
    await vscode.workspace.getConfiguration().update(key, OTHER[name], vscode.ConfigurationTarget.Global);
    if (name === "enable") {
      await until("server stopped", () => servers().length === 0);
      await command("cNavLite.clearCache");
      await command("cNavLite.rebuildIndex");
      assert.equal(servers().length, 0, "disabled, but started");
    } else {
      await working();
    }
    await vscode.workspace.getConfiguration().update(key, undefined, vscode.ConfigurationTarget.Global);
  }
  await working();
  assert.equal(servers().length, 1);
  log(`all ${props.length} settings`);

  // Several changes at once: never two servers.
  await Promise.all(
    [1, 2, 3, 4].map((t) =>
      vscode.workspace.getConfiguration().update("cNavLite.references.maxResults", 100 + t, vscode.ConfigurationTarget.Global)
    )
  );
  await working();
  await until("one server", () => servers().length === 1);

  for (let i = 0; i < 3; i++) {
    await kill();
    await working();
  }
  log("restarted after three crashes");
  await kill();
  await sleep(1500);
  assert.equal(servers().length, 0, "restarted more than three times");
  await command("cNavLite.rebuildIndex");
  await working();
  log("Rebuild Index starts it again");

  // The server must not be able to change documents.
  for (const d of vscode.workspace.textDocuments) {
    assert.ok(!d.isDirty, `${d.uri} was changed`);
  }
  await sleep(1000);
}

async function updates() {
  await vscode.window.showTextDocument(file("app/main.c"));
  await working();
  const write = (rel, text) => fs.writeFileSync(path.join(ws(), rel), text);
  const has = (name, count) => until(`${count} x ${name}`, async () => (await symbols(name)).length === count);

  // VS Code does not watch the folder yet.
  write("app/early.c", "int early;\n");
  await has("early", 1);
  log("file created while the window opens");

  write("app/new_file.c", "int brand_new;\n");
  await has("brand_new", 1);
  write("app/new_file.c", "\nint brand_new;\nint second;\n");
  await has("second", 1);
  fs.rmSync(path.join(ws(), "app/new_file.c"));
  await has("brand_new", 0);
  log("files created, changed and deleted");

  // Upper-case extension, as old tools write them.
  write("app/OLD.C", "int old_school;\n");
  await has("old_school", 1);
  write("app/OLD.C", "int older_school;\n");
  await has("older_school", 1);
  log("upper-case extension");

  // A folder that appears in one step.
  const outside = path.join(process.env.C_NAV_LITE_ROOT, "module");
  fs.mkdirSync(path.join(outside, "src"), { recursive: true });
  fs.writeFileSync(path.join(outside, "src", "module.c"), "int module_init(void) { return 0; }\n");
  fs.renameSync(outside, path.join(ws(), "module"));
  await has("module_init", 1);
  fs.renameSync(path.join(ws(), "module"), path.join(ws(), "module2"));
  await until("moved", async () => {
    const s = await symbols("module_init");
    return s.length === 1 && s[0].location.uri.fsPath.includes("module2");
  });
  fs.rmSync(path.join(ws(), "module2"), { recursive: true });
  await has("module_init", 0);
  log("folders moved in, renamed and deleted");

  write(".gitignore", "gen/\n");
  await has("unit_7_run", 0);
  await has("skipped", 1);
  write(".gitignore", "ignored/\n");
  await has("unit_7_run", 1);
  await has("skipped", 0);
  log(".gitignore changed");

  // Files can be renamed and deleted while the index is being built.
  await command("cNavLite.rebuildIndex");
  for (let i = 0; i < 100; i++) {
    const p = path.join(ws(), "gen", `unit_${i}.c`);
    if (i % 2) {
      fs.rmSync(p);
    } else {
      fs.renameSync(p, path.join(ws(), "gen", `moved_${i}.c`));
    }
  }
  await has("unit_1_run", 0);
  await until("renamed", async () => {
    const s = await symbols("unit_2_run");
    return s.length === 1 && s[0].location.uri.fsPath.includes("moved_2");
  });
  log("files renamed and deleted while indexing");

  // A branch switch.
  const git = (...args) => {
    const r = cp.spawnSync("git", ["-c", "user.name=t", "-c", "user.email=t@example.com", ...args], { cwd: ws(), encoding: "utf8" });
    assert.equal(r.status, 0, r.stderr);
  };
  git("checkout", "-q", "-f", "HEAD", "--", ".");
  git("checkout", "-q", "-b", "other");
  write("app/branch.c", "int only_on_other_branch;\n");
  fs.rmSync(path.join(ws(), "gen"), { recursive: true });
  git("add", "-A");
  git("commit", "-q", "-m", "other");
  await has("only_on_other_branch", 1);
  await has("unit_250_run", 0);
  git("checkout", "-q", "-");
  await has("only_on_other_branch", 0);
  await has("unit_250_run", 1);
  git("checkout", "-q", "other");
  await has("only_on_other_branch", 1);
  await has("unit_250_run", 0);
  log("branches switched");
}

exports.run = async () => {
  const name = process.env.C_NAV_LITE_SUITE;
  try {
    await { readonly, updates }[name]();
    log("suite passed");
  } catch (e) {
    log(`FAILED: ${e && e.stack}`);
    throw e;
  }
};
