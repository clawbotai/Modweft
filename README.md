<div align="center">
  <img src="apps/extension/icon.png" alt="Modweft Logo" width="88" height="88" />
  <h1>Modweft (Cursor BYOK)</h1>
  <p>在 Cursor 和 VS Code 中管理自定义模型、内置授权通道、本地 CA 代理与调用记录的桌面插件。</p>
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
    <strong>中文</strong> · <a href="README.en.md">English</a> · <a href="https://clawbotai.github.io/Modweft/">项目落地页</a> · <a href="https://github.com/clawbotai/Modweft/issues">问题反馈</a>
  </p>
</div>

---

Modweft 将本地 Rust 代理服务、CA 根证书管理、模型渠道配置与 SQLite 调用观测统一收拢进编辑器侧边栏与状态栏。多窗口共享同一份本地服务与租约，点击调用编号即可在独立标签页查看完整详情。

## 核心特性

- **多窗口共享本地服务**：窗口启动时登记租约并检查健康端点，存活则复用，失效则拉起插件模式服务；最后一个窗口关闭后停止服务并清理代理。
- **7 大兼容 API 预设**：内置 Anthropic 与 OpenAI 兼容双协议端点，开箱填入模型与上下文配置。
- **5 大原生 Rust 授权通道**：直接编译进后端服务，复用统一 `provider` 适配器，实现零 IPC 流式推理。
- **可审计的 CA 与代理接管**：初始化根证书后将信任命令预填进终端，由用户核对并手动回车执行。
- **调用详情独立观测**：本地 SQLite 持久化记录调用上下文，支持在独立编辑器标签页展开排障。

## 支持渠道

### API 兼容预设（7）

| 服务商 | 支持协议 | 代表预设模型 |
| :--- | :--- | :--- |
| 智谱 GLM | Anthropic / OpenAI | `glm-5.3`, `glm-5.2`, `glm-4.7` |
| Kimi (Moonshot) | Anthropic / OpenAI | `k3`, `kimi-for-coding` |
| DeepSeek | Anthropic / OpenAI | `deepseek-v4-pro`, `deepseek-v4-flash` |
| 火山引擎方舟 | Anthropic / OpenAI | `ark-code-latest` |
| MiniMax | Anthropic / OpenAI Responses | `MiniMax-M3`, `MiniMax-M2.7` |
| 百度千帆 TokenPlan | Anthropic / OpenAI | `qianfan-code-latest`, `ernie-5.5-flash-preview`, `deepseek-v4-pro` |
| 腾讯混元 TokenPlan | Anthropic / OpenAI | `auto`, `hy4`, `hy4-flash`, `deepseek-v4-pro`, `glm-5.2` |

### 内置原生 Rust 授权通道（5）

| 通道 | 集成方式 |
| :--- | :--- |
| OpenAI Codex | OAuth 授权、本地导入导出、模型目录同步、流式直连 |
| Grok | 会话刷新与统一 `provider` 调用桥接 |
| WorkBuddy | 原生 Rust 零 IPC 流式调用 |
| DuMate | 账号凭据管理与多账号候选回退 |
| Qoder | 本地凭据导入与模型清单自动同步 |

## 架构与数据流

```text
apps/extension/     插件宿主，注册命令、管理面板和本地服务租约
  src/              侧边栏、状态栏、进程租约和 postMessage 桥接
  bin/              打包时放入当前平台的 cursor-server
  web/              打包时放入静态控制台
apps/web/           React 控制台（模型预设、授权、调用详情和设置）
server/             Rust 服务（控制接口、代理、CA、SQLite 和 5 个内置授权通道）
docs/               GitHub Pages 项目落地页（静态站点）
```

