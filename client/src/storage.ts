// The only place in the client that writes to disk: removing this extension's
// own cache file while no server is running. Nothing else may import a
// function that writes (see scripts/check_rule_zero.py).

import * as fs from "fs";
import * as path from "path";

/** The one file the server writes in the extension's workspace storage. */
export const CACHE_FILE = "c-nav-lite.index";

/** Whether `child` is `parent` or below it (both absolute and resolved). */
function isInside(child: string, parent: string): boolean {
  const rel = path.relative(parent, child);
  return rel === "" || (rel.split(path.sep)[0] !== ".." && !path.isAbsolute(rel));
}

/**
 * Remove the cache file from the storage folder. Does nothing, and returns
 * false, if there is none, if the storage folder is inside a workspace
 * folder, or if that cannot be ruled out.
 */
export function removeCache(storage: string, workspaceFolders: string[]): boolean {
  let dir: string;
  try {
    dir = fs.realpathSync.native(storage);
    for (const folder of workspaceFolders) {
      if (isInside(dir, fs.realpathSync.native(folder))) {
        return false;
      }
    }
  } catch {
    return false;
  }
  const file = path.join(dir, CACHE_FILE);
  // Not through a link: `lstat` looks at the entry itself.
  if (!fs.lstatSync(file, { throwIfNoEntry: false })?.isFile()) {
    return false;
  }
  fs.unlinkSync(file);
  return true;
}
