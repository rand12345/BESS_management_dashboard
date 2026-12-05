import React from "react";
import ReactDOM from "react-dom/client";
import "dayjs/locale/en-gb";
import { MantineProvider } from "@mantine/core";
import { DatesProvider } from "@mantine/dates";
import "@mantine/core/styles.css";
import "@mantine/charts/styles.css";
import "@mantine/dates/styles.css";
import "@fontsource-variable/inter";
import "@fontsource/jetbrains-mono/latin-400.css";
import "@fontsource/jetbrains-mono/latin-500.css";
import "./index.css";
import App from "./App";
import { theme, cssVariablesResolver } from "./theme";

import { restoreReauth } from "./session";

restoreReauth();
if (import.meta.env.PROD && isSecureContext) {
  void import("./pwa").then(({ registerPwa }) => registerPwa());
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <MantineProvider theme={theme} cssVariablesResolver={cssVariablesResolver} defaultColorScheme="dark">
      <DatesProvider settings={{ locale: "en-gb", firstDayOfWeek: 1 }}>
        <App />
      </DatesProvider>
    </MantineProvider>
  </React.StrictMode>,
);
