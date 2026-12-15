// Export assets/icon.svg to assets/icon-128.png and assets/icon-256.png.
//
// Uses a headless Chromium through Playwright (not a project dependency):
//   npm install --no-save playwright && npx playwright install chromium
//   node scripts/export-icon.mjs
// Only reads the SVG and writes the two PNG files next to it.
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const { chromium } = require("playwright");
const assets = join(dirname(fileURLToPath(import.meta.url)), "..", "assets");
const svg = readFileSync(join(assets, "icon.svg"), "utf8");

const browser = await chromium.launch();
try {
  for (const size of [128, 256]) {
    const page = await browser.newPage({ viewport: { width: size, height: size }, deviceScaleFactor: 1 });
    const html = `<!doctype html><html><body style="margin:0;background:transparent">
      <img src="data:image/svg+xml;base64,${Buffer.from(svg).toString("base64")}" width="${size}" height="${size}" style="display:block">
      </body></html>`;
    await page.setContent(html);
    await page.screenshot({ path: join(assets, `icon-${size}.png`), omitBackground: true });
    await page.close();
    console.log(`wrote assets/icon-${size}.png`);
  }
} finally {
  await browser.close();
}
