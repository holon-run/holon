import React from "react";
import ReactDOM from "react-dom/client";

import { I18nProvider } from "./i18n";
import { ClipboardProvider } from "./components/ClipboardProvider";
import { App } from "./app/App";
import "katex/dist/katex.min.css";
import "./styles/tokens.css";
import "./styles/global.css";
import "./styles/workspace-pages.css";
import "./styles/detail-panels.css";
import "./styles/model-settings.css";
import "./styles/shortcuts.css";

if (__HOLON_E2E_DIAGNOSTICS__) {
  void import("./e2e/diagnostics-bridge");
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <I18nProvider>
      <ClipboardProvider><App /></ClipboardProvider>
    </I18nProvider>
  </React.StrictMode>,
);
