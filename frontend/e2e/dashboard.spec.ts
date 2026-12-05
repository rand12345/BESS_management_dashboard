import { expect, test, type Locator, type Page } from "@playwright/test";
import type { Alert, Device, OctopusEvent, OctopusEventsResult, SignInsResponse } from "../src/api";
import { ADMIN_SECTIONS, SITE_TABS } from "../src/route";
import type { ServerMsg, Site } from "../src/types";

function origin() {
  const port = process.env.BESS_E2E_PORT;
  if (!port) throw new Error("Playwright did not discover the demo server port");
  return `http://127.0.0.1:${port}`;
}

async function open(page: Page, path: string) {
  await page.goto(new URL(path, origin()).href);
  await expect(page.getByText(/^Demo mode/)).toBeVisible();
}

test.beforeEach(({ page, context }) => {
  const errors: string[] = [];
  const external: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  page.on("console", (message) => {
    if (message.type() === "error") errors.push(`${message.text()} [${message.location().url}]`);
  });
  context.on("request", (request) => {
    if (new URL(request.url()).origin !== origin()) external.push(request.url());
  });
  page.on("websocket", (socket) => {
    if (socket.url() !== origin().replace("http:", "ws:") + "/ws") external.push(socket.url());
  });
  monitors.set(page, { errors, external });
});

const monitors = new WeakMap<Page, { errors: string[]; external: string[] }>();
test.afterEach(({ page }) => {
  expect.soft(monitors.get(page)?.errors, "browser console and uncaught errors").toEqual([]);
  expect.soft(monitors.get(page)?.external, "cross-origin network activity").toEqual([]);
});

async function fitted(page: Page) {
  await page.evaluate(() => document.fonts.ready.then(() => true));
  await expect.poll(() => page.evaluate(() => {
    const problems: string[] = [];
    const root = document.scrollingElement!;
    if (root.scrollHeight > innerHeight || root.scrollWidth > innerWidth) {
      problems.push(`document ${root.scrollWidth}×${root.scrollHeight}, viewport ${innerWidth}×${innerHeight}`);
    }
    const selectors = [".app-main", ".app-content", ".fitted-page", ".site-swipe", ".site-fitted", ".site-now",
      ".paged-region", ".fleet-totals", ".fleet-mobile > button", ".fit-table", ".device-row", ".alert-row",
      ".report-body", ".history-chart", ".automation-view", ".automation-list-region", ".octopus-integration",
      ".admin-page", ".admin-list", ".mantine-Drawer-content"];
    for (const element of document.querySelectorAll<HTMLElement>(selectors.join(","))) {
      const rect = element.getBoundingClientRect();
      if (!rect.width || !rect.height) continue;
      if (element.scrollHeight > element.clientHeight + 1 || element.scrollWidth > element.clientWidth + 1
        || rect.top < -1 || rect.left < -1 || rect.bottom > innerHeight + 1 || rect.right > innerWidth + 1) {
        problems.push(`${element.className}: ${element.scrollWidth}×${element.scrollHeight} in ${element.clientWidth}×${element.clientHeight}, bounds ${[rect.left, rect.top, rect.right, rect.bottom]}`);
      }
    }
    for (const element of document.querySelectorAll<HTMLElement>("main *")) {
      if (!element.getClientRects().length || element.closest(".sr-only,.mantine-Switch-track")) continue;
      const style = getComputedStyle(element);
      if (/^(auto|scroll)$/.test(style.overflowY) && element.scrollHeight > element.clientHeight + 1
        || /^(auto|scroll)$/.test(style.overflowX) && element.scrollWidth > element.clientWidth + 1) {
        problems.push(`scrollable ${element.tagName}.${element.getAttribute("class")}`);
      }
    }
    return problems;
  }), "fitted viewport and main regions").toEqual([]);
}

async function paginate(page: Page, rows: Locator, total: number) {
  const pager = page.getByRole("navigation", { name: "Pagination", exact: true });
  const next = pager.getByRole("button", { name: "Next page" });
  await expect(next).toBeEnabled();
  const seen = new Set<string>();
  for (let index = 0; index < total; index++) {
    await fitted(page);
    const footer = await pager.boundingBox();
    expect(footer).not.toBeNull();
    for (const row of await rows.all()) {
      const rect = await row.boundingBox();
      expect(rect).not.toBeNull();
      expect(rect!.y + rect!.height).toBeLessThanOrEqual(footer!.y + 1);
      seen.add(await row.innerText());
    }
    if (await next.isDisabled()) break;
    await next.click();
  }
  expect(seen.size).toBe(total);
  await expect(pager).toContainText(`of ${total}`);
}

const siteView = {
  now: ".site-now",
  history: ".history-page",
  automation: ".automation-view",
  devices: ".devices-page",
  octopus: ".octopus-integration",
};

