// Static checks of the extension manifest (part of `npm test`).
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const pkg = JSON.parse(readFileSync(join(here, "..", "package.json"), "utf8"));
const errors = [];
const check = (cond, msg) => {
  if (!cond) errors.push(msg);
};

check(pkg.name === "c-nav-lite", "name must be c-nav-lite");
check(pkg.displayName === "C Nav Lite", "displayName must be 'C Nav Lite'");
check(
  pkg.description === "Fast, lightweight Go to Definition for large embedded C/C++ codebases.",
  "description must be the one-line summary"
);
check(pkg.icon === "icon.png", "icon must be icon.png (copied from assets/ when packaging)");
check(pkg.galleryBanner?.theme === "dark", "galleryBanner must be dark");
check(JSON.stringify(pkg.categories) === JSON.stringify(["Programming Languages"]), "categories");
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
  "preferPaths",
  "logLevel",
  "cppParser",
  "extraKeywords",
  "definitionMacros",
  "macroHeuristic",
  "definitionFallback",
  "hover.enable",
  "callHierarchy.enable",
]) {
  check(props.includes(`cNavLite.${s}`), `missing setting cNavLite.${s}`);
}
for (const [k, v] of Object.entries(contributes.configuration?.properties ?? {})) {
  const d = v.description ?? "";
  check(d.length > 0 && d.length <= 90 && d.trim().endsWith("."), `${k}: description must be one short sentence`);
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
// Everything user-facing is in English (no accented Latin letters). What the
// code may do is checked by scripts/check_rule_zero.py.
const src = join(here, "..", "src");
for (const f of [...readdirSync(src).map((n) => join(src, n)), join(here, "..", "package.json")]) {
  check(!/[\u00C0-\u1EF9]/.test(readFileSync(f, "utf8")), `${f} must be English only`);
}
// extension.ts replaces this method of the language client, so that a server
// request can never edit a document; it must still exist after an update.
const lib = join(here, "..", "node_modules", "vscode-languageclient", "lib", "common", "client.js");
check(
  readFileSync(lib, "utf8").includes("params => this.handleApplyWorkspaceEdit(params)"),
  "vscode-languageclient handles workspace/applyEdit in another way: adapt refuseEdits()"
);

if (errors.length) {
  for (const e of errors) console.error("FAIL:", e);
  process.exit(1);
}
console.log("package.json checks passed");
