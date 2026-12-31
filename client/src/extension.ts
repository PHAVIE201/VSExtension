// C Nav Lite — VS Code client.
//
// Deliberately minimal: start the bundled language server (one process per
// window, low priority), pass the settings, show a status bar item (click:
// quick pick) and offer four commands. No network, no telemetry, no shell, no
// other processes. Never changes a file, a document or a setting: the only
// thing on disk is the server's cache in this extension's workspace storage
// (context.storageUri).

import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import { spawn } from "child_process";
import * as vscode from "vscode";
import {
  CloseAction,
  ErrorAction,
  LanguageClient,
  LanguageClientOptions,
  RevealOutputChannelOn,
  ServerOptions,
} from "vscode-languageclient/node";
import { removeCache } from "./storage";
import { FileChange, watchFiles } from "./watch";

const MAX_RESTARTS = 3;

/** Set while the server runs or is being restarted after a crash. */
let client: LanguageClient | undefined;
let output: vscode.OutputChannel;
let status: vscode.StatusBarItem;
let restarts = 0;
let watcher: vscode.Disposable | undefined;
/** Starting and stopping happen strictly one after the other. */
let queue: Promise<void> = Promise.resolve();
let restartQueued = false;

interface StatusParams {
  state: "indexing" | "ready";
  done: number;
  total: number;
  files: number;
  symbols?: number;
  lastIndexMs?: number;
}

let lastStatus: StatusParams | undefined;
let lastReadyAt: Date | undefined;

function cfg(): vscode.WorkspaceConfiguration {
  return vscode.workspace.getConfiguration("cNavLite");
}

function serverPath(context: vscode.ExtensionContext): string {
  const exe = process.platform === "win32" ? "c-nav-lite-server.exe" : "c-nav-lite-server";
  return path.join(context.extensionPath, "bin", exe);
}

function initializationOptions(context: vscode.ExtensionContext): Record<string, unknown> {
  const c = cfg();
  return {
    storagePath: context.storageUri?.fsPath,
    exclude: c.get<string[]>("exclude", []),
    fileExtensions: c.get<string[]>("fileExtensions"),
    maxFileSizeMB: c.get<number>("maxFileSizeMB", 64),
    threads: c.get<number>("threads", 2),
    references: {
      enable: c.get<boolean>("references.enable", true),
      maxResults: c.get<number>("references.maxResults", 500),
    },
    workspaceSymbol: { maxResults: c.get<number>("workspaceSymbol.maxResults", 200) },
    deprioritizeFolders: c.get<string[]>("deprioritizeFolders"),
    preferPaths: c.get<string[]>("preferPaths"),
    logLevel: c.get<string>("logLevel", "error"),
    cppParser: c.get<boolean>("cppParser", true),
    extraKeywords: c.get<string[]>("extraKeywords", []),
    definitionMacros: c.get<string[]>("definitionMacros"),
    macroHeuristic: c.get<boolean>("macroHeuristic", true),
    definitionFallback: c.get<boolean>("definitionFallback", true),
    hover: { enable: c.get<boolean>("hover.enable", true) },
    callHierarchy: { enable: c.get<boolean>("callHierarchy.enable", true) },
  };
}

function setStatus(text: string, tooltip: string): void {
  status.text = text;
  status.tooltip = tooltip;
  status.show();
}

function num(n: number | undefined): string {
  return (n ?? 0).toLocaleString("en-US");
}

function tooltip(p: StatusParams | undefined, state: string): string {
  const lines = ["C Nav Lite", state];
  if (p) {
    lines.push(`Files: ${num(p.files)}`);
    if (p.symbols !== undefined) {
      lines.push(`Symbols: ${num(p.symbols)}`);
    }
  }
  if (p?.lastIndexMs && lastReadyAt) {
    const at = lastReadyAt.toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit" });
    lines.push(`Last index: ${(p.lastIndexMs / 1000).toFixed(1)} s (${at})`);
  }
  lines.push("Click for actions");
  return lines.join("\n");
}

function onStatus(p: StatusParams): void {
  lastStatus = p;
  if (p.state === "indexing") {
    const progress = p.total > 0 ? `${p.done}/${p.total}` : "…";
    setStatus(`$(compass) C Nav: indexing ${progress}`, tooltip(p, "Indexing"));
  } else {
    lastReadyAt = new Date();
    setStatus(`$(compass) C Nav: ${num(p.files)} files`, tooltip(p, "Ready"));
  }
}