for (const tab of SITE_TABS) {
  test(`demo ${tab} fits the viewport`, async ({ page }) => {
    await open(page, `/?site=demo&tab=${tab}`);
    await expect(page.locator(siteView[tab])).toBeVisible();
    await expect(page.getByLabel("Loading panel")).toHaveCount(0);
    await fitted(page);
  });
}

for (const [view, selector] of [
  ["alerts", ".alerts-page"], ["reports", ".reports-page"], ["not-found", "main >> text=Not found"],
]) {
  test(`demo ${view} fits the viewport`, async ({ page }) => {
    await open(page, `/?view=${view}`);
    await expect(page.locator(selector)).toBeVisible();
    await expect(page.getByLabel("Loading panel")).toHaveCount(0);
    await fitted(page);
  });
}

for (const section of ADMIN_SECTIONS) {
  test(`demo admin ${section} fits the viewport`, async ({ page }) => {
    await open(page, `/?view=admin&section=${section}`);
    await expect(page.locator(".admin-page")).toBeVisible();
    await expect(page.getByLabel("Loading admin data")).toHaveCount(0);
    await fitted(page);
  });
}

test("live demo frames render the received Solar reading within ten seconds", async ({ page }) => {
  let readyAt = Number.POSITIVE_INFINITY;
  let expectedReading: string | undefined;
  await page.routeWebSocket(origin().replace("http:", "ws:") + "/ws", (socket) => {
    socket.connectToServer().onMessage((frame) => {
      const message = JSON.parse(String(frame)) as ServerMsg;
      if (message.type === "hello") {
        socket.send(frame);
        return;
      }
      const watts = message.telemetry.pv_power_w;
      if (message.site !== "demo" || !message.online || watts === undefined
        || message.ts <= readyAt || expectedReading !== undefined) return;
      expectedReading = `${(watts / 1_000).toFixed(1)} kW`;
      socket.send(frame);
    });
  });
  await open(page, "/?site=demo&tab=now");
  const reading = page.locator(".now-kpis .kpi").filter({ hasText: "Solar" }).locator(".kpi-value");
  await expect(reading).toHaveText("— kW");
  // Release one live snapshot after the placeholder renders so its value cannot be superseded.
  readyAt = Date.now();
  await expect(reading).toHaveText(/\d+\.\d kW/, { timeout: 10_000 });
  expect(await reading.innerText()).toBe(expectedReading);
});

async function fleetFixture(page: Page, values: number[]) {
  const sites: Site[] = values.map((_, index) => ({
    id: `fixture-${index + 1}`,
    name: `Field ${String(index + 1).padStart(2, "0")}`,
    inverters: [{
      id: "converter", name: "Converter", manufacturer: "Example", model: "Sample",
      has_source: true, control_supported: false, batteries: [],
    }],
  }));
  await page.routeWebSocket(origin().replace("http:", "ws:") + "/ws", (socket) => {
    socket.send(JSON.stringify({ type: "hello", sites } satisfies ServerMsg));
    for (const [index, value] of values.entries()) {
      socket.send(JSON.stringify({
        type: "snapshot", site: sites[index].id, inverter: "converter", ts: Date.now(), online: true,
        telemetry: { inverter_power_w: value, pv_power_w: value + 3000, battery_soc_pct: 60 },
      } satisfies ServerMsg));
    }
  });
}

test("Fleet displays signed inverter power and sorts in both directions", async ({ page, isMobile }) => {
  await fleetFixture(page, [2400, -1200, 0]);
  await open(page, "/?view=fleet");
  await expect(page.getByRole("heading", { name: "Fleet" })).toBeVisible();
  if (isMobile) {
    await expect(page.locator(".fleet-mobile")).toContainText("Inverter");
    await expect(page.locator(".fleet-mobile")).toContainText("-1.2 kW");
  } else {
    const sort = page.getByRole("button", { name: "Inverter", exact: true });
    const values = page.locator(".fleet-desktop tbody td:nth-child(3)");
    await expect(values).toHaveText(["2.4 kW", "-1.2 kW", "0.0 kW"]);
    for (const [direction, order] of [["ascending", ["-1.2 kW", "0.0 kW", "2.4 kW"]],
      ["descending", ["2.4 kW", "0.0 kW", "-1.2 kW"]]] as const) {
      await sort.click();
      await expect(sort.locator("..")).toHaveAttribute("aria-sort", direction);
      await expect(values).toHaveText([...order]);
    }
  }
  await fitted(page);
});

test("Fleet pagination keeps all rows above the pager", async ({ page, isMobile }) => {
  await fleetFixture(page, Array.from({ length: 33 }, (_, index) => index * 100));
  await open(page, "/?view=fleet");
  await paginate(page, page.locator(isMobile ? ".fleet-mobile > *" : ".fleet-desktop tbody tr"), 33);
});

