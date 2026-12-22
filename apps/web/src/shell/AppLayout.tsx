import { useState } from "react";
import type { IconifyIcon } from "@iconify/react/offline";
import KeepAliveRouteOutlet from "keepalive-for-react-router";
import { NavLink, useLocation } from "react-router-dom";
import cursorIconUrl from "../shared/assets/icons/cursor.svg";
import { PageLayout } from "./layout/PageLayout";
import { Card } from "../shared/ui/Card";
import controls from "../shared/ui/Controls.module.scss";
import { Icon } from "../shared/ui/Icon";
import { TooltipTrigger } from "../shared/ui/TooltipTrigger";
import { overviewMenuIcon, pluginsMenuIcon, callsMenuIcon, settingsMenuIcon, refreshIcon } from "../shared/ui/icons";
import { Scrollable } from "../shared/ui/Scrollable";
import { appStore, useAppStore } from "../shared/store/appStore";
import styles from "./AppLayout.module.scss";
import { PageActionsTarget } from "./PageActions";

type MenuItem =
  | { kind: "page"; path: string; label: string; icon: IconifyIcon | string }
  | { kind: "group"; label: string };

const keptAlivePages = ["/", "/calls", "/settings", "/harness/cursor", "/plugins"];

export function AppLayout() {
  const { busy, cursorHarness } = useAppStore();
  const location = useLocation();
  const [leftActionTarget, setLeftActionTarget] = useState<HTMLDivElement | null>(null);
  const [rightActionTarget, setRightActionTarget] = useState<HTMLDivElement | null>(null);
  const menuItems: MenuItem[] = [
    { kind: "page", path: "/", label: t("数据概览"), icon: overviewMenuIcon },
    { kind: "page", path: "/calls", label: t("调用详细"), icon: callsMenuIcon },
    { kind: "group", label: t("模型配置") },
    { kind: "page", path: "/harness/cursor", label: "Cursor", icon: cursorIconUrl },
    { kind: "group", label: t("设置") },
    { kind: "page", path: "/plugins", label: t("插件配置"), icon: pluginsMenuIcon },
    { kind: "page", path: "/settings", label: t("系统设置"), icon: settingsMenuIcon },
  ];

  return <PageLayout className={styles.root}>
    <Card as="aside" className={styles.menuCard}>
      <nav className={styles.navigation} aria-label={t("主菜单")}>
        <Scrollable className={`${styles.navigationList} scroll-shadow-bottom`}>
          <div style={{ display: "flex", flexDirection: "column", gap: 3 }}>
            {menuItems.map((item) => item.kind === "group"
              ? <div className={styles.navigationGroup} key={`group-${item.label}`}>{item.label}</div>
              : <div className={styles.navigationRow} key={item.path}>
                <NavLink to={item.path} end={item.path === "/"}>
                  {typeof item.icon === "string"
                    ? <Icon src={item.icon} size="1.3em" />
                    : <Icon icon={item.icon} size="1.3em" />}
                  <span>{item.label}</span>
                  {item.path === "/harness/cursor" && cursorHarness && <span
                    className={styles.menuStatusTag}
                    data-taken={cursorHarness.settings_applied || undefined}
                  >
                    {cursorHarness.settings_applied ? t("已接管") : t("未接管")}
                  </span>}
                </NavLink>
              </div>)}
          </div>
        </Scrollable>
      </nav>
    </Card>
    <main className={styles.content}>
      <div className={styles.actionRegion}>
        <Card className={styles.actions}>
          <div ref={setLeftActionTarget} className={styles.pageActions} />
          {location.pathname !== "/" && <TooltipTrigger label={t("刷新")}><button className={controls.iconButton} aria-label={t("刷新")} disabled={busy} onClick={() => void appStore.refresh()}>
            <Icon className={busy ? controls.spin : ""} icon={refreshIcon} size="1.1em" />
          </button></TooltipTrigger>}
          <div ref={setRightActionTarget} className={styles.pageActions} />
        </Card>
      </div>
      <PageActionsTarget.Provider value={{ left: leftActionTarget, right: rightActionTarget }}>
        <KeepAliveRouteOutlet
          activeCacheKey={location.pathname}
          include={keptAlivePages}
          max={keptAlivePages.length}
          enableActivity
          containerClassName={styles.keepAliveContainer}
          cacheNodeClassName={styles.keepAlivePage}
        />
      </PageActionsTarget.Provider>
    </main>
  </PageLayout>;
}
