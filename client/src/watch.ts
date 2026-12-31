// File events for the server. The language client has its own forwarding, but
// it waits until no event arrived for 250 ms (never, during a long build) and
// drops events that arrive while a batch is being sent.

import * as vscode from "vscode";

const DELAY_MS = 250;
/**
 * VS Code starts watching a new window's folders a while after the extension
 * was started. Changes made before that are not reported, so the folders are
 * compared once more afterwards.
 */
const RECHECK_MS = 10_000;

export interface FileChange {
  uri: string;
  /** Created = 1, changed = 2, deleted = 3 (LSP `FileChangeType`). */
  type: 1 | 2 | 3;
}

/** `c` -> `[cC]`: the patterns are case-sensitive, file names on Windows are not. */
function anyCase(ext: string): string {
  return ext.replace(/[a-z]/gi, (c) => `[${c.toLowerCase()}${c.toUpperCase()}]`);
}

/**
 * Report changes of files with one of the `extensions`, and anything that is
 * created or deleted (a folder moved into the workspace is one event for the
 * folder, none for its files).
 */
export function watchFiles(extensions: string[], report: (changes: FileChange[]) => void): vscode.Disposable {
  const pending = new Map<string, FileChange["type"]>();
  let timer: NodeJS.Timeout | undefined;
  const flush = () => {
    timer = undefined;
    const changes = [...pending].map(([uri, type]) => ({ uri, type }));
    pending.clear();
    report(changes);
  };
  const add = (uri: vscode.Uri, type: FileChange["type"]) => {
    // git's own files change all the time and never matter.
    if (uri.scheme !== "file" || uri.path.includes("/.git/")) {
      return;
    }
    pending.set(uri.toString(), type);
    timer ??= setTimeout(flush, DELAY_MS);
  };

  const recheck = setTimeout(() => {
    for (const f of vscode.workspace.workspaceFolders ?? []) {
      add(f.uri, 2);
    }
  }, RECHECK_MS);

  const patterns = extensions.map((e) => `*.${anyCase(e)}`);
  const changed = vscode.workspace.createFileSystemWatcher(
    `**/{${[...patterns, ".gitignore", ".ignore"].join(",")}}`,
    true,
    false,
    true
  );
  const others = vscode.workspace.createFileSystemWatcher("**/*", false, true, false);
  return vscode.Disposable.from(
    changed,
    others,
    changed.onDidChange((u) => add(u, 2)),
    others.onDidCreate((u) => add(u, 1)),
    others.onDidDelete((u) => add(u, 3)),
    {
      dispose: () => {
        clearTimeout(timer);
        clearTimeout(recheck);
      },
    }
  );
}
