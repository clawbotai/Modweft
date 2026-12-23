const apiPresets = [
  {
    name: "智谱 GLM",
    icon: "./assets/providers/zhipu.svg",
    protocols: "Anthropic / OpenAI",
    models: "glm-5.3, glm-5.2, glm-4.7",
    note: "支持 GLM Coding Plan 专属 API Key 接入",
  },
  {
    name: "Kimi (Moonshot)",
    icon: "./assets/providers/kimi.svg",
    protocols: "Anthropic / OpenAI",
    models: "k3, kimi-for-coding",
    note: "内置 api.kimi.com/coding 双协议端点",
  },
  {
    name: "DeepSeek",
    icon: "./assets/providers/deepseek.svg",
    protocols: "Anthropic / OpenAI",
    models: "deepseek-v4-pro, deepseek-v4-flash",
    note: "支持百万级上下文窗口预设配置",
  },
  {
    name: "火山引擎方舟",
    icon: "./assets/providers/huoshan.png",
    protocols: "Anthropic / OpenAI",
    models: "ark-code-latest",
    note: "通过火山方舟 Coding Plan 统一路由多款代码模型",
  },
  {
    name: "MiniMax",
    icon: "./assets/providers/minimax.svg",
    protocols: "Anthropic / Responses",
    models: "MiniMax-M3, MiniMax-M2.7",
    note: "适配 Coding Plan 与 OpenAI Responses 协议",
  },
  {
    name: "百度千帆 TokenPlan",
    icon: "./assets/providers/qianfan.svg",
    protocols: "Anthropic / OpenAI",
    models: "qianfan-code-latest, ernie-5.5-flash-preview, deepseek-v4-pro",
    note: "内置个人版路径，企业版将 personal 替换为 team",
  },
  {
    name: "腾讯混元 TokenPlan",
    icon: "./assets/providers/hunyuan.svg",
    protocols: "Anthropic / OpenAI",
    models: "auto, hy4, hy4-flash, deepseek-v4-pro, glm-5.2",
    note: "支持 TokenHub sk-tp- 专属 Key 与自动路由",
  },
];

const authPlugins = [
  {
    name: "OpenAI Codex",
    icon: "./assets/plugins/codex.svg",
    protocols: "原生 Rust 授权",
    models: "同步账号可用模型目录",
    note: "支持 OAuth 授权、本地导入导出与流式直连",
  },
  {
    name: "Grok",
    icon: "./assets/plugins/grok.svg",
    protocols: "原生 Rust 授权",
    models: "同步账号可用模型目录",
    note: "内置会话刷新与统一 provider 调用桥接",
  },
  {
    name: "WorkBuddy",
    icon: "./assets/plugins/workbuddy.svg",
    protocols: "原生 Rust 授权",
    models: "同步账号可用模型目录",
    note: "零 IPC 转发，直接复用 Rust 流式引擎",
  },
  {
    name: "DuMate",
    icon: "./assets/plugins/dumate.svg",
    protocols: "原生 Rust 授权",
    models: "同步账号可用模型目录",
    note: "支持账号凭据管理与多账号轮询回退",
  },
  {
    name: "Qoder",
    icon: "./assets/plugins/qoder.svg",
    protocols: "原生 Rust 授权",
    models: "同步账号可用模型目录",
    note: "支持本地凭据导入与模型清单自动同步",
  },
];

const stageViews = {
  presets: () => `
    <table class="stage-table">
      <thead>
        <tr>
          <th>预设渠道</th>
          <th>协议</th>
          <th>代表模型</th>
          <th>说明</th>
        </tr>
      </thead>
      <tbody>
        ${apiPresets
          .slice(0, 5)
          .map(
            (p) => `
          <tr>
            <td><span class="row-brand"><img src="${p.icon}" alt="${p.name}" />${p.name}</span></td>
            <td class="muted">${p.protocols}</td>
            <td class="mono">${p.models.split(", ")[0]}</td>
            <td class="muted">${p.note}</td>
          </tr>
        `,
          )
          .join("")}
      </tbody>
    </table>
  `,
  plugins: () => `
    <table class="stage-table">
      <thead>
        <tr>
          <th>授权通道</th>
          <th>运行时</th>
          <th>能力</th>
        </tr>
      </thead>
      <tbody>
        ${authPlugins
          .map(
            (p) => `
          <tr>
            <td><span class="row-brand"><img src="${p.icon}" alt="${p.name}" />${p.name}</span></td>
            <td class="mono">${p.protocols}</td>
            <td class="muted">${p.note}</td>
          </tr>
        `,
          )
          .join("")}
      </tbody>
    </table>
  `,
  flow: () => `
    <div class="stage-flow-grid">
      <div class="stage-flow-col">
        <h4>1. 窗口租约管理</h4>
        <p>每个编辑器窗口启动时写入租约并检查健康端点，复用已有服务或拉起插件模式进程。</p>
        <code>/__call-details__/healthz</code>
      </div>
      <div class="stage-flow-col">
        <h4>2. 同源控制与代理</h4>
        <p>控制台 iframe 通过同源 API 操作 SQLite、模型配置、CA 初始化与代理接管。</p>
        <code>/__call-details__/api</code>
      </div>
      <div class="stage-flow-col">
        <h4>3. 宿主能力桥接</h4>
        <p>剪贴板、终端预填命令、外部浏览器授权与独立调用详情标签页统一走 postMessage。</p>
        <code>apps/extension/src/webviewHost.ts</code>
      </div>
    </div>
  `,
  calls: () => `
    <table class="stage-table">
      <thead>
        <tr>
          <th>观测维度</th>
          <th>存储位置</th>
          <th>交互方式</th>
        </tr>
      </thead>
      <tbody>
        <tr>
          <td>调用记录与请求参数</td>
          <td class="mono">~/.cursor-byok-v3/</td>
          <td class="muted">SQLite 持久化，按调用编号在独立标签页展开</td>
        </tr>
        <tr>
          <td>模型连通性测速</td>
          <td class="mono">control/models.rs</td>
          <td class="muted">开启接管前可直接在控制台验证端点与凭证</td>
        </tr>
        <tr>
          <td>本地服务日志与重启</td>
          <td class="mono">modweft.showLogs</td>
          <td class="muted">命令面板或系统设置页面随时查看与重启服务</td>
        </tr>
      </tbody>
    </table>
  `,
};

