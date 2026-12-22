import { randomBytes } from "node:crypto";
import * as vscode from "vscode";
import type { CursorStatus } from "./serverManager";
import { routes, type WebviewHost } from "./webviewHost";

const labels = ["数据概览", "模型配置", "调用记录", "插件配置", "系统设置"];
const caLabels = { missing: "未初始化", untrusted: "未信任", ready: "已信任", invalid: "无效" };

export class SidebarViewProvider implements vscode.WebviewViewProvider {
  private view?: vscode.WebviewView;
  private status = ["启动中", "—", "—", "—"];

  constructor(private readonly host: WebviewHost) {}

  update(port?: number, cursor?: CursorStatus, failed = false) {
    this.status = [
      failed ? "连接失败" : port ? `运行中 · ${port}` : "启动中",
      cursor ? (cursor.settings_applied ? "已接管" : "未接管") : "—",
      cursor ? caLabels[cursor.ca] : "—",
      cursor ? String(cursor.configured_models) : "—",
    ];
    void this.view?.webview.postMessage(this.status);
  }

  resolveWebviewView(view: vscode.WebviewView) {
    this.view = view;
    view.webview.options = { enableScripts: true, localResourceRoots: [] };
    const listener = view.webview.onDidReceiveMessage(async action => {
      if (action === "ready") return view.webview.postMessage(this.status);
      if (routes.includes(action)) {
        try {
          await this.host.openDashboard(action);
        } catch (error) {
          void vscode.window.showErrorMessage(String(error));
        }
      } else if (["openDashboard", "restartServer", "showLogs"].includes(action)) {
        await vscode.commands.executeCommand("modweft." + action);
      }
    });
    view.onDidDispose(() => {
      listener.dispose();
      this.view = undefined;
    });
    const nonce = randomBytes(18).toString("base64");
    view.webview.html = `<!doctype html><html lang="zh-CN"><head>
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-${nonce}'">
<style>
body {padding: 8px 12px; color:var(--vscode-foreground);font:var(--vscode-font-size) var(--vscode-font-family)}
dl {margin:0 0 14px; padding:10px; border:1px solid var(--vscode-widget-border,var(--vscode-panel-border));border-radius:5px}
dl div {display:flex;justify-content:space-between;gap:6px;padding:4px 0;flex-wrap:wrap}
dt {color:var(--vscode-descriptionForeground)} dd {margin:0;font-variant-numeric:tabular-nums}
button {width:100%;border:0;border-radius:3px;padding:6px;margin-bottom:5px;cursor:pointer;font:inherit;color:var(--vscode-button-secondaryForeground);background:var(--vscode-button-secondaryBackground)}
button:hover {background:var(--vscode-button-secondaryHoverBackground)}
button:focus-visible {outline:1px solid var(--vscode-focusBorder);outline-offset:1px}
.primary {background:var(--vscode-button-background);color:var(--vscode-button-foreground)}
.primary:hover {background:var(--vscode-button-hoverBackground)}
nav {margin:10px 0;padding-bottom:8px;border-bottom:1px solid var(--vscode-panel-border)}
nav button {background:transparent;color:inherit;text-align:left}
nav button:hover {background:var(--vscode-list-hoverBackground)}
</style></head><body>
<dl>${["本地服务","Cursor","CA 证书","已配置模型"].map(label => `<div><dt>${label}</dt><dd>—</dd></div>`).join("")}</dl>
<button class="primary" value="openDashboard">打开完整控制台</button>
<nav>${routes.map((route,i) => `<button value="${route}">${labels[i]}</button>`).join("")}</nav>
<button value="restartServer">重启服务</button><button value="showLogs">查看日志</button>
<script nonce="${nonce}">
const api = acquireVsCodeApi();
document.querySelectorAll("button").forEach(button => button.onclick = () => api.postMessage(button.value));
window.addEventListener("message", e => document.querySelectorAll("dd").forEach((el,i) => el.textContent = e.data[i]));
api.postMessage("ready");
</script></body></html>`;
  }
}
