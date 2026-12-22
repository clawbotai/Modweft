import { spawn } from "node:child_process";
import { existsSync, promises as fs } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import * as vscode from "vscode";

type Runtime = { pid: number; port: number; version: string };
export type CursorStatus = {
  settings_applied: boolean;
  ca: "missing" | "untrusted" | "ready" | "invalid";
  configured_models: number;
  ca_install_command: string | null;
};

const root = join(homedir(), ".cursor-byok-v3");
const runtimeFile = join(root, "runtime.json");
const leases = join(root, "leases");
const lease = join(leases, String(process.pid));
const lock = join(root, "runtime.lock");
const baseUrl = (port: number) => `http://127.0.0.1:${port}`;

function alive(pid: number): boolean {
  if (!Number.isSafeInteger(pid) || pid <= 1) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ESRCH") return false;
    throw error;
  }
}

// 发布带 PID 的硬链接，其他窗口不会读到空锁文件。
async function exclusive<T>(action: () => Promise<T>): Promise<T> {
  await fs.mkdir(leases, { recursive: true, mode: 0o700 });
  const owner = join(root, `owner-${process.pid}`);
  if (!existsSync(owner)) await fs.writeFile(owner, String(process.pid));
  const deadline = Date.now() + 60000;
  for (;;) {
    try {
      await fs.link(owner, lock);
      break;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
      try {
        if (!alive(Number(await fs.readFile(lock, "utf8")))) await fs.unlink(lock);
      } catch (readError) {
        if ((readError as NodeJS.ErrnoException).code !== "ENOENT") throw readError;
      }
      if (Date.now() > deadline) throw new Error("等待其他窗口释放服务锁超时");
      await delay(80);
    }
  }
  try {
    for (const name of await fs.readdir(leases)) {
      if (!alive(Number(name))) {
        await fs.unlink(join(leases, name));
        await fs.rm(join(root, `owner-${name}`), { force: true });
      }
    }
    return await action();
  } finally {
    await fs.unlink(lock);
  }
}

export class ServerManager {
  private readonly output = vscode.window.createOutputChannel("Modweft");
  private readonly changes = new vscode.EventEmitter<void>();
  readonly onDidChangeState = this.changes.event;
  private current?: Runtime;
  private closed = false;
  private detachLogs?: () => void;

  constructor(private readonly extensionPath: string, readonly version: string) {}

  getPort() { return this.current?.port; }
  getBaseUrl() {
    if (!this.current) throw new Error("本地服务尚未就绪");
    return baseUrl(this.current.port);
  }
  showLogs() { this.output.show(true); }
  log(message: string) { this.output.appendLine(message); }

  private update(next?: Runtime) {
    const changed = next?.pid !== this.current?.pid || next?.port !== this.current?.port;
    this.current = next;
    if (changed) {
      if (next) this.log(`已连接本地服务 PID ${next.pid}，端口 ${next.port}`);
      this.changes.fire();
    }
  }

  private async discover(): Promise<Runtime | undefined> {
    if (!existsSync(runtimeFile)) return;
    let runtime: Runtime;
    try {
      runtime = JSON.parse(await fs.readFile(runtimeFile, "utf8"));
    } catch (error) {
      if (!(error instanceof SyntaxError)) throw error;
      this.log(`运行信息损坏，重新启动服务。 ${error}`);
      return;
    }
    if (!alive(runtime?.pid) || !Number.isInteger(runtime.port) || runtime.port < 1 || runtime.port > 65535) return;
    // PID 可能被系统复用，发信号前需和服务返回的 PID 核对。
    try {
      const response = await fetch(`${baseUrl(runtime.port)}/__call-details__/healthz`, {
        signal: AbortSignal.timeout(3000), redirect: "error",
      });
      if (response.status !== 200 || (await response.json()).pid !== runtime.pid) {
        this.log("健康检查未匹配本地服务");
        return;
      }
    } catch (error) {
      this.log(`健康检查失败。 ${error}`);
      return;
    }
    if (runtime.version === this.version) return runtime;
    this.log("插件版本已变化，正在重启本地服务");
    await this.stop(runtime);
  }