const archDetails = {
  extension: {
    title: "扩展宿主：apps/extension/",
    desc: "负责 VS Code 与 Cursor 宿主生命周期、活动栏与状态栏入口、多窗口租约管理，以及向控制台提供终端、剪贴板与外部浏览器桥接。",
    tree: `apps/extension/
  src/extension.ts      注册命令与激活入口
  src/serverManager.ts  租约登记、健康检查与 cursor-server 托管
  src/sidebarView.ts    侧边栏视图与控制台拉起
  src/statusBar.ts      状态栏接管状态与快捷入口
  src/webviewHost.ts    iframe 与宿主 postMessage 通信
  bin/ & web/           打包阶段放入编译产物`,
  },
  web: {
    title: "控制台界面：apps/web/",
    desc: "基于 React 的静态前端，打包后由本地 Rust 服务同源托管。包含模型预设、授权通道管理、调用详情查看与系统设置。",
    tree: `apps/web/src/
  features/models/      7 大兼容预设、模型编辑与连通性测试
  features/plugins/     5 大内置授权通道的 OAuth 与导入管理
  features/calls/       调用列表与独立标签页详情查看
  features/settings/    CA、代理端口、重启与日志入口
  shared/utils/modelPresets.ts`,
  },
  server: {
    title: "原生服务：server/",
    desc: "稳定版 Rust 编写的核心后端，统一承载代理转发、协议适配、CA 管理、SQLite 存储与五个原生授权插件。",
    tree: `server/src/
  api/cursor/        Cursor 代理、SSE 与 bidi 接口
  control/           控制台 API（模型/插件/设置/调用）
  local_app/         CA 根证书与代理配置写入/清理
  plugin/providers/  Codex / Grok / WorkBuddy / DuMate / Qoder
  provider/          Anthropic / OpenAI Chat / Responses
  store/             SQLite 状态与调用记录持久化`,
  },
};

const renderMatrix = (kind) => {
  const container = document.getElementById("matrix-surface");
  const list = kind === "plugins" ? authPlugins : apiPresets;
  container.innerHTML = list
    .map(
      (item) => `
      <div class="matrix-row">
        <div class="matrix-name">
          <img src="${item.icon}" alt="${item.name}" />
          <span>${item.name}</span>
        </div>
        <div class="matrix-models">${item.models}</div>
        <div class="matrix-hint">${item.protocols} / ${item.note}</div>
      </div>
    `,
    )
    .join("");
};

const renderStage = (kind) => {
  const body = document.getElementById("stage-body");
  body.innerHTML = stageViews[kind]();
};

const renderArch = (key) => {
  const detail = archDetails[key];
  const target = document.getElementById("arch-detail");
  target.innerHTML = `
    <h3>${detail.title}</h3>
    <p>${detail.desc}</p>
    <pre class="arch-tree"><code>${detail.tree}</code></pre>
  `;
};

const bindTabs = (selector, attr, onChange) => {
  const buttons = Array.from(document.querySelectorAll(selector));
  buttons.forEach((btn) => {
    btn.addEventListener("click", () => {
      buttons.forEach((b) => b.setAttribute("aria-selected", String(b === btn)));
      onChange(btn.getAttribute(attr));
    });
  });
};

// Initial render
renderStage("presets");
renderMatrix("presets");
renderArch("extension");

// Wire interactive controls
bindTabs("[data-stage-tab]", "data-stage-tab", renderStage);
bindTabs("[data-matrix-tab]", "data-matrix-tab", renderMatrix);
bindTabs("[data-arch-tab]", "data-arch-tab", renderArch);

// Header scrolled state
const header = document.getElementById("site-header");
const updateHeader = () => {
  header.classList.toggle("scrolled", window.scrollY > 12);
};
updateHeader();
window.addEventListener("scroll", updateHeader, { passive: true });

// Copy command buttons
document.querySelectorAll("[data-copy-target]").forEach((btn) => {
  btn.addEventListener("click", async () => {
    const id = btn.getAttribute("data-copy-target");
    const el = document.getElementById(id);
    if (!el) return;
    try {
      await navigator.clipboard.writeText(el.innerText.trim());
      const prev = btn.textContent;
      btn.textContent = "已复制";
      window.setTimeout(() => {
        btn.textContent = prev;
      }, 1500);
    } catch {
      btn.textContent = "请手动复制";
    }
  });
});
