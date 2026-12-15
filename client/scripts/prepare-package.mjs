// Copies README/CHANGELOG/LICENSE and the icon (assets/icon-256.png) from
// the repository root into the extension folder before packaging, and checks that a server binary is
// present for the VSIX. Runs only on the developer / CI machine.
import { copyFileSync, existsSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const client = join(here, "..");
const root = join(client, "..");
for (const f of ["README.md", "CHANGELOG.md", "LICENSE"]) {
  copyFileSync(join(root, f), join(client, f));
}
copyFileSync(join(root, "assets", "icon-256.png"), join(client, "icon.png"));
const bin = join(client, "bin");
const bins = existsSync(bin) ? readdirSync(bin).filter((f) => f.startsWith("c-nav-lite-server")) : [];
if (bins.length === 0) {
  console.error("error: no server binary in client/bin (build server/ and copy it there first)");
  process.exit(1);
}
console.log(`packaging with ${bins.join(", ")}`);
