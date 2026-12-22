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
  readText: [];
  openExternalUrl: [url: string];
  openCallDetails: [callId: string];
  promptReloadCursor: [reason?: string];
  restartServer: [];
  openLogs: [];
};

export type HostRequest = {
  [K in keyof Arguments]: { type: "modweft.request"; id: string; method: K; args: Arguments[K] }
}[keyof Arguments];

export type HostResponse = { type: "modweft.response"; id: string; result?: HostInfo | string | void; error?: string };

export function isExtensionHost(): boolean {
  return window.parent !== window && new URLSearchParams(location.search).get("host") === "vscode";
}

function rpc<K extends keyof Arguments>(method: K, ...args: Arguments[K]): Promise<K extends "getHostInfo" ? HostInfo : K extends "readText" ? string : void> {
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
      else resolve(event.data.result as K extends "getHostInfo" ? HostInfo : K extends "readText" ? string : void);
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

export async function readText(): Promise<string> {
  return isExtensionHost() ? rpc("readText") : navigator.clipboard.readText();
}

function setEditableValue(el: HTMLInputElement | HTMLTextAreaElement, value: string, caret: number) {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
  if (setter) setter.call(el, value);
  else el.value = value;
  el.dispatchEvent(new Event("input", { bubbles: true }));
  try {
    el.setSelectionRange(caret, caret);
  } catch {
    // Some input types (e.g. number) do not support setSelectionRange.
  }
}

/**
 * VS Code / Cursor intercepts Cmd/Ctrl+C/V/X/A at the Electron menu level before
 * they reach a cross-origin iframe inside a webview. Bridge those shortcuts through
 * the extension host clipboard API for editable inputs.
 */
export function installClipboardShortcuts() {
  if (!isExtensionHost()) return;
  window.addEventListener("keydown", (event) => {
    if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
    const target = event.target;
    if (!(target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement)) return;
    if (target.disabled || target.type === "file" || target.type === "checkbox" || target.type === "radio") return;
    const key = event.key.toLowerCase();
    if (key === "a") {
      event.preventDefault();
      target.select();
      return;
    }
    if (key === "c" || key === "x") {
      const start = target.selectionStart ?? 0;
      const end = target.selectionEnd ?? 0;
      const selected = start !== end ? target.value.slice(start, end) : "";
      if (!selected) return;
      event.preventDefault();
      void copyText(selected);
      if (key === "x" && !target.readOnly) {
        setEditableValue(target, target.value.slice(0, start) + target.value.slice(end), start);
      }
      return;
    }
    if (key === "v" && !target.readOnly) {
      event.preventDefault();
      const start = target.selectionStart ?? target.value.length;
      const end = target.selectionEnd ?? target.value.length;
      void readText().then((clip) => {
        if (typeof clip !== "string" || !clip) return;
        const text = target instanceof HTMLInputElement ? clip.replace(/[\r\n]+/g, "") : clip;
        const next = target.value.slice(0, start) + text + target.value.slice(end);
        setEditableValue(target, next, start + text.length);
      }).catch(() => undefined);
    }
  }, true);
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