  private async start(): Promise<Runtime> {
    const name = process.platform === "win32" ? "cursor-server.exe" : "cursor-server";
    const binary = ["bin", "../../target/release", "../../target/debug"]
      .map(dir => join(this.extensionPath, dir, name)).find(existsSync);
    const web = ["web", "../web/dist"].map(dir => join(this.extensionPath, dir))
      .find(dir => existsSync(join(dir, "index.html")));
    if (!binary || !web) throw new Error("未找到服务或前端资源，请重新安装插件或执行 make stage-extension");

    const child = spawn(binary, ["--extension-mode", "--console-dir", web, "--app-version", this.version], {
      detached: true, windowsHide: true, stdio: ["ignore", "pipe", "pipe"],
    });
    child.unref();
    this.detachLogs?.();
    this.detachLogs = () => {
      child.stdout.destroy();
      child.stderr.destroy();
    };
    const stdout = createInterface({ input: child.stdout });
    const stderr = createInterface({ input: child.stderr });
    stderr.on("line", line => { if (!this.closed) this.log(line); });
    const prefix = "CURSOR_BYOK_READY ";
    try {
      const runtime = await new Promise<Runtime>((resolve, reject) => {
        const timeout = setTimeout(() => reject(new Error("本地服务启动超时")), 30000);
        child.once("error", error => {
          clearTimeout(timeout);
          reject(error);
        });
        child.once("exit", (code, signal) => {
          clearTimeout(timeout);
          const message = `本地服务已退出 (${code ?? signal})`;
          reject(new Error(message));
          if (!this.closed) {
            this.log(message);
            if (this.current?.pid === child.pid) this.update();
          }
        });
        stdout.on("line", line => {
          if (!this.closed) this.log(line);
          if (!line.startsWith(prefix)) return;
          clearTimeout(timeout);
          try {
            const { port, pid } = JSON.parse(line.slice(prefix.length));
            if (pid !== child.pid || !Number.isInteger(port) || port < 1 || port > 65535) {
              throw new Error("无效的服务就绪信号");
            }
            resolve({ pid, port, version: this.version });
          } catch (error) {
            reject(error);
          }
        });
      });
      await fs.writeFile(runtimeFile + ".tmp", JSON.stringify(runtime), { mode: 0o600 });
      await fs.rename(runtimeFile + ".tmp", runtimeFile);
      return runtime;
    } catch (error) {
      child.kill("SIGTERM");
      throw error;
    }
  }

  private async stop(runtime?: Runtime) {
    if (runtime) {
      const signal = (sig: NodeJS.Signals) => {
        try {
          process.kill(runtime.pid, sig);
        } catch (error) {
          if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error;
        }
      };
      signal("SIGTERM");
      const deadline = Date.now() + 12000;
      while (alive(runtime.pid) && Date.now() < deadline) await delay(100);
      if (alive(runtime.pid)) {
        this.log("等待服务退出超时，强制结束进程");
        signal("SIGKILL");
      }
    }
    await fs.rm(runtimeFile, { force: true });
    this.update();
  }

  ensureRunning(restart = false): Promise<string> {
    return exclusive(async () => {
      if (this.closed) throw new Error("插件已停用");
      if (!existsSync(lease)) await fs.writeFile(lease, String(process.pid));
      const runtime = await this.discover();
      if (restart) await this.stop(runtime);
      this.update(!restart && runtime ? runtime : await this.start());
      return this.getBaseUrl();
    });
  }

  restart() { return this.ensureRunning(true); }

  async status(enabled?: boolean): Promise<CursorStatus> {
    if (!this.current || !alive(this.current.pid)) await this.ensureRunning();
    const path = enabled === undefined ? "status" : "enabled";
    const response = await fetch(`${this.getBaseUrl()}/__call-details__/api/harness/cursor/${path}`, {
      signal: AbortSignal.timeout(15000),
      redirect: "error",
      ...(enabled === undefined ? {} : {
        method: "PUT", headers: { "content-type": "application/json" }, body: JSON.stringify({ enabled }),
      }),
    });
    if (!response.ok) throw new Error(await response.text());
    return response.json();
  }

  async dispose() {
    this.closed = true;
    try {
      await exclusive(async () => {
        await fs.rm(lease, { force: true });
        if (!(await fs.readdir(leases)).length) await this.stop(await this.discover());
      });
    } finally {
      await fs.rm(join(root, `owner-${process.pid}`), { force: true }).catch(() => {});
      this.detachLogs?.();
      this.changes.dispose();
      this.output.dispose();
    }
  }
}
