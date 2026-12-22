import * as vscode from "vscode";
import type { CursorStatus, ServerManager } from "./serverManager";
import type { SidebarViewProvider } from "./sidebarView";

export class StatusBarController implements vscode.Disposable {
  private readonly item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right);
  private readonly subscription: vscode.Disposable;
  private readonly timer: NodeJS.Timeout;
  private loading = false;
  private disposed = false;

  constructor(private readonly server: ServerManager, private readonly sidebar: SidebarViewProvider) {
    this.item.command = "modweft.openDashboard";
    this.subscription = vscode.Disposable.from(
      vscode.window.onDidChangeWindowState(state => { if (state.focused) void this.refresh(); }),
      vscode.workspace.onDidChangeConfiguration(() => void this.refresh()),
      server.onDidChangeState(() => {
        this.render();
        if (server.getPort()) void this.refresh();
      }),
    );
    this.render();
    this.item.show();
    this.timer = setInterval(() => void this.refresh(), 30000);
  }

  private render(status?: CursorStatus, error?: unknown) {
    const port = this.server.getPort();
    this.item.text = error ? "$(warning) Modweft: 连接失败" : !status ? "$(sync~spin) Modweft: 启动中"
      : status.settings_applied ? "$(check) Modweft: 已接管" : "$(circle-outline) Modweft: 未接管";
    this.item.tooltip = error ? String(error) : port ? `Modweft · 127.0.0.1:${port}` : "Modweft";
    this.sidebar.update(port, status, !!error);
  }

  async refresh() {
    if (this.loading || this.disposed) return;
    this.loading = true;
    try {
      const status = await this.server.status();
      if (!this.disposed) this.render(status);
    } catch (error) {
      if (!this.disposed) {
        this.server.log(String(error));
        this.render(undefined, error);
      }
    } finally {
      this.loading = false;
    }
  }

  dispose() {
    this.disposed = true;
    clearInterval(this.timer);
    this.subscription.dispose();
    this.item.dispose();
  }
}
