import { useEffect, useMemo, useRef } from "react";
import { Text } from "@mantine/core";
import type { Snapshot, Telemetry } from "../types";
import homeIcon from "./energy-icons/home.svg";
import solarIcon from "./energy-icons/solar.svg";
import gridIcon from "./energy-icons/grid.svg";
import batteryIcon from "./energy-icons/battery.svg";

// Hub-and-spoke energy flow: four illustrated tiles (Home, Solar, Grid, Battery)
// around a central node. Thin connectors carry a travelling dot in the direction
// of power; green = flowing, blue = grid import. Values come from the inverter
// snapshot — FoxESS puts load/feed-in/charge into `extra` alongside the standard
// pv/inverter/SoC fields; other adapters fall back to a derived model.

const EPS = 0.02; // kW below this is treated as no flow
const GREEN = "var(--text-generation)";
const SVGNS = "http://www.w3.org/2000/svg";
const VB_W = 1000;
const VB_H = 650;

type Dir = "in" | "out"; // in = tile -> hub (source), out = hub -> tile (sink)
type NodeKey = "home" | "solar" | "grid" | "battery";

type FlowNode = {
  present: boolean;
  value: string;
  active: boolean;
  dir: Dir;
  color: string;
};

const ICON: Record<NodeKey, string> = {
  home: homeIcon,
  solar: solarIcon,
  grid: gridIcon,
  battery: batteryIcon,
};
const TITLE: Record<NodeKey, string> = { home: "Home", solar: "Solar", grid: "Grid", battery: "Battery" };
const ORDER: NodeKey[] = ["home", "solar", "grid", "battery"];

// viewBox anchor of each tile's icon centre (= its wire endpoint) and the hub.
// Rows are pulled in toward the centre so both tiles plus their outside labels
// (Home/Solar above, Grid/Battery below) fit inside the fixed-height card on a
// laptop without the bottom row being clipped.
const HUB = { x: 500, y: 325 };
const POS: Record<NodeKey, { x: number; y: number }> = {
  home: { x: 232, y: 197 },
  solar: { x: 768, y: 197 },
  grid: { x: 258, y: 453 },
  battery: { x: 742, y: 453 },
};

