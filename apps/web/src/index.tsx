import "./i18n/runtime";
import ReactDOM from "react-dom/client";
import { I18nRoot } from "./i18n/I18nRoot";
import { initializeI18n } from "./i18n/store";
import { connectDashboard, installClipboardShortcuts } from "./shared/native/hostBridge";
import { appStore } from "./shared/store/appStore";
import { applyTheme } from "./shared/theme/theme";
import "./styles/globals.scss";

initializeI18n();
applyTheme(appStore.getSnapshot().theme);
installClipboardShortcuts();
connectDashboard(() => void appStore.refresh());
void appStore.refresh();

ReactDOM.createRoot(document.getElementById("root")!).render(
  <I18nRoot />,
);