async function start(context: vscode.ExtensionContext): Promise<void> {
  const bin = serverPath(context);
  if (!fs.existsSync(bin)) {
    setStatus("$(warning) C Nav: no server", `Server binary not found: ${bin}`);
    output.appendLine(`[error] server binary not found: ${bin} (wrong VSIX platform?)`);
    vscode.window.showWarningMessage(
      "C Nav Lite: no server for this platform. Install the matching VSIX (win32-x64 or linux-x64)."
    );
    return;
  }

  const serverOptions: ServerOptions = async () => {
    const child = spawn(bin, ["--stdio"], {
      shell: false,
      windowsHide: true,
      stdio: "pipe",
      cwd: path.dirname(bin),
      env: serverEnv(),
    });
    // Without a listener a failed start would be an uncaught exception.
    await new Promise<void>((resolve, reject) => {
      child.once("spawn", resolve);
      child.once("error", reject);
    });
    child.on("error", (e) => output.appendLine(`[error] server process: ${e}`));
    if (cfg().get<boolean>("lowPriority", true) && child.pid !== undefined) {
      try {
        os.setPriority(child.pid, os.constants.priority.PRIORITY_BELOW_NORMAL);
      } catch (e) {
        output.appendLine(`[info] could not lower server priority: ${e}`);
      }
    }
    return child;
  };

  const clientOptions: LanguageClientOptions = {
    documentSelector: [
      { scheme: "file", language: "c" },
      { scheme: "file", language: "cpp" },
    ],
    initializationOptions: initializationOptions(context),
    outputChannel: output,
    revealOutputChannelOn: RevealOutputChannelOn.Never,
    errorHandler: {
      error: () => ({ action: ErrorAction.Continue }),
      closed: () => {
        restarts += 1;
        if (restarts <= MAX_RESTARTS) {
          output.appendLine(`[error] server stopped unexpectedly; restarting (${restarts}/${MAX_RESTARTS})`);
          return { action: CloseAction.Restart, handled: true };
        }
        client = undefined;
        disposeWatcher();
        setStatus("$(warning) C Nav: stopped", "C Nav Lite server stopped. Click for actions.");
        vscode.window
          .showWarningMessage("C Nav Lite stopped after repeated errors. See the log.", "Show Log")
          .then((choice) => {
            if (choice) {
              output.show(true);
            }
          });
        return { action: CloseAction.DoNotRestart, handled: true };
      },
    },
  };

  const c = new LanguageClient("cNavLite", "C Nav Lite", serverOptions, clientOptions);
  refuseEdits(c);
  client = c;
  // Before the server looks at the files, so that no change is missed.
  const exts = (cfg().get<string[]>("fileExtensions") ?? ["c", "h"])
    .map((e) => String(e).trim().replace(/^[*.]+/, ""))
    .filter((e) => /^[A-Za-z0-9_+-]+$/.test(e));
  watcher = watchFiles(exts, (changes: FileChange[]) => {
    // Waits while the server is starting. Lost only when it is gone; a new
    // one compares all files.
    client?.sendNotification("workspace/didChangeWatchedFiles", { changes }).catch((e) => {
      output.appendLine(`[info] file events not sent: ${e}`);
    });
  });
  // Disposed together with the client (stop() disposes the client).
  c.onNotification("cNavLite/status", onStatus);
  setStatus("$(compass) C Nav: starting", "C Nav Lite is starting");
  try {
    await c.start();
  } catch (e) {
    output.appendLine(`[error] failed to start server: ${e}`);
    if ((e as NodeJS.ErrnoException).code === "EACCES") {
      output.appendLine(`[error] the server file is not executable; reinstall the extension or run: chmod +x "${bin}"`);
    }
    if (client === c) {
      client = undefined;
      disposeWatcher();
    }
    setStatus("$(warning) C Nav: error", "C Nav Lite failed to start. Click for actions.");
    return;
  }
}

/**
 * The language client applies edits a server asks for. Ours never does; this
 * makes sure that no document can be changed this way.
 */
function refuseEdits(c: LanguageClient): void {
  Object.defineProperty(c, "handleApplyWorkspaceEdit", {
    value: async () => ({ applied: false, failureReason: "C Nav Lite never edits files" }),
  });
}

async function stop(): Promise<void> {
  const c = client;
  client = undefined;
  disposeWatcher();
  if (c) {
    try {
      await c.dispose(5000);
    } catch (e) {
      output.appendLine(`[info] stop: ${e}`);
    }
  }
}

function disposeWatcher(): void {
  watcher?.dispose();
  watcher = undefined;
}

/** Run `task` after everything that was queued before. */
function enqueue(task: () => Promise<void>): Promise<void> {
  queue = queue.then(task).catch((e) => output.appendLine(`[error] ${e}`));
  return queue;
}

/** Start the server with the current settings, or stop it if disabled. */
function restart(context: vscode.ExtensionContext): Promise<void> {
  if (restartQueued) {
    return queue; // not started yet: it will see the latest settings
  }
  restartQueued = true;
  return enqueue(async () => {
    restartQueued = false;
    await stop();
    restarts = 0;
    if (enabled()) {
      await start(context);
    } else {
      setStatus("$(circle-slash) C Nav: disabled", "C Nav Lite is disabled (cNavLite.enable)");
    }
  });
}

