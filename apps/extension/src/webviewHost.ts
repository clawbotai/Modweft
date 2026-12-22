import { randomBytes } from "node:crypto";
import * as vscode from "vscode";
import type { HostInfo, HostRequest, HostResponse } from "../../web/src/shared/native/hostBridge";
import type { ServerManager } from "./serverManager";

export const routes = ["/", "/harness/cursor", "/calls", "/plugins", "/settings"] as const;
export type DashboardRoute = typeof routes[number];

function html(origin: string, route: string) {
  const nonce = randomBytes(18).toString("base64");
  const bust = randomBytes(6).toString("hex");
  const url = origin + `/__call-details__/?host=vscode&v=${bust}#`;
  return `<!doctype html>
<html lang="zh-CN"><head>
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; frame-src ${origin}; style-src 'unsafe-inline'; script-src 'nonce-${nonce}';">
<style>html,body,iframe{width:100%;height:100%;margin:0;padding:0;border:0;display:block;overflow:hidden}</style>
</head><body>
<iframe title="Modweft" allow="clipboard-read; clipboard-write" src="${url}${route}"></iframe>
<script nonce="${nonce}">
  const api = acquireVsCodeApi();
  const frame = document.querySelector("iframe");
  window.addEventListener("message", event => {
    const data = event.data;
    if (event.source === frame.contentWindow) {
      if (event.origin === "${origin}" && (data?.type === "modweft.request" || data?.type === "modweft.route")) api.postMessage(data);
      return;
    }
    if (data?.type === "modweft.navigate") frame.src = "${url}" + data.route;
    if (data?.type === "modweft.response" || data?.type === "modweft.refresh") frame.contentWindow.postMessage(data, "${origin}");
  });
</script></body></html>`;
}

export class WebviewHost implements vscode.Disposable {
  private readonly panels = new Map<string, { panel: vscode.WebviewPanel; route: string }>();
  private readonly subscription: vscode.Disposable;

  constructor(private readonly server: ServerManager) {
    this.subscription = server.onDidChangeState(() => {
      if (!server.getPort()) return;
      for (const { panel, route } of this.panels.values()) {
        panel.webview.html = html(server.getBaseUrl(), route);
      }
    });
  }

  async openDashboard(route?: DashboardRoute) {
    if (!this.server.getPort()) await this.server.ensureRunning();
    const dashboard = this.panels.get("dashboard");
    if (!dashboard) return this.create("dashboard", "Modweft", route ?? "/");
    dashboard.panel.reveal();
    if (route) {
      dashboard.route = route;
      await dashboard.panel.webview.postMessage({ type: "modweft.navigate", route });
    }
  }

  refreshDashboard() {
    return this.panels.get("dashboard")?.panel.webview.postMessage({ type: "modweft.refresh" });
  }

  private create(key: string, title: string, route: string) {
    const panel = vscode.window.createWebviewPanel(
      key === "dashboard" ? "modweft.dashboard" : "modweft.call",
      title, vscode.ViewColumn.Active,
      { enableScripts: true, retainContextWhenHidden: true, localResourceRoots: [] },
    );
    const entry = { panel, route };
    this.panels.set(key, entry);
    const listener = panel.webview.onDidReceiveMessage(async message => {
      if (key === "dashboard" && message?.type === "modweft.route" && routes.includes(message.route)) {
        entry.route = message.route;
        return;
      }
      if (message?.type !== "modweft.request" || typeof message.id !== "string" || !Array.isArray(message.args)) return;
      const response: HostResponse = { type: "modweft.response", id: message.id };
      try {
        response.result = await this.handle(message);
      } catch (error) {
        response.error = error instanceof Error ? error.message : String(error);
        this.server.log(response.error);
      }
      if (this.panels.has(key)) await panel.webview.postMessage(response);
    });
    panel.onDidDispose(() => {
      listener.dispose();
      this.panels.delete(key);
    });
    panel.webview.html = html(this.server.getBaseUrl(), route);
  }

  async promptReloadCursor(reason = "Cursor 代理配置已更新。") {
    const selected = await vscode.window.showInformationMessage(
      reason + "请重载窗口。首次接管或重载后未生效时，请完全退出并重新启动 Cursor。", "重载窗口",
    );
    if (selected) await vscode.commands.executeCommand("workbench.action.reloadWindow");
  }

  private async handle(request: HostRequest): Promise<HostInfo | string | void> {
    switch (request.method) {
      case "getHostInfo":
        return {
          version: this.server.version, mode: "cursor-extension", serverPort: this.server.getPort(),
          platform: process.platform === "darwin" ? "macos" : process.platform === "win32" ? "windows" : "linux",
        };
      case "copyText":
        return vscode.env.clipboard.writeText(request.args[0]);
      case "readText":
        return vscode.env.clipboard.readText();
      case "openTerminalWithCommand": {
        const [command] = request.args;
        if (!command || /[\x00-\x1f\x7f]/.test(command) || command !== (await this.server.status()).ca_install_command) {
          throw new Error("命令与本地 CA 安装指令不匹配");
        }
        const terminal = vscode.window.createTerminal("Modweft CA");
        terminal.show(true);
        terminal.sendText(command, false);
        return;
      }
      case "openExternalUrl": {
        const url = new URL(request.args[0]);
        if (url.protocol !== "https:" && url.protocol !== "http:") throw new Error("仅允许打开 HTTP 或 HTTPS 链接");
        if (!await vscode.env.openExternal(vscode.Uri.parse(url.href))) throw new Error("无法打开外部链接");
        return;
      }
      case "openCallDetails": {
        const [id] = request.args;
        if (!id || typeof id !== "string") throw new Error("调用编号无效");
        const key = "call:" + id;
        const existing = this.panels.get(key);
        if (existing) existing.panel.reveal();
        else this.create(key, `Modweft · ${id}`, "/calls/" + encodeURIComponent(id));
        return;
      }
      case "promptReloadCursor":
        void this.promptReloadCursor(request.args[0]);
        return;
      case "restartServer":
        await this.server.restart();
        return;
      case "openLogs":
        this.server.showLogs();
        return;
      default:
        throw new Error("未知插件请求");
    }
  }

  dispose() {
    this.subscription.dispose();
    for (const { panel } of this.panels.values()) panel.dispose();
  }
}