function finite(v: number | undefined): number | undefined {
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

function kw(n: number): string {
  const a = Math.abs(n);
  if (a < 0.05) return "0 kW";
  return `${a.toFixed(a < 100 ? 1 : 0)} kW`;
}

function buildModel(t: Telemetry): { nodes: Record<NodeKey, FlowNode>; any: boolean } {
  const x = t.extra ?? {};
  const pv = (finite(t.pv_power_w) ?? 0) / 1000;
  const inv = (finite(t.inverter_power_w) ?? 0) / 1000; // + supplying, - drawing
  const soc = finite(t.battery_soc_pct);

  // Grid, signed kW: + = importing, - = exporting (matches GridReadout's meterPower).
  let gridSigned = finite(x.meterPower);
  let haveGridExtra = gridSigned !== undefined;
  if (gridSigned === undefined) {
    const imp = finite(x.gridConsumptionPower);
    const exp = finite(x.feedinPower);
    if (imp !== undefined || exp !== undefined) {
      gridSigned = (imp ?? 0) - (exp ?? 0);
      haveGridExtra = true;
    }
  }
  if (gridSigned === undefined) gridSigned = inv < -EPS ? -inv : 0; // fallback: inverter drawing = import

  // Battery, signed kW: + = charging (consumes), - = discharging (supplies).
  let battSigned: number | undefined;
  const bc = finite(x.batChargePower);
  const bd = finite(x.batDischargePower);
  if (bc !== undefined || bd !== undefined) battSigned = (bc ?? 0) - (bd ?? 0);
  else {
    const bp = finite(x.battery_power_w);
    if (bp !== undefined) battSigned = bp / 1000; // mqtt convention: + charging
  }
  const haveBattExtra = battSigned !== undefined;
  const hasBattery = soc !== undefined || haveBattExtra;

  // Home / load (kW).
  let home = finite(x.loadsPower);
  if (home === undefined) {
    if (haveGridExtra || haveBattExtra) {
      // energy balance at the AC bus
      const gi = Math.max(gridSigned, 0);
      const ge = Math.max(-gridSigned, 0);
      const bch = Math.max(battSigned ?? 0, 0);
      const bdis = Math.max(-(battSigned ?? 0), 0);
      home = pv + gi + bdis - ge - bch;
    } else {
      home = Math.max(inv, 0);
    }
  }
  home = Math.max(home, 0);

  // Legacy fallback for battery magnitude when only SoC is known (surplus charges).
  if (battSigned === undefined) battSigned = pv - inv;

  const hasInverter = finite(t.pv_power_w) !== undefined || finite(t.inverter_power_w) !== undefined;
  const batteryOnly = hasBattery && !hasInverter && !haveGridExtra;

  const nodes: Record<NodeKey, FlowNode> = {
    solar: {
      present: hasInverter,
      value: kw(pv),
      active: pv > EPS,
      dir: "in",
      color: GREEN,
    },
    home: {
      present: hasInverter || batteryOnly,
      value: kw(home),
      active: home > EPS,
      dir: "out",
      color: GREEN,
    },
    grid: {
      present: hasInverter || haveGridExtra,
      value: kw(gridSigned),
      active: Math.abs(gridSigned) >= 0.05,
      dir: gridSigned > 0 ? "in" : "out",
      color: Math.abs(gridSigned) < 0.05 ? "var(--text-idle)" : gridSigned > 0 ? "var(--text-import)" : GREEN,
    },
    battery: {
      present: hasBattery,
      value:
        soc !== undefined
          ? `${soc.toFixed(0)}%${Math.abs(battSigned) > EPS ? ` · ${kw(battSigned)}` : ""}`
          : kw(battSigned),
      active: Math.abs(battSigned) > EPS,
      dir: battSigned > 0 ? "out" : "in", // charging flows into the battery
      color: GREEN,
    },
  };

  const any =
    hasInverter || hasBattery || haveGridExtra || (t.extra !== undefined && Object.keys(t.extra).length > 0);
  return { nodes, any };
}

/** Rebuild the SVG connectors + travelling dots. Imperative so SMIL restarts only
 *  when flow state (presence/active/direction) changes, not on every value tick. */
function drawWires(svg: SVGSVGElement, nodes: Record<NodeKey, FlowNode>) {
  while (svg.firstChild) svg.removeChild(svg.firstChild);
  for (const key of ORDER) {
    const n = nodes[key];
    if (!n.present) continue;
    const p = POS[key];
    const d = `M${p.x},${p.y} Q${HUB.x},${p.y} ${HUB.x},${HUB.y}`;

    const path = document.createElementNS(SVGNS, "path");
    path.setAttribute("d", d);
    path.setAttribute("fill", "none");
    path.setAttribute("stroke-linecap", "round");
    path.setAttribute("stroke", n.active ? n.color : "var(--mantine-color-default-border)");
    path.setAttribute("stroke-width", n.active ? "3" : "2.5");
    path.setAttribute("id", `ef-w-${key}`);
    svg.appendChild(path);

    if (!n.active) continue;
    const dot = document.createElementNS(SVGNS, "circle");
    dot.setAttribute("r", "5");
    dot.setAttribute("fill", n.color);
    const am = document.createElementNS(SVGNS, "animateMotion");
    am.setAttribute("dur", "1.4s");
    am.setAttribute("repeatCount", "indefinite");
    if (n.dir === "out") {
      am.setAttribute("keyPoints", "1;0");
      am.setAttribute("keyTimes", "0;1");
      am.setAttribute("calcMode", "linear");
    }
    const mp = document.createElementNS(SVGNS, "mpath");
    mp.setAttributeNS("http://www.w3.org/1999/xlink", "href", `#ef-w-${key}`);
    mp.setAttribute("href", `#ef-w-${key}`);
    am.appendChild(mp);
    dot.appendChild(am);
    svg.appendChild(dot);
  }
}

export default function EnergyFlow({ snap }: { snap?: Snapshot }) {
  const svgRef = useRef<SVGSVGElement | null>(null);
  const t = snap?.telemetry ?? {};

  const model = useMemo(
    () => buildModel(t),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [JSON.stringify(t.extra ?? {}), t.pv_power_w, t.inverter_power_w, t.battery_soc_pct],
  );

  // Rebuild wires only when the flow topology/direction changes.
  const sig = ORDER.map((k) => {
    const n = model.nodes[k];
    return n.present ? `${k}:${n.active ? n.dir : "idle"}:${n.color}` : "";
  }).join("|");

  useEffect(() => {
    if (svgRef.current) drawWires(svgRef.current, model.nodes);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sig]);

  if (!model.any) {
    return (
      <div style={{ height: "100%", display: "flex", alignItems: "center", justifyContent: "center" }}>
        <Text c="dimmed" size="sm">
          Waiting for telemetry…
        </Text>
      </div>
    );
  }

  return (
    <div
      style={{
        position: "relative",
        width: "100%",
        height: "100%",
        minHeight: 0,
        margin: "0 auto",
      }}
    >
      <svg
        ref={svgRef}
        viewBox={`0 0 ${VB_W} ${VB_H}`}
        preserveAspectRatio="none"
        style={{ position: "absolute", inset: 0, width: "100%", height: "100%", display: "block", zIndex: 1 }}
        aria-hidden
      />
      {/* central hub */}
      <div
        style={{
          position: "absolute",
          left: `${(HUB.x / VB_W) * 100}%`,
          top: `${(HUB.y / VB_H) * 100}%`,
          transform: "translate(-50%,-50%)",
          width: "clamp(22px, 4.4%, 34px)",
          aspectRatio: "1",
          borderRadius: "50%",
          background: "var(--mantine-color-body)",
          border: "2px solid var(--mantine-color-default-border)",
          zIndex: 2,
        }}
      />
      {ORDER.filter((k) => model.nodes[k].present).map((k) => {
        const n = model.nodes[k];
        const p = POS[k];
        // Bottom-row tiles (Grid, Battery) carry their label below the icon;
        // top-row tiles (Home, Solar) keep it above. Keeps labels clear of the
        // central hub and reads symmetrically top/bottom.
        const below = p.y > HUB.y;
        return (
          <div
            key={k}
            style={{
              position: "absolute",
              left: `${(p.x / VB_W) * 100}%`,
              top: `${(p.y / VB_H) * 100}%`,
              transform: "translate(-50%,-50%)",
              width: "clamp(96px, 17%, 150px)",
              zIndex: 3,
            }}
          >
            <div
              style={{
                position: "absolute",
                left: "50%",
                ...(below
                  ? { top: "100%", marginTop: 2 }
                  : { bottom: "100%", marginBottom: 2 }),
                transform: "translateX(-50%)",
                textAlign: "center",
                whiteSpace: "nowrap",
              }}
            >
              <div style={{ fontSize: "clamp(10px, 2vw, 12px)", fontWeight: 500, color: "var(--mantine-color-dimmed)", lineHeight: 1 }}>
                {TITLE[k]}
              </div>
              <div
                style={{
                  fontSize: "clamp(15px, 3.2vw, 21px)",
                  fontWeight: 700,
                  color: "var(--mantine-color-text)",
                  lineHeight: 1.05,
                  marginTop: 2,
                  fontVariantNumeric: "tabular-nums",
                }}
              >
                {n.value}
              </div>
            </div>
            <img
              src={ICON[k]}
              alt={TITLE[k]}
              style={{
                width: "100%",
                height: "auto",
                aspectRatio: "260 / 220",
                color: n.active ? n.color : "var(--text-idle)",
                objectFit: "contain",
                display: "block",
                opacity: n.active ? 1 : 0.82,
                userSelect: "none",
              }}
            />
          </div>
        );
      })}
    </div>
  );
}
