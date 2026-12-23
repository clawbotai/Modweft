const apiPresets = [
  {
    name: "智谱 GLM",
    icon: "./assets/providers/zhipu.svg",
    protocols: "Anthropic / OpenAI",
    endpoint: "https://open.bigmodel.cn/api/anthropic",
    models: "glm-5.3, glm-5.2, glm-4.7",
    note: "支持 GLM Coding Plan 专属 API Key 接入",
  },
  {
    name: "Kimi (Moonshot)",
    icon: "./assets/providers/kimi.svg",
    protocols: "Anthropic / OpenAI",
    endpoint: "https://api.kimi.com/coding",
    models: "k3, kimi-for-coding",
    note: "内置 api.kimi.com/coding 双协议端点",
  },
  {
    name: "DeepSeek",
    icon: "./assets/providers/deepseek.svg",
    protocols: "Anthropic / OpenAI",
    endpoint: "https://api.deepseek.com/anthropic",
    models: "deepseek-v4-pro, deepseek-v4-flash",
    note: "支持百万级上下文窗口预设配置",
  },
  {
    name: "火山引擎方舟",
    icon: "./assets/providers/huoshan.png",
    protocols: "Anthropic / OpenAI",
    endpoint: "https://ark.cn-beijing.volces.com/api/coding",
    models: "ark-code-latest",
    note: "通过火山方舟 Coding Plan 统一路由多款代码模型",
  },
  {
    name: "MiniMax",
    icon: "./assets/providers/minimax.svg",
    protocols: "Anthropic / Responses",
    endpoint: "https://api.minimaxi.com/anthropic",
    models: "MiniMax-M3, MiniMax-M2.7",
    note: "适配 Coding Plan 与 OpenAI Responses 协议",
  },
  {
    name: "百度千帆 TokenPlan",
    icon: "./assets/providers/qianfan.svg",
    protocols: "Anthropic / OpenAI",
    endpoint: "https://qianfan.baidubce.com/anthropic/tokenplan/personal",
    models: "qianfan-code-latest, ernie-5.5-flash-preview, deepseek-v4-pro",
    note: "内置个人版路径，企业版将 personal 替换为 team",
  },
  {
    name: "腾讯混元 TokenPlan",
    icon: "./assets/providers/hunyuan.svg",
    protocols: "Anthropic / OpenAI",
    endpoint: "https://tokenhub.tencentmaas.com/plan/anthropic",
    models: "auto, hy4, hy4-flash, deepseek-v4-pro, glm-5.2",
    note: "支持 TokenHub sk-tp- 专属 Key 与自动路由",
  },
];

const authPlugins = [
  {
    name: "OpenAI Codex",
    icon: "./assets/plugins/codex.svg",
    protocols: "原生 Rust 授权",
    endpoint: "server/src/plugin/providers/codex.rs",
    models: "自动同步账号可用模型目录",
    note: "支持 OAuth 授权、本地导入导出与流式直连",
  },
  {
    name: "Grok",
    icon: "./assets/plugins/grok.svg",
    protocols: "原生 Rust 授权",
    endpoint: "server/src/plugin/providers/grok.rs",
    models: "自动同步账号可用模型目录",
    note: "内置会话刷新与统一 provider 调用桥接",
  },
  {
    name: "WorkBuddy",
    icon: "./assets/plugins/workbuddy.svg",
    protocols: "原生 Rust 授权",
    endpoint: "server/src/plugin/providers/workbuddy.rs",
    models: "自动同步账号可用模型目录",
    note: "零 IPC 转发，直接复用 Rust 流式引擎",
  },
  {
    name: "DuMate",
    icon: "./assets/plugins/dumate.svg",
    protocols: "原生 Rust 授权",
    endpoint: "server/src/plugin/providers/dumate.rs",
    models: "自动同步账号可用模型目录",
    note: "支持账号凭据管理与多账号候选回退",
  },
  {
    name: "Qoder",
    icon: "./assets/plugins/qoder.svg",
    protocols: "原生 Rust 授权",
    endpoint: "server/src/plugin/providers/qoder.rs",
    models: "自动同步账号可用模型目录",
    note: "支持本地凭据导入与模型清单自动同步",
  },
];

