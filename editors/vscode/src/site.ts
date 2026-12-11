// Leek Wars site sync: upload the AI folder (`ai/write`, which creates missing files too; a
// mirror also deletes the site's files absent locally with `ai/delete`), pull it
// (`ai/read-many`), and show the site's compile problems as diagnostics
// (`ai/get-farmer-tree`, `ai/write` results).
//
// The API key is entered by the user and kept in VS Code's SecretStorage only: never in the
// settings, a file or a log (the output channel names endpoints, never the key). Writes happen
// only on an explicit command, after a confirmation. Requests start at most 5 per second.

import * as path from "path";
import * as vscode from "vscode";
import { LanguageClient } from "vscode-languageclient/node";

const API = "https://leekwars.com/api/";
const SECRET = "leekscript.leekwarsApiKey";
/** Minimum spacing of request starts (5 per second). */
const SPACING_MS = 200;
/** Paths per `ai/read-many` call. */
const READ_BATCH = 200;

let secrets: vscode.SecretStorage | undefined;
let output: vscode.OutputChannel | undefined;
let diagnostics: vscode.DiagnosticCollection | undefined;
let nextStart = 0;

interface SiteFile {
  path: string;
  valid?: boolean;
}

type Problem = [number, string, number, number, number, number, number, unknown[]?];

