// Static checks of the extension manifest (part of `npm test`).
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const pkg = JSON.parse(readFileSync(join(here, "..", "package.json"), "utf8"));
const errors = [];
const check = (cond, msg) => {
  if (!cond) errors.push(msg);
};

check(pkg.name === "c-nav-lite", "name must be c-nav-lite");
check(Array.isArray(pkg.activationEvents), "activationEvents must be a list");
check(!pkg.activationEvents.includes("*"), "activationEvents must not contain '*'");
check(
  JSON.stringify([...pkg.activationEvents].sort()) === JSON.stringify(["onLanguage:c", "onLanguage:cpp"]),
  "activation only on C/C++ files"
);
check(JSON.stringify(pkg.extensionKind) === JSON.stringify(["workspace"]), "extensionKind must be ['workspace']");
const contributes = pkg.contributes ?? {};
for (const forbidden of ["keybindings", "languages", "grammars", "configurationDefaults"]) {
  check(!(forbidden in contributes), `must not contribute ${forbidden}`);
}
const props = Object.keys(contributes.configuration?.properties ?? {});
for (const s of [
  "enable",
  "exclude",
  "fileExtensions",
  "maxFileSizeMB",
  "threads",
  "lowPriority",
  "references.enable",
  "references.maxResults",
  "workspaceSymbol.maxResults",
  "deprioritizeFolders",
  "logLevel",
]) {
  check(props.includes(`cNavLite.${s}`), `missing setting cNavLite.${s}`);
}
const cmds = (contributes.commands ?? []).map((c) => c.command).sort();
check(
  JSON.stringify(cmds) ===
    JSON.stringify(["cNavLite.clearCache", "cNavLite.rebuildIndex", "cNavLite.showLog", "cNavLite.showStats"]),
  "exactly the four C Nav commands"
);
const deps = Object.keys(pkg.dependencies ?? {});
check(JSON.stringify(deps) === JSON.stringify(["vscode-languageclient"]), "only runtime dependency: vscode-languageclient");
for (const [n, v] of Object.entries({ ...pkg.dependencies, ...pkg.devDependencies })) {
  check(/^\d+\.\d+\.\d+$/.test(v), `dependency ${n} must be pinned to an exact version (got ${v})`);
}
// The bundled client must not contain networking or shell usage.
try {
  const src = readFileSync(join(here, "..", "src", "extension.ts"), "utf8");
  for (const bad of ["http", "https", "net", "exec(", "execSync", "shell: true", "fetch("]) {
    const re = bad.endsWith("(") || bad.includes(":") ? bad : `from "${bad}"`;
    check(!src.includes(re), `extension.ts must not use ${bad}`);
  }
  check(src.includes("shell: false"), "server must be spawned with shell: false");
} catch (e) {
  errors.push(String(e));
}

if (errors.length) {
  for (const e of errors) console.error("FAIL:", e);
  process.exit(1);
}
console.log("package.json checks passed");
