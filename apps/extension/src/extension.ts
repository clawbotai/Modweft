import * as vscode from "vscode";
import { ServerManager } from "./serverManager";
import { SidebarViewProvider } from "./sidebarView";
import { StatusBarController } from "./statusBar";
import { WebviewHost } from "./webviewHost";

let server: ServerManager | undefined;

export async function activate(context: vscode.ExtensionContext) {
  const manager = new ServerManager(context.extensionPath, context.extension.packageJSON.version);
  server = manager;
  const host = new WebviewHost(manager);
  const sidebar = new SidebarViewProvider(host);
  const bar = new StatusBarController(manager, sidebar);

  const command = (name: string, run: () => unknown) =>
    vscode.commands.registerCommand("modweft." + name, async () => {
      try {
        await run();
        await bar.refresh();
      } catch (error) {
        manager.log(String(error));
        void vscode.window.showErrorMessage(String(error));
      }
    });

  context.subscriptions.push(
    host, bar,
    vscode.window.registerWebviewViewProvider("modweft.sidebar", sidebar),
    command("openDashboard", () => host.openDashboard()),
    command("restartServer", () => manager.restart()),
    command("showLogs", () => manager.showLogs()),
    command("toggleCursorTakeover", async () => {
      const current = await manager.status();
      const enabled = !current.settings_applied;
      if (enabled && current.ca !== "ready") {
        await host.openDashboard("/harness/cursor");
        void vscode.window.showInformationMessage("请先在模型配置中初始化并信任 CA 证书。");
        return;
      }
      const next = await manager.status(enabled);
      await host.refreshDashboard();
      if (enabled && next.settings_applied) void host.promptReloadCursor();
    }),
  );
  await bar.refresh();
}

export async function deactivate() {
  await server?.dispose();
  server = undefined;
}
