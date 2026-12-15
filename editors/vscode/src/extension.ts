import * as path from "path";
import * as vscode from "vscode";
import {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
} from "vscode-languageclient/node";
import * as lsx from "./lsx";
import * as profile from "./profile";
import * as program from "./program";
import * as site from "./site";

const SECTION = "leekscript";

let client: LanguageClient | undefined;
let watchers: vscode.FileSystemWatcher[] = [];

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  // Project configuration and the default manifest location; the server re-reads them on change.
  // The sources too: files created, deleted or changed outside the editor change the include
  // graph and the programs.
  watchers = [
    vscode.workspace.createFileSystemWatcher("**/leekscript.toml"),
    vscode.workspace.createFileSystemWatcher("**/.leekscript/manifest.json"),
    vscode.workspace.createFileSystemWatcher("**/*.{ls,leek,lks,lsx}"),
  ];
  context.subscriptions.push(
    ...watchers,
    vscode.commands.registerCommand("leekscript.restartServer", async () => {
      await stopClient();
      await startClient();
    }),
    // Run by the server's code lenses: (uri, position, locations) in LSP form.
    vscode.commands.registerCommand(
      "leekscript.showReferences",
      async (uri: string, position: unknown, locations: unknown[]) => {
        const conv = client?.protocol2CodeConverter;
        if (!conv) {
          return;
        }
        const locs = (locations ?? []).map((l) => conv.asLocation(l as never));
        const at = conv.asPosition(position as never);
        const target = conv.asUri(uri);
        if (locs.length === 1) {
          await vscode.commands.executeCommand(
            "editor.action.goToLocations",
            target,
            at,
            locs,
            "goto",
            "",
          );
        } else {
          await vscode.commands.executeCommand("editor.action.showReferences", target, at, locs);
        }
      },
    ),
    ...lsx.register(() => client),
    vscode.commands.registerCommand("leekscript.profile", () => profile.profileActive(client)),
    vscode.commands.registerCommand("leekscript.loadProfile", () => profile.loadFile(client)),
    vscode.commands.registerCommand("leekscript.clearProfile", () => profile.clear(client)),
    vscode.window.onDidChangeVisibleTextEditors(() => profile.refreshDecorations()),
    { dispose: () => profile.dispose() },
    vscode.workspace.onDidChangeConfiguration(async (event) => {
      // The server path is only read at start-up; the other settings reach the running server
      // through workspace/didChangeConfiguration.
      if (event.affectsConfiguration(`${SECTION}.serverPath`)) {
        await stopClient();
        await startClient();
      }
    }),
  );
  site.register(context, () => client);
  program.register(context, () => client);
  await startClient();
  program.schedule(() => client, 0);
}

export async function deactivate(): Promise<void> {
  await stopClient();
}

async function startClient(): Promise<void> {
  const config = vscode.workspace.getConfiguration(SECTION);
  const command = config.get<string>("serverPath") || "lsc";

  // No `transport`: the client then speaks over stdio without adding `--stdio` to the
  // arguments (lsc accepts it anyway).
  const serverOptions: ServerOptions = {
    run: { command, args: ["lsp"] },
    debug: { command, args: ["lsp"] },
  };

  const clientOptions: LanguageClientOptions = {
    documentSelector: [
      { scheme: "file", language: "leekscript" },
      { scheme: "untitled", language: "leekscript" },
    ],
    initializationOptions: {
      manifestPath: resolveManifestPath(config.get<string | null>("manifestPath") ?? null),
      version: config.get<number>("version", 4),
      strict: config.get<boolean>("strict", false),
      inlayHints: config.get("inlayHints"),
      extraDiagnostics: config.get<boolean>("extraDiagnostics", true),
      codeLens: config.get<boolean>("codeLens", true),
      narrowing: config.get<boolean>("narrowing", true),
      gameDataPath: resolveManifestPath(config.get<string | null>("gameDataPath") ?? null),
      opCosts: config.get<boolean>("opCosts", true),
      programRoots: program.pins(),
    },
    synchronize: {
      configurationSection: SECTION,
      fileEvents: watchers,
    },
  };

  const newClient = new LanguageClient(SECTION, "LeekScript", serverOptions, clientOptions);
  client = newClient;
  try {
    await newClient.start();
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    // Not awaited: activation must not wait for the user to dismiss the message.
    void vscode.window
      .showErrorMessage(
        `LeekScript: could not start the language server "${command} lsp": ${message}. ` +
          "Install lsc or set leekscript.serverPath.",
        "Open Settings",
      )
      .then((choice) => {
        if (choice === "Open Settings") {
          void vscode.commands.executeCommand(
            "workbench.action.openSettings",
            `${SECTION}.serverPath`,
          );
        }
      });
  }
}

async function stopClient(): Promise<void> {
  const current = client;
  client = undefined;
  if (current) {
    try {
      await current.dispose();
    } catch {
      // A client that failed to start has nothing left to stop.
    }
  }
}

/** Resolves a relative manifest path against the first workspace folder, when there is one. */
function resolveManifestPath(value: string | null): string | null {
  if (!value) {
    return null;
  }
  if (path.isAbsolute(value)) {
    return value;
  }
  const folder = vscode.workspace.workspaceFolders?.[0];
  return folder ? path.join(folder.uri.fsPath, value) : value;
}
