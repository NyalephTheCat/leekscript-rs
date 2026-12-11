import * as path from "path";
import * as vscode from "vscode";
import { LanguageClient } from "vscode-languageclient/node";

/** Where the roots chosen per file are kept (workspace state): file URI → root URI. */
const PINS = "leekscript.programRoots";

/** What `leekscript/programInfo` answers. */
interface ProgramInfo {
  project: string;
  truncated: boolean;
  roots: { uri: string; files: number }[];
  includedBy: string[];
  standalone: boolean;
  active: string | null;
  pinned: string | null;
}

let item: vscode.StatusBarItem | undefined;
let state: vscode.Memento | undefined;
let timer: ReturnType<typeof setTimeout> | undefined;
let current: { uri: string; info: ProgramInfo } | undefined;

/** The roots chosen by the user, for the server's `programRoots` initialization option. */
export function pins(): Record<string, string> {
  return state?.get<Record<string, string>>(PINS) ?? {};
}

/**
 * The status bar item showing the program of the active LeekScript file (the root file whose
 * program it is analysed in), and the command choosing the root when several include it.
 */
export function register(
  context: vscode.ExtensionContext,
  client: () => LanguageClient | undefined,
): void {
  state = context.workspaceState;
  item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  item.name = "LeekScript Program";
  item.command = "leekscript.chooseProgramRoot";
  context.subscriptions.push(
    item,
    vscode.commands.registerCommand("leekscript.chooseProgramRoot", () => choose(client())),
    vscode.commands.registerCommand("leekscript.openProgramRoot", () => openRoot()),
    vscode.window.onDidChangeActiveTextEditor(() => schedule(client, 0)),
    vscode.workspace.onDidSaveTextDocument(() => schedule(client, 300)),
    vscode.workspace.onDidChangeTextDocument((e) => {
      if (e.document.languageId === "leekscript") {
        schedule(client, 1000);
      }
    }),
  );
}

/** Refreshes the status bar after `delay` ms (coalescing bursts of events). */
export function schedule(client: () => LanguageClient | undefined, delay: number): void {
  if (timer) {
    clearTimeout(timer);
  }
  timer = setTimeout(() => void refresh(client()), delay);
}

function relative(project: string, uri: string): string {
  const p = vscode.Uri.parse(uri).fsPath;
  const base = vscode.Uri.parse(project).fsPath;
  const rel = path.relative(base, p);
  return rel && !rel.startsWith("..") ? rel.split(path.sep).join("/") : path.basename(p);
}

async function info(client: LanguageClient | undefined, uri: string): Promise<ProgramInfo | undefined> {
  if (!client?.isRunning()) {
    return undefined;
  }
  try {
    return await client.sendRequest<ProgramInfo>("leekscript/programInfo", { uri });
  } catch {
    return undefined;
  }
}

async function refresh(client: LanguageClient | undefined): Promise<void> {
  const editor = vscode.window.activeTextEditor;
  if (!item || !editor || editor.document.languageId !== "leekscript") {
    item?.hide();
    current = undefined;
    return;
  }
  const uri = editor.document.uri.toString();
  const i = await info(client, uri);
  if (!i) {
    item.hide();
    return;
  }
  current = { uri, info: i };
  const active = i.active ? relative(i.project, i.active) : "?";
  const others = i.roots.length - 1;
  if (i.standalone) {
    item.text = "$(file-code) standalone";
  } else if (others > 0) {
    item.text = `$(files) ${active} (+${others})`;
  } else {
    item.text = `$(file-code) ${active}`;
  }
  const md = new vscode.MarkdownString();
  md.appendMarkdown(
    i.standalone
      ? "**LeekScript program**: this file is its own program (no file of the project includes it).\n\n"
      : `**LeekScript program**: analysed as part of \`${active}\`${i.pinned ? " (chosen)" : ""}.\n\n`,
  );
  if (i.roots.length > 1) {
    md.appendMarkdown("Programs including it:\n\n");
    for (const r of i.roots) {
      md.appendMarkdown(`- \`${relative(i.project, r.uri)}\` (${r.files} files)\n`);
    }
    md.appendMarkdown("\n");
  }
  if (i.includedBy.length > 0) {
    md.appendMarkdown(
      `Included by: ${i.includedBy.map((u) => `\`${relative(i.project, u)}\``).join(", ")}\n\n`,
    );
  }
  md.appendMarkdown(`Project: \`${vscode.Uri.parse(i.project).fsPath}\``);
  if (i.truncated) {
    md.appendMarkdown("\n\n$(warning) The project has too many files: some were not listed.");
  }
  md.supportThemeIcons = true;
  item.tooltip = md;
  item.show();
}

async function openRoot(): Promise<void> {
  const root = current?.info.active;
  if (root) {
    await vscode.window.showTextDocument(vscode.Uri.parse(root));
  }
}

async function choose(client: LanguageClient | undefined): Promise<void> {
  const editor = vscode.window.activeTextEditor;
  if (!client || !editor || editor.document.languageId !== "leekscript") {
    return;
  }
  const uri = editor.document.uri.toString();
  const i = await info(client, uri);
  if (!i) {
    return;
  }
  type Pick = vscode.QuickPickItem & { root?: string | null; open?: string };
  const picks: Pick[] = [];
  if (i.roots.length > 1) {
    picks.push({
      label: "$(sync) Automatic",
      description: "the largest program",
      detail: i.pinned ? undefined : "in use",
      root: null,
    });
    for (const r of i.roots) {
      picks.push({
        label: `$(file-code) ${relative(i.project, r.uri)}`,
        description: `${r.files} files`,
        detail: r.uri === i.pinned ? "chosen" : r.uri === i.active ? "in use" : undefined,
        root: r.uri,
      });
    }
    picks.push({ label: "", kind: vscode.QuickPickItemKind.Separator });
  }
  if (i.active && i.active !== uri) {
    picks.push({ label: `$(go-to-file) Open ${relative(i.project, i.active)}`, open: i.active });
  }
  for (const u of i.includedBy) {
    picks.push({ label: `$(references) Open ${relative(i.project, u)}`, description: "includes this file", open: u });
  }
  if (picks.length === 0) {
    void vscode.window.showInformationMessage(
      "LeekScript: this file is its own program; no file of the project includes it.",
    );
    return;
  }
  const choice = await vscode.window.showQuickPick(picks, {
    placeHolder: i.roots.length > 1 ? "Program to analyse this file with" : "Program of this file",
  });
  if (!choice) {
    return;
  }
  if (choice.open) {
    await vscode.window.showTextDocument(vscode.Uri.parse(choice.open));
    return;
  }
  if (choice.root === undefined) {
    return;
  }
  const map = { ...pins() };
  if (choice.root) {
    map[uri] = choice.root;
  } else {
    delete map[uri];
  }
  await state?.update(PINS, map);
  await client.sendRequest("workspace/executeCommand", {
    command: "leekscript.server.setProgramRoot",
    arguments: [uri, choice.root],
  });
  schedule(() => client, 0);
}
