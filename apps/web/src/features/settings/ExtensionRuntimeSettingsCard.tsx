import { useEffect, useState } from "react";
import { getHostInfo, openLogs, restartServer, type HostInfo } from "../../shared/native/hostBridge";
import { Button } from "../../shared/ui/Button";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import styles from "./SettingsPage.module.scss";

export function ExtensionRuntimeSettingsCard() {
  const message = useMessage();
  const [info, setInfo] = useState<HostInfo>();
  const [restarting, setRestarting] = useState(false);
  useEffect(() => {
    void getHostInfo().then(setInfo).catch((error: Error) => message(error.message));
  }, [message]);

  if (info?.mode !== "cursor-extension") return null;
  return <TitledCard title={t("插件运行状态")}>
    <div className={styles.settingRow}>
      <div>
        <strong>{t("当前版本 {version}", { version: info.version })}</strong>
        <small>{t("服务端口")} · {info.serverPort}</small>
      </div>
      <div>
        <Button disabled={restarting} onClick={() => {
          setRestarting(true);
          void restartServer().catch((error: Error) => message(error.message)).finally(() => setRestarting(false));
        }}>{t("重启本地服务")}</Button>
        <Button onClick={() => void openLogs().catch((error: Error) => message(error.message))}>{t("查看服务日志")}</Button>
      </div>
    </div>
  </TitledCard>;
}