function log(line: string): void {
  output ??= vscode.window.createOutputChannel("LeekScript Site");
  output.appendLine(line);
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Waits for the next request slot (request starts spaced by 200 ms). */
async function slot(): Promise<void> {
  const now = Date.now();
  const at = Math.max(now, nextStart);
  nextStart = at + SPACING_MS;
  if (at > now) {
    await sleep(at - now);
  }
}

/** Calls the API. Errors never contain the key. */
async function call(
  key: string,
  method: "GET" | "POST" | "DELETE",
  endpoint: string,
  form?: Record<string, string>,
): Promise<any> {
  for (let attempt = 0; attempt < 4; attempt++) {
    await slot();
    log(`${method} ${endpoint}`);
    let response: Response;
    try {
      response = await fetch(API + endpoint, {
        method,
        headers: {
          Authorization: `Bearer ${key}`,
          ...(form ? { "Content-Type": "application/x-www-form-urlencoded" } : {}),
        },
        body: form ? new URLSearchParams(form).toString() : undefined,
      });
    } catch (error) {
      throw new Error(`${endpoint}: network error`);
    }
    const text = await response.text();
    let json: any;
    try {
      json = text ? JSON.parse(text) : {};
    } catch {
      throw new Error(`${endpoint}: HTTP ${response.status}`);
    }
    // Rate limited: the request did not run; retry after the delay the server asks.
    if (response.status === 429 || json?.error === "rate_limit") {
      const wait = Math.min(10, Number(json?.retry_after) || 1.5 * (attempt + 1));
      log(`rate limited, retrying in ${wait} s`);
      await sleep(wait * 1000);
      continue;
    }
    if (json && typeof json === "object" && "error" in json) {
      throw new Error(`${endpoint}: ${String(json.error)}`);
    }
    if (!response.ok) {
      throw new Error(`${endpoint}: HTTP ${response.status}`);
    }
    return json;
  }
  throw new Error(`${endpoint}: rate limited`);
}

/** `LeekScript: Set Leek Wars API Key`. */
async function setKey(): Promise<void> {
  const key = await vscode.window.showInputBox({
    title: "Leek Wars API key",
    prompt: "Kept in VS Code's secret storage, never in the settings or a file.",
    password: true,
    ignoreFocusOut: true,
  });
  if (key && secrets) {
    await secrets.store(SECRET, key.trim());
    void vscode.window.showInformationMessage("LeekScript: Leek Wars API key saved.");
  }
}

/** `LeekScript: Forget Leek Wars API Key`. */
async function forgetKey(): Promise<void> {
  await secrets?.delete(SECRET);
  void vscode.window.showInformationMessage("LeekScript: Leek Wars API key removed.");
}

async function key(): Promise<string | undefined> {
  const k = await secrets?.get(SECRET);
  if (!k) {
    const choice = await vscode.window.showWarningMessage(
      "LeekScript: no Leek Wars API key.",
      "Set API Key",
    );
    if (choice) {
      await setKey();
      return secrets?.get(SECRET);
    }
  }
  return k;
}

/** The local root of the AI (the active file's workspace folder) and the site folder. */
async function mapping(k: string): Promise<{ root: vscode.Uri; folder: string; tree: any } | undefined> {
  const active = vscode.window.activeTextEditor?.document.uri;
  const ws =
    (active && vscode.workspace.getWorkspaceFolder(active)) ?? vscode.workspace.workspaceFolders?.[0];
  if (!ws) {
    void vscode.window.showWarningMessage("LeekScript: open the AI's folder first.");
    return undefined;
  }
  const config = vscode.workspace.getConfiguration("leekscript", ws.uri);
  const tree = await call(k, "GET", "ai/get-farmer-tree");
  let folder = (config.get<string>("site.folder") ?? "").replace(/^\/+|\/+$/g, "");
  if (!folder) {
    const folders: string[] = Array.isArray(tree.folders) ? tree.folders : [];
    const picked = await vscode.window.showQuickPick(folders.slice().sort(), {
      title: `Leek Wars folder of ${ws.name}`,
      placeHolder: "Saved as the leekscript.site.folder setting of this folder",
    });
    if (!picked) {
      return undefined;
    }
    folder = picked;
    await config.update("site.folder", folder, vscode.ConfigurationTarget.WorkspaceFolder);
  }
  const local = config.get<string>("site.localRoot") ?? "";
  const root = local ? vscode.Uri.joinPath(ws.uri, local) : ws.uri;
  return { root, folder, tree };
}

function siteFiles(tree: any, folder: string): SiteFile[] {
  const files: SiteFile[] = Array.isArray(tree.files) ? tree.files : [];
  return files.filter((f) => typeof f.path === "string" && f.path.startsWith(folder + "/"));
}

/** Reads site files (`ai/read-many`, in batches; what a call leaves is asked again). */
async function readMany(k: string, paths: string[]): Promise<Map<string, string>> {
  const out = new Map<string, string>();
  const todo = paths.slice();
  while (todo.length > 0) {
    const batch = todo.splice(0, READ_BATCH);
    const r = await call(k, "POST", "ai/read-many", { paths: JSON.stringify(batch) });
    // A list of {path, code}, or a map from path to {code} (or to the code).
    const files: any[] = Array.isArray(r.files)
      ? r.files
      : Object.entries(r.files ?? {}).map(([p, v]: [string, any]) => ({
          path: p,
          code: typeof v === "string" ? v : v?.code,
        }));
    for (const f of files) {
      out.set(f.path, f.code ?? "");
    }
    // Paths left for another call (size limit); stop when a call makes no progress.
    const remaining: string[] = (r.remaining ?? []).filter((p: unknown) => typeof p === "string");
    if (files.length === 0) {
      break;
    }
    todo.unshift(...remaining);
  }
  return out;
}

async function localFiles(root: vscode.Uri): Promise<Map<string, vscode.Uri>> {
  const found = await vscode.workspace.findFiles(
    new vscode.RelativePattern(root, "**/*.{ls,leek,lks}"),
    "**/{node_modules,target,.git}/**",
  );
  const out = new Map<string, vscode.Uri>();
  for (const uri of found) {
    out.set(path.relative(root.fsPath, uri.fsPath).split(path.sep).join("/"), uri);
  }
  return out;
}

async function readLocal(uri: vscode.Uri): Promise<string> {
  const open = vscode.workspace.textDocuments.find((d) => d.uri.toString() === uri.toString());
  if (open) {
    return open.getText();
  }
  return Buffer.from(await vscode.workspace.fs.readFile(uri)).toString("utf8");
}

/** A site problem's message, worded by the language server when it knows the code. */
async function describe(client: LanguageClient | undefined, code: number, params: unknown[]): Promise<string> {
  if (client) {
    try {
      const m = await client.sendRequest("workspace/executeCommand", {
        command: "leekscript.server.describeError",
        arguments: [code, params.map(String)],
      });
      if (typeof m === "string" && m) {
        return m;
      }
    } catch {
      // Older server: the number.
    }
  }
  return `Leek Wars error ${code}${params.length ? `: ${params.join(", ")}` : ""}`;
}

/** Shows the problems of `ai/write` results (by site path) on the local files. */
async function showProblems(
  client: LanguageClient | undefined,
  results: any[],
  root: vscode.Uri,
  folder: string,
): Promise<number> {
  const byFile = new Map<string, vscode.Diagnostic[]>();
  const seen = new Set<string>();
  let count = 0;
  for (const result of results) {
    for (const entry of Object.values<any>(result ?? {})) {
      for (const p of (entry?.problems ?? []) as Problem[]) {
        let site = String(p[1]);
        if (!site.startsWith(folder + "/")) {
          site = `${folder}/${site}`;
        }
        const key = JSON.stringify(p);
        if (seen.has(key)) {
          continue;
        }
        seen.add(key);
        const range = new vscode.Range(
          Math.max(0, p[2] - 1),
          Math.max(0, p[3]),
          Math.max(0, p[4] - 1),
          Math.max(0, p[5] + 1),
        );
        const d = new vscode.Diagnostic(
          range,
          await describe(client, p[6], Array.isArray(p[7]) ? p[7] : []),
          p[0] === 0 ? vscode.DiagnosticSeverity.Error : vscode.DiagnosticSeverity.Warning,
        );
        d.source = "Leek Wars";
        const local = vscode.Uri.joinPath(root, site.slice(folder.length + 1)).toString();
        byFile.set(local, [...(byFile.get(local) ?? []), d]);
        count++;
      }
    }
  }
  for (const [uri, ds] of byFile) {
    diagnostics?.set(vscode.Uri.parse(uri), ds);
  }
  return count;
}

/** Whether a `ai/write` result reports problems. */
function hasProblems(result: any): boolean {
  return Object.values<any>(result ?? {}).some((e) => (e?.problems ?? []).length > 0);
}

/**
 * `LeekScript: Upload AI Folder to Leek Wars` (`ai/write` on the files that differ or are only
 * local); `mirror`: also delete the site's LeekScript files that are not local (`ai/delete`),
 * after their own confirmation.
 */
async function upload(client: LanguageClient | undefined, mirror: boolean): Promise<void> {
  const k = await key();
  if (!k) {
    return;
  }
  const m = await mapping(k);
  if (!m) {
    return;
  }
  const remote = new Set(siteFiles(m.tree, m.folder).map((f) => f.path));
  const local = await localFiles(m.root);
  const site = (rel: string) => `${m.folder}/${rel}`;
  const existing = [...local.keys()].filter((rel) => remote.has(site(rel)));
  const codes = await readMany(k, existing.map(site));
  const writes: { site: string; code: string; created: boolean }[] = [];
  for (const [rel, uri] of local) {
    const code = await readLocal(uri);
    const created = !remote.has(site(rel));
    if (created || codes.get(site(rel)) !== code) {
      writes.push({ site: site(rel), code, created });
    }
  }
  const localSites = new Set([...local.keys()].map(site));
  const removed = mirror
    ? [...remote].filter((p) => /\.(ls|leek|lks)$/.test(p) && !localSites.has(p)).sort()
    : [];
  if (writes.length === 0 && removed.length === 0) {
    void vscode.window.showInformationMessage("LeekScript: the site is up to date.");
    return;
  }
  if (writes.length > 0) {
    const created = writes.filter((w) => w.created).length;
    const choice = await vscode.window.showWarningMessage(
      `Write ${writes.length} file${writes.length > 1 ? "s" : ""} to the Leek Wars folder "${m.folder}"` +
        (created ? ` (${created} new)?` : "?"),
      {
        modal: true,
        detail: writes.map((w) => `• ${w.site}${w.created ? " (new)" : ""}`).join("\n"),
      },
      "Write",
    );
    if (choice !== "Write") {
      return;
    }
  }
  let deletes: string[] = [];
  if (removed.length > 0) {
    const choice = await vscode.window.showWarningMessage(
      `Delete ${removed.length} file${removed.length > 1 ? "s" : ""} of the Leek Wars folder "${m.folder}" that are not in the local folder?`,
      { modal: true, detail: removed.map((p) => `• ${p}`).join("\n") },
      "Delete",
    );
    if (choice === "Delete") {
      deletes = removed;
    }
  }
  // The last result of each written file.
  const results = new Map<string, any>();
  await vscode.window.withProgress(
    { location: vscode.ProgressLocation.Notification, title: "Uploading to Leek Wars", cancellable: true },
    async (progress, token) => {
      const steps = writes.length + deletes.length;
      const write = async (w: { site: string; code: string }) => {
        progress.report({ message: w.site, increment: 100 / Math.max(1, steps) });
        const r = await call(k, "POST", "ai/write", { path: w.site, code: w.code });
        results.set(w.site, r?.result);
        log(`wrote ${w.site}`);
      };
      for (const w of writes) {
        if (token.isCancellationRequested) {
          return;
        }
        await write(w);
      }
      // A file written before the files it includes may report them missing: those that
      // reported problems are written again, now that every file exists.
      const again = writes.filter((w) => hasProblems(results.get(w.site)));
      for (const w of again) {
        if (token.isCancellationRequested) {
          return;
        }
        await write(w);
      }
      for (const p of deletes) {
        if (token.isCancellationRequested) {
          return;
        }
        progress.report({ message: `delete ${p}`, increment: 100 / Math.max(1, steps) });
        await call(k, "DELETE", "ai/delete", { path: p });
        log(`deleted ${p}`);
      }
    },
  );
  diagnostics?.clear();
  const n = await showProblems(client, [...results.values()], m.root, m.folder);
  void vscode.window.showInformationMessage(
    `LeekScript: wrote ${results.size} file${results.size === 1 ? "" : "s"}` +
      (deletes.length ? `, deleted ${deletes.length}` : "") +
      (n ? `; the site reports ${n} problem${n > 1 ? "s" : ""}.` : "."),
  );
}

/** `LeekScript: Pull AI Folder from Leek Wars` (`ai/read-many`, then local writes). */
async function pull(): Promise<void> {
  const k = await key();
  if (!k) {
    return;
  }
  const m = await mapping(k);
  if (!m) {
    return;
  }
  const files = siteFiles(m.tree, m.folder);
  const codes = await readMany(k, files.map((f) => f.path));
  const updates: { uri: vscode.Uri; code: string; created: boolean }[] = [];
  for (const [site, code] of codes) {
    const uri = vscode.Uri.joinPath(m.root, site.slice(m.folder.length + 1));
    let current: string | undefined;
    try {
      current = await readLocal(uri);
    } catch {
      current = undefined;
    }
    if (current !== code) {
      updates.push({ uri, code, created: current === undefined });
    }
  }
  if (updates.length === 0) {
    void vscode.window.showInformationMessage("LeekScript: the local folder matches the site.");
    return;
  }
  const rel = (u: vscode.Uri) => path.relative(m.root.fsPath, u.fsPath);
  const choice = await vscode.window.showWarningMessage(
    `Update ${updates.length} local file${updates.length > 1 ? "s" : ""} from the Leek Wars folder "${m.folder}"?`,
    {
      modal: true,
      detail: updates.map((u) => `• ${rel(u.uri)}${u.created ? " (new)" : ""}`).join("\n"),
    },
    "Update",
  );
  if (choice !== "Update") {
    return;
  }
  for (const u of updates) {
    await vscode.workspace.fs.writeFile(u.uri, Buffer.from(u.code, "utf8"));
  }
  void vscode.window.showInformationMessage(
    `LeekScript: updated ${updates.length} local file${updates.length > 1 ? "s" : ""}.`,
  );
}

/** `LeekScript: Show Leek Wars Compile Errors` (the files the site marks invalid). */
async function check(): Promise<void> {
  const k = await key();
  if (!k) {
    return;
  }
  const m = await mapping(k);
  if (!m) {
    return;
  }
  diagnostics?.clear();
  const invalid = siteFiles(m.tree, m.folder).filter((f) => f.valid === false);
  for (const f of invalid) {
    const uri = vscode.Uri.joinPath(m.root, f.path.slice(m.folder.length + 1));
    const d = new vscode.Diagnostic(
      new vscode.Range(0, 0, 0, 0),
      "Leek Wars: this file does not compile on the site (upload it to see the site's errors).",
      vscode.DiagnosticSeverity.Error,
    );
    d.source = "Leek Wars";
    diagnostics?.set(uri, [d]);
  }
  void vscode.window.showInformationMessage(
    invalid.length
      ? `LeekScript: ${invalid.length} file${invalid.length > 1 ? "s" : ""} of "${m.folder}" do not compile on the site.`
      : `LeekScript: every file of "${m.folder}" compiles on the site.`,
  );
}

/** Registers the site commands. */
export function register(context: vscode.ExtensionContext, client: () => LanguageClient | undefined): void {
  secrets = context.secrets;
  diagnostics = vscode.languages.createDiagnosticCollection("leekwars");
  const guarded = (f: () => Promise<void>) => async () => {
    try {
      await f();
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      log(`error: ${message}`);
      void vscode.window.showErrorMessage(`LeekScript: ${message}`);
    }
  };
  context.subscriptions.push(
    diagnostics,
    { dispose: () => output?.dispose() },
    vscode.commands.registerCommand("leekscript.site.setKey", guarded(setKey)),
    vscode.commands.registerCommand("leekscript.site.forgetKey", guarded(forgetKey)),
    vscode.commands.registerCommand("leekscript.site.upload", guarded(() => upload(client(), false))),
    vscode.commands.registerCommand("leekscript.site.mirror", guarded(() => upload(client(), true))),
    vscode.commands.registerCommand("leekscript.site.pull", guarded(pull)),
    vscode.commands.registerCommand("leekscript.site.check", guarded(check)),
    vscode.commands.registerCommand("leekscript.site.clear", () => diagnostics?.clear()),
  );
}