test("automation policy warning and booking state stay fitted", async ({ page, isMobile, viewport }) => {
  const warning = "Import incentives require a confirmed booking for this site.";
  const start = Date.now() + 30 * 60_000;
  const event: OctopusEvent = {
    code: "fixture-slot", name: "Sample booking", start_ms: start, end_ms: start + 60 * 60_000,
    kind: "weekend_happy_hour", joined: true, octopus_confirmed: true, provider: "octopus",
    upstream_confirmed: true, capacity_status: "available", reward_points_per_kwh: null,
    finished: false, intended_action: { type: "no_action", kind: "weekend_happy_hour" },
  };
  const result: Omit<Extract<OctopusEventsResult, { status: "ready" }>, "status"> = {
    provider: "octopus", control_supported: false, timezone: "Etc/UTC", credits: null, events: [event],
    dry_run: true, auto_join: false, policy_warnings: [warning],
    money_breaker: { armed: false, tripped: true, reason: "Paid import limit exceeded",
      tripped_at_ms: Date.UTC(2026, 0, 1, 12, 34), paid_kwh: 0.3, paid_cost_gbp: 0.09, meter_source: "grid_consumption" },
  };
  await page.route((url) => url.pathname === "/api/plants/demo/octopus/events", (route) => route.fulfill({ json: result }));
  await open(page, "/?site=demo&tab=automation");
  await expect(page.getByText("Automation will not act on some events")).toBeVisible();
  await expect(page.getByText("Tripped at 12:34")).toHaveAttribute("data-status", "fault");
  const booking = page.getByRole("button", { name: "Booked — no charge will be scheduled" });
  await expect(booking).toBeVisible();
  await fitted(page);
  const row = await page.locator(".automation-row").boundingBox();
  const pager = await page.getByRole("navigation", { name: "Pagination" }).boundingBox();
  expect(row!.y + row!.height).toBeLessThanOrEqual(pager!.y + 1);
  if (isMobile || viewport!.height <= 760) {
    await page.getByRole("button", { name: "Show details" }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog.getByText(warning)).toBeVisible();
    await fitted(page);
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
  } else {
    await expect(page.getByText(warning)).toBeVisible();
  }
  await booking.click();
  const details = page.getByRole("dialog", { name: "Booking details" });
  await expect(details.getByText(/leave the inverter unchanged/)).toBeVisible();
  await fitted(page);
});

test("populated alerts paginate and expose the selected alert details", async ({ page }) => {
  const alerts: Alert[] = Array.from({ length: 27 }, (_, index) => ({
    id: `fixture-alert-${index}`, plant: "demo", device_sn: "TEST-UNIT", code: "TEMP_HIGH",
    severity: index === 0 ? "fault" : "warning", active: index === 0,
    recorded_at: Math.floor(Date.now() / 1000) - index,
    message: `Sample temperature reading ${index + 1}`,
  }));
  await page.route((url) => url.pathname === "/api/alerts", (route) => route.fulfill({ json: alerts }));
  await open(page, "/?view=alerts");
  const rows = page.locator(".alert-row");
  await expect(rows.first()).toContainText("Active");
  await rows.first().click();
  const dialog = page.getByRole("dialog", { name: "Alert details" });
  await expect(dialog.getByText("TEMP_HIGH")).toBeVisible();
  await expect(dialog.getByText(alerts[0].message)).toBeVisible();
  await fitted(page);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await paginate(page, rows, alerts.length);
});

test("device lists paginate without hiding the last row", async ({ page, isMobile }) => {
  const devices: Device[] = Array.from({ length: 24 }, (_, index) => ({
    id: `fixture-device-${index}`, plant: "demo", name: `Inventory device ${index + 1}`,
    sn: "", category: "Inverter", soc_pct: null, communication: "offline",
    grid: null, status: "", assigned: true,
  }));
  await page.route("**/api/plants/demo/devices", (route) => route.fulfill({ json: devices }));
  await open(page, "/?site=demo&tab=devices");
  await paginate(page, page.locator(isMobile ? ".device-row" : ".device-desktop tbody tr"), devices.length);
});

test("admin sign-in history and last-seen lists both paginate", async ({ page }) => {
  const fixtures: SignInsResponse = {
    users: Array.from({ length: 19 }, (_, index) => ({
      email: `viewer-${index}@example.invalid`, role: "read_only", sites: ["demo"],
      last_seen_ms: null, ip: null, country: null,
    })),
    sign_ins: [],
    truncated: false,
  };
  fixtures.sign_ins = fixtures.users.map(({ email }, index) => ({
    email, time_ms: Date.now() - index * 60000, outcome: "ok", ip: "", country: "", user_agent: "",
  }));
  await page.route((url) => url.pathname === "/api/admin/sign-ins", (route) => route.fulfill({ json: fixtures }));
  await open(page, "/?view=admin&section=signins");
  const rows = page.locator(".sign-in-row");
  await paginate(page, rows, fixtures.sign_ins.length);
  await page.getByText("Last seen", { exact: true }).click();
  await expect(rows.first()).toContainText("Never");
  await paginate(page, rows, fixtures.users.length);
});