const archDetails = {
  extension: {
    title: "扩展宿主：apps/extension/",
    desc: "负责 Cursor 与 VS Code 宿主生命周期、活动栏与状态栏入口、多窗口租约管理，以及终端、剪贴板与外部浏览器桥接。",
    tree: `apps/extension/
  src/extension.ts      注册命令与激活入口
  src/serverManager.ts  租约登记、健康检查与服务托管
  src/sidebarView.ts    侧边栏视图与控制台拉起
  src/statusBar.ts      状态栏接管状态与快捷入口
  src/webviewHost.ts    iframe 与宿主 postMessage 通信
  bin/ & web/           打包阶段放入编译产物`,
  },
  web: {
    title: "控制台界面：apps/web/",
    desc: "基于 React 的静态前端，打包后由本地 Rust 服务同源托管。涵盖模型预设、授权管理、调用详情与系统设置。",
    tree: `apps/web/src/
  features/models/      7 大兼容预设、模型编辑与测速
  features/plugins/     5 大内置授权通道 OAuth 与导入
  features/calls/       调用列表与独立标签页详情查看
  features/settings/    CA、代理端口、重启与日志入口
  shared/utils/         modelPresets.ts 端点预设定义`,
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

/* Workbench state */
let wbMode = "presets";
let wbIndex = 0;

const wbListEl = document.getElementById("wb-list");
const wbRoleEl = document.getElementById("wb-target-role");
const wbNameEl = document.getElementById("wb-target-name");
const wbProtoEl = document.getElementById("wb-target-protocol");
const wbEndpointEl = document.getElementById("wb-endpoint");
const wbModelsEl = document.getElementById("wb-models");
const wbNoteEl = document.getElementById("wb-note");

const currentWbList = () => (wbMode === "plugins" ? authPlugins : apiPresets);

const renderWorkbenchDetail = () => {
  const item = currentWbList()[wbIndex] || currentWbList()[0];
  wbRoleEl.textContent = wbMode === "plugins" ? "内置授权通道" : "兼容 API 预设";
  wbNameEl.textContent = item.name;
  wbProtoEl.textContent = item.protocols;
  wbEndpointEl.textContent = item.endpoint;
  wbModelsEl.textContent = item.models;
  wbNoteEl.textContent = item.note;
};

const renderWorkbenchList = () => {
  const list = currentWbList();
  wbListEl.innerHTML = list
    .map(
      (item, idx) => `
      <button type="button" role="tab" class="wb-item" aria-selected="${idx === wbIndex}" data-wb-idx="${idx}">
        <span class="icon-chip"><img src="${item.icon}" alt="" /></span>
        <span>${item.name}</span>
      </button>
    `,
    )
    .join("");

  wbListEl.querySelectorAll("[data-wb-idx]").forEach((btn) => {
    btn.addEventListener("click", () => {
      wbIndex = Number(btn.getAttribute("data-wb-idx"));
      wbListEl.querySelectorAll("[data-wb-idx]").forEach((b, i) => {
        b.setAttribute("aria-selected", String(i === wbIndex));
      });
      renderWorkbenchDetail();
    });
  });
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

const renderMatrix = (mode) => {
  const list = mode === "plugins" ? authPlugins : apiPresets;
  document.getElementById("matrix-rows").innerHTML = list
    .map(
      (item) => `
      <div class="matrix-row">
        <div class="matrix-brand">
          <img src="${item.icon}" alt="${item.name}" />
          <span>${item.name}</span>
        </div>
        <div class="matrix-models">${item.models}</div>
        <div class="matrix-desc">${item.protocols} · ${item.note}</div>
      </div>
    `,
    )
    .join("");
};

const renderArch = (key) => {
  const detail = archDetails[key];
  document.getElementById("arch-panel").innerHTML = `
    <h3>${detail.title}</h3>
    <p>${detail.desc}</p>
    <pre class="arch-tree"><code>${detail.tree}</code></pre>
  `;
};

/* Initial renders */
renderWorkbenchList();
renderWorkbenchDetail();
renderMatrix("presets");
renderArch("extension");

/* Wire interactions */
bindTabs("[data-wb-mode]", "data-wb-mode", (mode) => {
  wbMode = mode;
  wbIndex = 0;
  renderWorkbenchList();
  renderWorkbenchDetail();
});
bindTabs("[data-matrix-tab]", "data-matrix-tab", renderMatrix);
bindTabs("[data-arch-tab]", "data-arch-tab", renderArch);

/* Detect visitor OS/arch for direct download CTA */
const initPlatformDownload = () => {
  const base = "https://github.com/clawbotai/Modweft/releases/download/v1.1.2";
  const ua = navigator.userAgent || "";
  const plat = (navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || "";

  let label = "下载 v1.1.2 安装包";
  let file = "cursor-byok-1.1.2-darwin-arm64.vsix";

  if (/Win/i.test(plat) || /Windows/i.test(ua)) {
    label = "下载 Windows (x64) 安装包";
    file = "cursor-byok-1.1.2-win32-x64.vsix";
  } else if (/Linux/i.test(plat) || /Linux/i.test(ua)) {
    label = "下载 Linux (x64) 安装包";
    file = "cursor-byok-1.1.2-linux-x64.vsix";
  } else if (/Mac/i.test(plat) || /Macintosh/i.test(ua)) {
    label = "下载 macOS (ARM64) 安装包";
    file = "cursor-byok-1.1.2-darwin-arm64.vsix";
  }

  const heroBtn = document.getElementById("hero-dl-btn");
  if (heroBtn) {
    heroBtn.textContent = label;
    heroBtn.href = `${base}/${file}`;
  }
};

initPlatformDownload();

/* Scrolled header */
const header = document.getElementById("site-header");
const syncHeader = () => header.classList.toggle("scrolled", window.scrollY > 12);
syncHeader();
window.addEventListener("scroll", syncHeader, { passive: true });

/* Copy command */
document.querySelectorAll("[data-copy-target]").forEach((btn) => {
  btn.addEventListener("click", async () => {
    const el = document.getElementById(btn.getAttribute("data-copy-target"));
    if (!el) return;
    try {
      await navigator.clipboard.writeText(el.innerText.trim());
      const prev = btn.textContent;
      btn.textContent = "已复制";
      window.setTimeout(() => {
        btn.textContent = prev;
      }, 1600);
    } catch {
      btn.textContent = "请手动复制";
    }
  });
});

/* GSAP Scroll Narrative (graceful fallback if offline or reduced motion) */
const initMotion = () => {
  if (!window.gsap || !window.ScrollTrigger) return;
  const { gsap, ScrollTrigger } = window;
  gsap.registerPlugin(ScrollTrigger);

  const mm = gsap.matchMedia();
  mm.add("(prefers-reduced-motion: no-preference)", () => {
    /* Scroll-driven main narrative: hero workbench lifts & scales subtly into full focus */
    gsap.fromTo(
      "#workbench",
      { scale: 0.96, y: 18 },
      {
        scale: 1,
        y: 0,
        ease: "none",
        scrollTrigger: {
          trigger: "#hero",
          start: "top top",
          end: "bottom 55%",
          scrub: 0.4,
        },
      },
    );

    /* Chapter headings enter once without hiding content at opacity:0 */
    gsap.utils.toArray(".reveal-head").forEach((el) => {
      gsap.from(el, {
        y: 24,
        duration: 0.65,
        ease: "power3.out",
        clearProps: "transform",
        scrollTrigger: {
          trigger: el,
          start: "top 92%",
          once: true,
        },
      });
    });

    /* Structural rows settle along reading order */
    gsap.utils.toArray(".reveal-row").forEach((el) => {
      gsap.from(el, {
        y: 18,
        duration: 0.52,
        ease: "power2.out",
        clearProps: "transform",
        scrollTrigger: {
          trigger: el,
          start: "top 94%",
          once: true,
        },
      });
    });

    /* Build steps stagger cleanly */
    gsap.from(".reveal-step", {
      y: 22,
      duration: 0.58,
      stagger: 0.08,
      ease: "power3.out",
      clearProps: "transform",
      scrollTrigger: {
        trigger: ".step-band",
        start: "top 92%",
        once: true,
      },
    });
  });
};

if (document.readyState === "loading") {
  window.addEventListener("DOMContentLoaded", initMotion);
} else {
  initMotion();
}
