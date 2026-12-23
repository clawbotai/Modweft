<div align="center">
  <img src="apps/extension/icon.png" alt="Modweft Logo" width="88" height="88" />
  <h1>Modweft (Cursor BYOK)</h1>
  <p>Desktop extension for Cursor and VS Code to manage custom models, built-in auth channels, local CA proxy, and SQLite call traces.</p>
  <p>
    <a href="https://clawbotai.github.io/Modweft/">
      <img src="https://img.shields.io/badge/Landing_Page-Modweft-44e5a9?style=flat-square&labelColor=0c0f12" alt="Landing Page" />
    </a>
    <img src="https://img.shields.io/badge/Version-1.1.2-2ea043?style=flat-square&labelColor=0c0f12" alt="Version 1.1.2" />
    <img src="https://img.shields.io/badge/License-MIT-blue?style=flat-square&labelColor=0c0f12" alt="MIT License" />
    <img src="https://img.shields.io/badge/Server-Rust-dea584?style=flat-square&labelColor=0c0f12" alt="Rust" />
    <img src="https://img.shields.io/badge/Console-React-61dafb?style=flat-square&labelColor=0c0f12" alt="React" />
    <img src="https://img.shields.io/badge/Host-VS_Code_%5E1.85-007acc?style=flat-square&labelColor=0c0f12" alt="VS Code >= 1.85" />
  </p>
  <p>
    <a href="README.md">中文</a> · <strong>English</strong> · <a href="https://clawbotai.github.io/Modweft/">Landing Page</a> · <a href="https://github.com/clawbotai/Modweft/issues">Issues</a>
  </p>
</div>

---

Modweft brings a native Rust local proxy, CA certificate setup, model routing presets, and persistent call inspection into Cursor and VS Code. Multiple editor windows share a single leased local server process, and individual calls open in dedicated editor tabs.

## Key Features

- **Shared local server with window leases**: On startup, each window registers a lease and checks `/__call-details__/healthz`. Healthy instances are reused; closing the last window stops the server and cleans up proxy settings.
- **7 API-compatible presets**: Preconfigured dual-protocol (Anthropic and OpenAI-compatible) endpoints and model lists.
- **5 native Rust auth channels**: Compiled directly into `server/` with zero-IPC streaming via the shared `provider` layer.
- **Auditable CA and proxy takeover**: Pre-fills the root certificate trust command in your terminal so you can review and execute it manually.
- **SQLite call observability**: Inspect requests, timings, and errors in standalone editor tabs.

## Architecture

```text
apps/extension/     Extension host: commands, sidebar/status bar, server leases
  src/              Sidebar, status bar, lease manager, and postMessage bridge
  bin/              Staged platform-specific cursor-server binary
  web/              Staged static console assets
apps/web/           React console (models, plugins, call details, settings)
server/             Rust server (control API, proxy, CA, SQLite, 5 native auth plugins)
docs/               GitHub Pages landing page (static site)
```

```text
Window start → Register lease → Check runtime.json & /__call-details__/healthz
                              ├─ alive → Reuse process
                              └─ down  → Spawn extension mode → Capture port on CURSOR_BYOK_READY
Console iframe → Same-origin /__call-details__/api → Local server → SQLite / Providers
               → postMessage → Extension host → Terminal, clipboard, browser, call tabs
Window stop  → Release lease → Last window stops server & clears proxy config
```

## Supported Channels

- **API presets (7)**: Zhipu GLM, Kimi (Moonshot), DeepSeek, Volcengine Ark, MiniMax, Baidu Qianfan TokenPlan, Tencent Hunyuan TokenPlan.
- **Native Rust auth plugins (5)**: OpenAI Codex, Grok, WorkBuddy, DuMate, Qoder.

## Build & Package

Requirements: Node.js 22.13+, npm, stable Rust, and native build tools. On Windows, use a terminal with Make and POSIX utilities.

```sh
npm ci --prefix apps/web
npm install --prefix apps/extension
make check
make package-vsix
```

- `make package-vsix` produces `apps/extension/cursor-byok-1.1.2.vsix` (build separately per OS and CPU architecture).
- Debug locally with `make stage-extension build-extension` followed by `cursor --extensionDevelopmentPath="$PWD/apps/extension"`.

## Usage & Safety Notes

Download the package for your platform from [GitHub Releases](https://github.com/clawbotai/Modweft/releases/tag/v1.1.2) (includes `SHA256SUMS.txt`):

| Platform | Package |
| :--- | :--- |
| Windows x64 | [`cursor-byok-1.1.2-win32-x64.vsix`](https://github.com/clawbotai/Modweft/releases/download/v1.1.2/cursor-byok-1.1.2-win32-x64.vsix) |
| macOS Apple Silicon (ARM64) | [`cursor-byok-1.1.2-darwin-arm64.vsix`](https://github.com/clawbotai/Modweft/releases/download/v1.1.2/cursor-byok-1.1.2-darwin-arm64.vsix) |
| macOS Intel (x64) | [`cursor-byok-1.1.2-darwin-x64.vsix`](https://github.com/clawbotai/Modweft/releases/download/v1.1.2/cursor-byok-1.1.2-darwin-x64.vsix) |
| Linux x64 | [`cursor-byok-1.1.2-linux-x64.vsix`](https://github.com/clawbotai/Modweft/releases/download/v1.1.2/cursor-byok-1.1.2-linux-x64.vsix) |

1. Install the matching `.vsix` via **Install from VSIX...** in Cursor or VS Code.
2. Open **Modweft** from the activity bar, initialize the CA certificate, review the pre-filled command in your terminal, and press Enter to trust it.
3. Add a preset API key or authorize a built-in plugin, test connectivity, enable takeover, and reload the window (fully restart Cursor on first takeover).
4. Data and leases are stored under `~/.cursor-byok-v3/`. Back up existing Cursor proxy settings before enabling takeover. Disabling takeover clears proxy settings while keeping the trusted CA installed.

## Acknowledgements

Thanks to the open-source project [leookun/cursor-byok](https://github.com/leookun/cursor-byok) for its foundation and inspiration.

## License

[MIT License](LICENSE)
