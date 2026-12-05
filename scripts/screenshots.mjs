import { spawn, execFileSync } from "node:child_process";
import { once } from "node:events";
import { mkdir } from "node:fs/promises";
import { createRequire } from "node:module";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const frontend = new URL("../frontend/", import.meta.url);
const { chromium, expect } = createRequire(new URL("package.json", frontend))("@playwright/test");
const output = fileURLToPath(new URL("../docs/images/", import.meta.url));

// Share the e2e server launcher so an existing local config cannot affect the screenshots.
const server = spawn(process.execPath, ["e2e/start-server.mjs"], {
  cwd: frontend,
  stdio: ["ignore", "inherit", "pipe"],
});
const stopped = once(server, "close");

async function serverPort() {
  const lines = createInterface({ input: server.stderr });
  const timeout = setTimeout(() => lines.close(), 30_000);
  try {
    for await (const line of lines) {
      const match = line.match(/Dashboard listening address=127\.0\.0\.1:(\d+)/);
      if (match) return match[1];
      process.stderr.write(`${line}\n`);
    }
    throw new Error("The demo server did not report a listening port");
  } finally {
    clearTimeout(timeout);
    lines.close();
    server.stderr.resume();
  }
}

async function addFleetPreviewSite(page, origin) {
  // The single-site demo skips the fleet view. Keep its live stream and add
  // one synthetic site for this capture only.
  await page.routeWebSocket(origin.replace("http:", "ws:") + "/ws", (socket) => {
    const serverSocket = socket.connectToServer();
    const siteId = "demo-annex";
    serverSocket.onMessage((message) => {
      const frame = JSON.parse(String(message));
      if (frame.type === "hello") {
        const demo = frame.sites.find(({ id }) => id === "demo");
        socket.send(JSON.stringify({
          ...frame,
          sites: [...frame.sites, { ...demo, id: siteId, name: "Simulated annex" }],
        }));
        return;
      }
      socket.send(message);
      if (frame.type === "snapshot" && frame.site === "demo") {
        socket.send(JSON.stringify({
          ...frame,
          site: siteId,
          telemetry: { pv_power_w: 3750, inverter_power_w: 3200, battery_soc_pct: 83, extra: { meterPower: -0.85 } },
        }));
      }
    });
  });
}

let browser;
try {
  const origin = `http://127.0.0.1:${await serverPort()}`;
  browser = await chromium.launch();
  await mkdir(output, { recursive: true });

  const views = [
    {
      route: "/?view=fleet", file: "fleet.png", setup: addFleetPreviewSite,
      ready: (page) => page.locator(".fleet-desktop tbody tr").filter({ hasText: /\d+%/ }),
      readings: 2,
    },
    {
      route: "/?site=demo&tab=now", file: "site.png",
      ready: (page) => page.getByRole("status").filter({ hasText: /battery \d+%/ }),
      readings: 1,
    },
  ];
  for (const { route, file, setup, ready, readings } of views) {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    await setup?.(page, origin);
    await page.goto(origin + route);
    await expect(page.getByText(/^Demo mode/)).toBeVisible();
    await expect(ready(page)).toHaveCount(readings);
    await page.evaluate(() => document.fonts.ready.then(() => undefined));
    await page.screenshot({ path: join(output, file), animations: "disabled" });
    await page.close();
  }
  execFileSync("exiftool", ["-all=", "-overwrite_original", ...views.map(({ file }) => join(output, file))], {
    stdio: "inherit",
  });
} finally {
  try {
    await browser?.close();
  } finally {
    server.kill("SIGTERM");
    await stopped;
  }
}
