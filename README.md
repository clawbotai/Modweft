# Modweft (Cursor BYOK)

Cursor 和 VS Code 桌面插件。活动栏和状态栏打开同一个控制台，调用详情按调用编号在独立标签页打开。

```text
apps/extension/     插件宿主，注册命令、管理面板和本地服务
  src/              侧边栏、状态栏、进程租约和消息处理
  bin/              打包时放入当前平台的 cursor-server
  web/              打包时放入静态控制台
apps/web/           React 控制台、统计图表、模型、授权、调用详情和设置
server/             Rust 服务，提供控制接口、代理、CA、SQLite 和内置授权插件
```

```text
窗口启动 → 登记租约 → 检查 runtime.json 和 /__call-details__/healthz
                      ├─ 存活 → 复用进程
                      └─ 失效 → 启动插件模式 → 收到 CURSOR_BYOK_READY 后记录端口
控制台 iframe → 同源 /__call-details__/api → 本地服务 → SQLite / 模型渠道
             → postMessage → 插件宿主 → 终端、剪贴板、外部浏览器、详情页
窗口停用 → 释放租约 → 最后一个窗口退出时停止服务、清理代理
```

## 开发和打包

使用 Node.js 22.13+、npm、稳定版 Rust 和系统编译工具。Windows 下请使用带有 Make 和 POSIX 工具的终端。

```sh
npm ci --prefix apps/web
npm install --prefix apps/extension
make check
make package-vsix
```

- `make build-web` 构建控制台，`make build-server` 编译发布版服务。
- `make stage-extension` 构建并复制前端与服务，`make build-extension` 编译宿主。
- `make package-vsix` 生成 `apps/extension/cursor-byok-1.1.2.vsix`，每种操作系统和 CPU 架构需分别构建。
- 开发调试可执行 `make stage-extension build-extension` 后用 `cursor --extensionDevelopmentPath="$PWD/apps/extension"` 启动。未暂存时依次查找本仓库发布版、调试版服务和 `apps/web/dist`。
- `npm --prefix apps/web run dev:web` 可预览浏览器版，使用普通服务模式。测试接管请使用插件模式，普通模式保留原来的 Cursor 进程处理行为。

## 安装和使用

1. 在 Cursor 或 VS Code 的扩展面板中点「…」→「Install from VSIX...」，选择与本机匹配的包。
2. 从活动栏打开 Modweft → 模型配置。初始化 CA，核对预填命令后在终端手动按回车，完成系统信任并刷新状态。
3. 添加兼容模型或在插件配置中初始化运行时并授权。授权、下载运行时和模型测速可能需要联网。
4. 测试模型后开启接管。按提示重载窗口，首次接管或未生效时完全重启 Cursor。VS Code 中的管理目标也是 Cursor。

数据和租约位于 `~/.cursor-byok-v3/`。请避免同时运行旧桌面程序。接管会改写 Cursor 代理配置，建议提前备份已有设置。停用接管将清理代理项，保留已安装的 CA。系统设置可更换端口、重启本地服务或查看日志。重启会中断所有窗口的进行中请求。
