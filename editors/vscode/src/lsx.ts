// lsx sources (`.lsx`): the LeekScript they compile to, opened beside them.
//
// The server compiles the program of the file (open documents first) and writes its LeekScript
// 4 and 5 outputs under the user cache folder; they are ordinary LeekScript files, with the
// operation lenses of any other. Saving an lsx file whose output is shown regenerates it.

import * as vscode from "vscode";
import { LanguageClient } from "vscode-languageclient/node";

interface Generated {
  outputs: { version: number; path: string; lines: number; stats: string }[];
  errors: string[];
}

/** lsx files whose generated view was opened: regenerated on save. */
const shown = new Set<string>();

async function generate(
  client: LanguageClient,
  uri: vscode.Uri,
): Promise<Generated | undefined> {
  try {
    return (await client.sendRequest("workspace/executeCommand", {
      command: "leekscript.server.lsxGenerate",
      arguments: [uri.toString()],
    })) as Generated;
  } catch (e) {
    void vscode.window.showErrorMessage(`lsx: ${e instanceof Error ? e.message : String(e)}`);
    return undefined;
  }
}

function report(g: Generated): boolean {
  if (g.errors.length > 0) {
    const more = g.errors.length > 1 ? ` (+${g.errors.length - 1} more)` : "";
    void vscode.window.showErrorMessage(`lsx: ${g.errors[0]}${more}`);
    return false;
  }
  return true;
}

/** Compiles the active lsx file and opens its LeekScript 4 output beside it. */
export async function showGenerated(client: LanguageClient | undefined): Promise<void> {
  const editor = vscode.window.activeTextEditor;
  if (!client || !editor || !editor.document.uri.fsPath.endsWith(".lsx")) {
    void vscode.window.showInformationMessage("Open an .lsx file first.");
    return;
  }
  const g = await generate(client, editor.document.uri);
  if (!g || !report(g)) {
    return;
  }
  shown.add(editor.document.uri.toString());
  const picks = g.outputs.map((o) => ({
    label: `LeekScript ${o.version}`,
    description: `${o.lines} lines`,
    detail: o.stats,
    path: o.path,
  }));
  const pick = picks[0];
  if (!pick) {
    return;
  }
  await vscode.window.showTextDocument(vscode.Uri.file(pick.path), {
    viewColumn: vscode.ViewColumn.Beside,
    preview: true,
    preserveFocus: true,
  });
  vscode.window.setStatusBarMessage(`lsx: ${pick.detail}`, 8000);
}

/** Regenerates the outputs of a saved lsx file whose view is shown. */
export function register(client: () => LanguageClient | undefined): vscode.Disposable[] {
  return [
    vscode.commands.registerCommand("leekscript.lsx.showGenerated", () => showGenerated(client())),
    vscode.workspace.onDidSaveTextDocument(async (doc) => {
      const c = client();
      if (!c || !shown.has(doc.uri.toString())) {
        return;
      }
      const g = await generate(c, doc.uri);
      if (g) {
        report(g);
      }
    }),
  ];
}
