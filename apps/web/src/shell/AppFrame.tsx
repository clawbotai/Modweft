import { Outlet } from "react-router-dom";
import { desktopPlatform } from "../shared/native/platform";
import styles from "./AppFrame.module.scss";

document.documentElement.dataset.platform = desktopPlatform();

export function AppFrame() {
  return <div className={styles.shell}><Outlet /></div>;
}