```text
窗口启动 → 登记租约 → 检查 runtime.json 和 /__call-details__/healthz
                      ├─ 存活 → 复用进程
                      └─ 失效 → 启动插件模式 → 收到 CURSOR_BYOK_READY 后记录端口
控制台 iframe → 同源 /__call-details__/api → 本地服务 → SQLite / 模型渠道
             → postMessage → 插件宿主 → 终端、剪贴板、外部浏览器、详情页
窗口停用 → 释放租约 → 最后一个窗口退出时停止服务、清理代理
```

## 快速安装与使用

直接从 [GitHub Releases](https://github.com/clawbotai/Modweft/releases/tag/v1.1.2) 下载对应平台安装包（含 `SHA256SUMS.txt` 校验文件）：

| 平台 | 安装包 |
| :--- | :--- |
| Windows x64 | [`cursor-byok-1.1.2-win32-x64.vsix`](https://github.com/clawbotai/Modweft/releases/download/v1.1.2/cursor-byok-1.1.2-win32-x64.vsix) |
| macOS Apple Silicon (ARM64) | [`cursor-byok-1.1.2-darwin-arm64.vsix`](https://github.com/clawbotai/Modweft/releases/download/v1.1.2/cursor-byok-1.1.2-darwin-arm64.vsix) |
| macOS Intel (x64) | [`cursor-byok-1.1.2-darwin-x64.vsix`](https://github.com/clawbotai/Modweft/releases/download/v1.1.2/cursor-byok-1.1.2-darwin-x64.vsix) |
| Linux x64 | [`cursor-byok-1.1.2-linux-x64.vsix`](https://github.com/clawbotai/Modweft/releases/download/v1.1.2/cursor-byok-1.1.2-linux-x64.vsix) |

1. 在 Cursor 或 VS Code 的扩展面板中点击「…」→「Install from VSIX...」，选择与当前操作系统和 CPU 架构匹配的 `.vsix` 包。
2. 从活动栏打开 **Modweft** → **模型配置**。初始化 CA，核对预填命令后在终端手动按回车，完成系统信任并刷新状态。
3. 选择兼容预设填入 API Key，或在插件配置中完成授权。授权、下载运行时和模型测速可能需要联网。
4. 测试模型连通性后开启接管。按提示重载窗口，首次接管或未生效时完全重启 Cursor。在 VS Code 中操作时管理目标同样为 Cursor。

## 开发与打包

环境要求：Node.js 22.13+、npm、稳定版 Rust 和系统编译工具。Windows 下请使用带有 Make 和 POSIX 工具的终端。

```sh
npm ci --prefix apps/web
npm install --prefix apps/extension
make check
make package-vsix
```

常用命令：

- `make build-web`：构建控制台静态资源。
- `make build-server`：编译发布版 `cursor-server`。
- `make stage-extension`：构建并复制前端与服务到 `apps/extension/`。
- `make build-extension`：编译扩展宿主代码。
- `make package-vsix`：生成 `apps/extension/cursor-byok-1.1.2.vsix`（每种操作系统与 CPU 架构需分别构建）。
- 本地调试：执行 `make stage-extension build-extension` 后运行 `cursor --extensionDevelopmentPath="$PWD/apps/extension"`。未暂存时依次查找本仓库发布版、调试版服务和 `apps/web/dist`。
- 浏览器预览：`npm --prefix apps/web run dev:web`（普通服务模式；测试接管请使用插件模式）。

## 数据、安全与说明

- 所有数据、SQLite 记录、证书与窗口租约位于 `~/.cursor-byok-v3/`。
- 接管会改写 Cursor 用户代理配置，建议启用前提前备份已有设置。
- 停用接管将清理代理项，默认保留已安装的根证书。
- 请避免同时运行旧桌面程序。
- 系统设置提供更换端口、重启本地服务与查看日志入口（重启会中断所有窗口的进行中请求）。

## 致谢

感谢开源项目 [leookun/cursor-byok](https://github.com/leookun/cursor-byok) 为本项目提供的基础与启发。

## 许可

本项目基于 [MIT License](LICENSE) 开源。
