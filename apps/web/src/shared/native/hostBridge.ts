import { desktopPlatform, type DesktopPlatform } from "./platform";

export type HostInfo = {
  version: string;
  platform: DesktopPlatform;
  mode: "cursor-extension" | "browser";
  serverPort?: number;
};

type Arguments = {
  getHostInfo: [];
  openTerminalWithCommand: [command: string];
  copyText: [text: string];
  openExternalUrl: [url: string];
  openCallDetails: [callId: string];
  promptReloadCursor: [reason?: string];
  restartServer: [];
  openLogs: [];
};

export type HostRequest = {
  [K in keyof Arguments]: { type: "modweft.request"; id: string; method: K; args: Arguments[K] }
}[keyof Arguments];

export type HostResponse = { type: "modweft.response"; id: string; result?: HostInfo | void; error?: string };

export function isExtensionHost(): boolean {
  return window.parent !== window && new URLSearchParams(location.search).get("host") === "vscode";
}

function rpc<K extends keyof Arguments>(method: K, ...args: Arguments[K]): Promise<K extends "getHostInfo" ? HostInfo : void> {
  if (!isExtensionHost()) return Promise.reject(new Error("此操作需要在插件中执行"));
  return new Promise((resolve, reject) => {
    const id = crypto.randomUUID();
    const cleanup = () => {
      clearTimeout(timer);
      window.removeEventListener("message", receive);
    };
    function receive(event: MessageEvent<HostResponse>) {
      if (event.source !== window.parent || event.data?.type !== "modweft.response" || event.data.id !== id) return;
      cleanup();
      if (event.data.error) reject(new Error(event.data.error));
      else resolve(event.data.result as K extends "getHostInfo" ? HostInfo : void);
    }
    const timer = setTimeout(() => {
      cleanup();
      reject(new Error(`Modweft 请求超时 (${method})`));
    }, 60000);
    window.addEventListener("message", receive);
    window.parent.postMessage({ type: "modweft.request", id, method, args }, "*");
  });
}

export async function getHostInfo(): Promise<HostInfo> {
  if (isExtensionHost()) return rpc("getHostInfo");
  return { version: "dev", platform: desktopPlatform(), mode: "browser" };
}

export async function copyText(text: string): Promise<void> {
  return isExtensionHost() ? rpc("copyText", text) : navigator.clipboard.writeText(text);
}

export function openTerminalWithCommand(command: string): Promise<void> {
  return isExtensionHost() ? rpc("openTerminalWithCommand", command) : copyText(command);
}

export async function openExternalUrl(url: string): Promise<void> {
  if (isExtensionHost()) return rpc("openExternalUrl", url);
  if (!["http:", "https:"].includes(new URL(url).protocol)) throw new Error("仅允许打开 HTTP 或 HTTPS 链接");
  window.open(url, "_blank", "noopener,noreferrer");
}

export async function openCallDetails(callId: string): Promise<void> {
  if (isExtensionHost()) return rpc("openCallDetails", callId);
  const url = new URL(location.href);
  url.hash = `/calls/${encodeURIComponent(callId)}`;
  return openExternalUrl(url.href);
}

export async function promptReloadCursor(reason?: string): Promise<void> {
  if (isExtensionHost()) await rpc("promptReloadCursor", reason);
}

export const restartServer = () => rpc("restartServer");
export const openLogs = () => rpc("openLogs");

export function connectDashboard(refresh: () => void) {
  if (!isExtensionHost()) return;
  const reportRoute = () => window.parent.postMessage({ type: "modweft.route", route: location.hash.slice(1) || "/" }, "*");
  window.addEventListener("hashchange", reportRoute);
  window.addEventListener("message", event => {
    if (event.source === window.parent && event.data?.type === "modweft.refresh") refresh();
  });
  reportRoute();
}