function enabled(): boolean {
  return cfg().get<boolean>("enable", true);
}

async function request<T>(method: string): Promise<T | undefined> {
  if (!client) {
    vscode.window.showInformationMessage("C Nav Lite is not running. Open a C/C++ file or set cNavLite.enable.");
    return undefined;
  }
  try {
    return await client.sendRequest<T>(method);
  } catch (e) {
    output.appendLine(`[error] ${method}: ${e}`);
    vscode.window.showWarningMessage("C Nav Lite: server not ready, try again in a moment.");
    return undefined;
  }
}

function mb(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  output = vscode.window.createOutputChannel("C Nav Lite");
  status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 0);
  status.name = "C Nav Lite";
  status.command = "cNavLite.menu";
  context.subscriptions.push(output, status);

  context.subscriptions.push(
    // Status bar click (not listed in the command palette).
    vscode.commands.registerCommand("cNavLite.menu", async () => {
      const items: (vscode.QuickPickItem & { command: string })[] = [
        { label: "$(refresh) Rebuild Index", command: "cNavLite.rebuildIndex" },
        { label: "$(graph) Show Stats", command: "cNavLite.showStats" },
        { label: "$(output) Show Log", command: "cNavLite.showLog" },
        { label: "$(trash) Clear Cache", command: "cNavLite.clearCache" },
      ];
      const pick = await vscode.window.showQuickPick(items, { placeHolder: "C Nav Lite" });
      if (pick) {
        await vscode.commands.executeCommand(pick.command);
      }
    }),
    vscode.commands.registerCommand("cNavLite.showLog", () => output.show(true)),
    vscode.commands.registerCommand("cNavLite.rebuildIndex", async () => {
      if (!client && enabled()) {
        await restart(context); // it stopped after repeated errors
      }
      if (await request<string>("cNavLite/rebuildIndex")) {
        setStatus("$(compass) C Nav: indexing …", tooltip(lastStatus, "Indexing"));
      }
    }),
    vscode.commands.registerCommand("cNavLite.clearCache", async () => {
      if (client) {
        const msg = await request<string>("cNavLite/clearCache");
        if (msg) {
          vscode.window.showInformationMessage(`C Nav Lite: ${msg}`);
        }
        return;
      }
      // Server not running: remove our own cache file directly.
      const folders = (vscode.workspace.workspaceFolders ?? []).map((f) => f.uri.fsPath);
      const removed = context.storageUri !== undefined && removeCache(context.storageUri.fsPath, folders);
      vscode.window.showInformationMessage(removed ? "C Nav Lite: cache removed" : "C Nav Lite: no cache to remove");
    }),
    vscode.commands.registerCommand("cNavLite.showStats", async () => {
      const s = await request<Record<string, number | boolean | string | null>>("cNavLite/stats");
      if (!s) {
        return;
      }
      const lines = [
        `C Nav Lite ${s.version}`,
        `Files: ${s.files}`,
        `Symbols: ${s.symbols} (names: ${s.names}, call sites: ${s.calls})`,
        `Index memory (estimated): ${mb(Number(s.indexBytes))}`,
        `Last indexing: ${s.lastIndexFiles} files parsed in ${(Number(s.lastIndexMs) / 1000).toFixed(1)} s`,
        `Cache: ${s.cacheLoadMs === null ? "not loaded" : `loaded in ${s.cacheLoadMs} ms`}, ${mb(Number(s.cacheBytes))}`,
        `Indexing now: ${s.indexing ? `${s.done}/${s.total}` : "no"}`,
        `Threads: ${s.threads}, open documents: ${s.openDocuments}, failed files: ${s.failedFiles}`,
      ];
      for (const l of lines) {
        output.appendLine(l);
      }
      output.show(true);
      vscode.window.showInformationMessage(
        `C Nav Lite: ${num(Number(s.files))} files, ${num(Number(s.symbols))} symbols, ~${mb(Number(s.indexBytes))}`
      );
    }),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration("cNavLite")) {
        restart(context);
      }
    })
  );

  await restart(context);
}

export async function deactivate(): Promise<void> {
  await enqueue(stop);
}

/**
 * Environment of the server process. On Linux, glibc's malloc is told to
 * return freed memory to the OS promptly (fixed mmap/trim thresholds): it
 * otherwise keeps ~100 MB of indexing garbage mapped forever. Windows and
 * macOS allocators need no tuning. Values the user already set win.
 */
function serverEnv(): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...process.env, RUST_BACKTRACE: "0" };
  if (process.platform === "linux") {
    env.MALLOC_MMAP_THRESHOLD_ ??= "262144";
    env.MALLOC_TRIM_THRESHOLD_ ??= "262144";
  }
  return env;
}
