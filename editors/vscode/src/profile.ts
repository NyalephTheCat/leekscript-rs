// Operation profiles: run a program with `lsc run --profile-out`, or load a profile file
// (`lsc run --profile-out` or `lab profile --out`), then show each line's operations as a heat
// map and hand the profile to the language server (its code lenses show the functions' costs).

import { execFile } from "child_process";
import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import { LanguageClient } from "vscode-languageclient/node";

/** Operations per line, by absolute file path. */
interface LineCosts {
  root: string;
  total: number;
  files: Map<string, Map<number, number>>;
}

const LEVELS = 8;

let decorations: vscode.TextEditorDecorationType[] = [];
let current: LineCosts | undefined;
let output: vscode.OutputChannel | undefined;

function decorationTypes(): vscode.TextEditorDecorationType[] {
  if (decorations.length === 0) {
    for (let i = 1; i <= LEVELS; i++) {
      const alpha = (0.06 + (0.4 * i) / LEVELS).toFixed(2);
      decorations.push(
        vscode.window.createTextEditorDecorationType({
          isWholeLine: true,
          backgroundColor: `rgba(255, 110, 30, ${alpha})`,
          overviewRulerColor: `rgba(255, 110, 30, ${alpha})`,
          overviewRulerLane: vscode.OverviewRulerLane.Right,
        }),
      );
    }
  }
  return decorations;
}

/** Reads a profile (either format); `root` resolves file names when the profile has none. */
function parseProfile(json: any, root: string): LineCosts {
  const base: string = typeof json.root === "string" ? json.root : root;
  const total: number = json.total ?? json.total_ops ?? 0;
  const names: string[] = Array.isArray(json.files) ? json.files : [];
  const files = new Map<string, Map<number, number>>();
  for (const l of json.lines ?? []) {
    const name = typeof l.file === "number" ? names[l.file] : l.file;
    const line: number = l.line;
    const ops: number = l.self ?? l.self_ops ?? 0;
    if (!name || !line || ops <= 0) {
      continue;
    }
    const file = path.resolve(base, name);
    const lines = files.get(file) ?? new Map<number, number>();
    lines.set(line, (lines.get(line) ?? 0) + ops);
    files.set(file, lines);
  }
  return { root: base, total, files };
}

function samePath(a: string, b: string): boolean {
  try {
    return fs.realpathSync(a) === fs.realpathSync(b);
  } catch {
    return path.resolve(a) === path.resolve(b);
  }
}

/** Paints the heat map on the visible editors. */
export function refreshDecorations(): void {
  const types = decorationTypes();
  for (const editor of vscode.window.visibleTextEditors) {
    const buckets: vscode.DecorationOptions[][] = types.map(() => []);
    const file = editor.document.uri.fsPath;
    const lines = current
      ? [...current.files.entries()].find(([f]) => samePath(f, file))?.[1]
      : undefined;
    if (lines && current) {
      const max = Math.max(...lines.values());
      for (const [line, ops] of lines) {
        if (line - 1 >= editor.document.lineCount) {
          continue;
        }
        // Square root scale: the hottest lines stand out, the cold ones stay visible.
        const level = Math.min(LEVELS - 1, Math.floor(Math.sqrt(ops / max) * LEVELS));
        const share = ((100 * ops) / Math.max(1, current.total)).toFixed(2);
        const range = editor.document.lineAt(line - 1).range;
        buckets[level].push({
          range,
          hoverMessage: `${ops.toLocaleString("en-US")} operations (${share}% of the profile)`,
          renderOptions: {
            after: {
              contentText: `  ${ops.toLocaleString("en-US")} ops`,
              color: new vscode.ThemeColor("editorCodeLens.foreground"),
            },
          },
        });
      }
    }
    types.forEach((t, i) => editor.setDecorations(t, buckets[i]));
  }
}

async function load(client: LanguageClient | undefined, file: string, root: string): Promise<void> {
  const json = JSON.parse(await fs.promises.readFile(file, "utf8"));
  current = parseProfile(json, root);
  refreshDecorations();
  if (client) {
    await client.sendRequest("workspace/executeCommand", {
      command: "leekscript.server.loadProfile",
      arguments: [file, current.root],
    });
  }
}

function projectRoot(file: string): string {
  const folder = vscode.workspace.getWorkspaceFolder(vscode.Uri.file(file));
  return folder ? folder.uri.fsPath : path.dirname(file);
}

/** `LeekScript: Profile Operations`: runs the active file with `lsc run --profile-out`. */
export async function profileActive(client: LanguageClient | undefined): Promise<void> {
  const editor = vscode.window.activeTextEditor;
  if (!editor || editor.document.languageId !== "leekscript") {
    void vscode.window.showWarningMessage("LeekScript: open a LeekScript file to profile.");
    return;
  }
  await editor.document.save();
  const config = vscode.workspace.getConfiguration("leekscript");
  const command = config.get<string>("serverPath") || "lsc";
  const file = editor.document.uri.fsPath;
  const out = path.join(os.tmpdir(), `leekscript-profile-${process.pid}.json`);
  const args = ["run", "--profile-out", out, "--version", String(config.get<number>("version", 4))];
  if (config.get<boolean>("strict", false)) {
    args.push("--strict");
  }
  const manifest = config.get<string | null>("manifestPath");
  if (manifest) {
    args.push("--manifest", path.isAbsolute(manifest) ? manifest : path.join(projectRoot(file), manifest));
  }
  args.push(file);
  fs.rmSync(out, { force: true });
  output ??= vscode.window.createOutputChannel("LeekScript Profile");
  output.clear();
  output.appendLine(`${command} ${args.join(" ")}`);
  const result = await new Promise<{ ok: boolean; text: string }>((resolve) => {
    execFile(command, args, { cwd: path.dirname(file), maxBuffer: 16 << 20 }, (error, stdout, stderr) => {
      resolve({ ok: !error || fs.existsSync(out), text: `${stdout}${stderr}` });
    });
  });
  output.append(result.text);
  if (!result.ok || !fs.existsSync(out)) {
    output.show(true);
    void vscode.window.showErrorMessage("LeekScript: the profiled run failed (see the output).");
    return;
  }
  await load(client, out, projectRoot(file));
  void vscode.window.setStatusBarMessage(
    `LeekScript: profiled ${current?.total.toLocaleString("en-US")} operations`,
    5000,
  );
}

/** `LeekScript: Load Operation Profile…`: a profile file (`lsc run` or `lab profile` JSON). */
export async function loadFile(client: LanguageClient | undefined): Promise<void> {
  const picked = await vscode.window.showOpenDialog({
    canSelectMany: false,
    filters: { "Profile (JSON)": ["json"] },
    title: "Operation profile (lsc run --profile-out, lab profile --out)",
  });
  if (!picked || picked.length === 0) {
    return;
  }
  const active = vscode.window.activeTextEditor?.document.uri.fsPath;
  const root = active
    ? projectRoot(active)
    : vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? path.dirname(picked[0].fsPath);
  try {
    await load(client, picked[0].fsPath, root);
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    void vscode.window.showErrorMessage(`LeekScript: cannot load the profile: ${message}`);
  }
}

/** `LeekScript: Clear Operation Profile`. */
export async function clear(client: LanguageClient | undefined): Promise<void> {
  current = undefined;
  refreshDecorations();
  if (client) {
    await client.sendRequest("workspace/executeCommand", {
      command: "leekscript.server.clearProfiles",
      arguments: [],
    });
  }
}

export function dispose(): void {
  decorations.forEach((d) => d.dispose());
  decorations = [];
  output?.dispose();
  output = undefined;
}
