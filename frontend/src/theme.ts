import { createTheme, rem, type CSSVariablesResolver, type MantineColorsTuple } from "@mantine/core";

export const typeScale = { xs: "0.75rem", sm: "0.875rem", md: "1rem", lg: "1.25rem", xl: "1.75rem" };
export const spacingScale = { xs: "0.25rem", sm: "0.5rem", md: "1rem", lg: "1.5rem", xl: "2rem" };
export type Status = "generation" | "export" | "import" | "attention" | "fault" | "idle";
const statusFills = { generation: "#126437", export: "#126437", import: "#174f94",
  attention: "#784000", fault: "#a21b2b", idle: "#445466" } as const;
export const colorTokens = {
  light: {
    fills: statusFills,
    surfaces: { base: "#eff3f7", raised: "#ffffff", sunken: "#e4eaf0" },
    text: { primary: "#182735", muted: "#445466", generation: "#126437", export: "#126437",
      import: "#174f94", attention: "#784000", fault: "#a21b2b", idle: "#445466" },
    interactive: { text: "#ffffff", background: "#234e78" },
  },
  dark: {
    fills: statusFills,
    surfaces: { base: "#131a20", raised: "#1c2630", sunken: "#0d1217" },
    text: { primary: "#f0f4f8", muted: "#b3bec9", generation: "#7de2a8", export: "#7de2a8",
      import: "#94c4ff", attention: "#ffd080", fault: "#ffa4a4", idle: "#b3bec9" },
    interactive: { text: "#ffffff", background: "#234e78" },
  },
} as const;

/** Enumerate every foreground on every surface, including badges and actions. */
export function textBackgroundPairs(scheme: keyof typeof colorTokens) {
  const tokens = colorTokens[scheme];
  return [
    ...Object.entries(tokens.text).flatMap(([textName, foreground]) =>
      Object.entries(tokens.surfaces).map(([surfaceName, background]) =>
        ({ name: `${textName}/${surfaceName}`, foreground, background }))),
    { name: "interactive", foreground: tokens.interactive.text, background: tokens.interactive.background },
    ...Object.entries(tokens.fills).map(([name, background]) =>
      ({ name: `filled/${name}`, foreground: tokens.interactive.text, background })),
  ];
}

export const cssVariablesResolver: CSSVariablesResolver = () => {
  const schemeVars = (scheme: keyof typeof colorTokens) => {
    const { surfaces, text, interactive, fills } = colorTokens[scheme];
    const vars: Record<string, string> = {};
    for (const [key, value] of Object.entries(surfaces)) vars[`--surface-${key}`] = value;
    for (const [key, value] of Object.entries(text)) vars[`--text-${key}`] = value;
    Object.assign(vars, {
      "--mantine-color-body": surfaces.base, "--mantine-color-text": text.primary,
      "--mantine-color-dimmed": text.muted, "--mantine-color-default": surfaces.raised,
      "--mantine-color-default-hover": surfaces.sunken,
      "--mantine-color-placeholder": text.muted, "--mantine-color-anchor": text.import,
      "--focus-color": text.import,
    });
    const meanings: Record<string, keyof typeof text> = { energy: "generation", green: "generation", teal: "generation",
      blue: "import", cyan: "import", grafanaBlue: "import", orange: "attention", yellow: "attention",
      red: "fault", gray: "idle", dark: "idle", violet: "primary", grape: "primary", pink: "primary", lime: "generation", indigo: "import" };
    for (const [color, meaning] of Object.entries(meanings)) {
      vars[`--mantine-color-${color}-text`] = text[meaning];
      vars[`--mantine-color-${color}-light-color`] = text[meaning];
      vars[`--mantine-color-${color}-light`] = surfaces.sunken;
      vars[`--mantine-color-${color}-light-hover`] = surfaces.sunken;
      const fill = meaning === "primary" || meaning === "muted" ? interactive.background : fills[meaning];
      vars[`--mantine-color-${color}-filled`] = fill;
      vars[`--mantine-color-${color}-filled-hover`] = fill;
      vars[`--mantine-color-${color}-outline`] = text[meaning];
    }
    return vars;
  };
  return {
    variables: Object.fromEntries([
      ...Object.entries(typeScale).map(([key, value]) => [`--type-${key}`, value]),
      ...Object.entries(spacingScale).map(([key, value]) => [`--space-${key}`, value]),
    ]), light: schemeVars("light"), dark: schemeVars("dark"),
  };
};

// Brand "energy" green — production/solar data accent.
const energy: MantineColorsTuple = [
  "#e7faf0",
  "#c8efdb",
  "#a0e4c2",
  "#75d9a8",
  "#52cf92",
  "#3ac984",
  "#2bbf78", // 6 — primary (light)
  "#1da866",
  "#119457",
  "#007e48",
];

const grafanaBlue: MantineColorsTuple = [
  "#eaf1ff",
  "#d3e0ff",
  "#a6c0ff",
  "#769dff",
  "#4f80f5",
  "#3d71d9",
  "#3367c8",
  "#285299",
  "#1e3f78",
  "#15305d",
];

const dark: MantineColorsTuple = [
  "#d8d9df",
  "#c3c4cc",
  "#8e8e9e",
  "#5a5d66",
  "#2c3235",
  "#22252b",
  "#181b1f",
  "#111217",
  "#0b0c0e",
  "#060607",
];

export const theme = createTheme({
  fontSizes: typeScale,
  spacing: spacingScale,
  other: { colorTokens, typeScale, spacingScale },
  primaryColor: "grafanaBlue",
  primaryShade: { light: 6, dark: 5 },
  defaultRadius: "sm",
  fontFamily:
    "'Inter Variable', system-ui, -apple-system, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif",
  fontFamilyMonospace: "'JetBrains Mono', ui-monospace, 'SF Mono', Menlo, monospace",
  headings: {
    fontWeight: "600",
    sizes: {
      h1: { fontSize: rem(30) },
      h3: { fontSize: rem(22) },
      h4: { fontSize: rem(17) },
    },
  },
  colors: { energy, grafanaBlue, dark },
  components: {
    Card: { defaultProps: { radius: "sm", withBorder: false, padding: "md" } },
    Paper: { defaultProps: { radius: "sm" } },
    Stack: { defaultProps: { gap: "sm" } },
    Group: { defaultProps: { gap: "sm" } },
    SimpleGrid: { defaultProps: { spacing: "sm", verticalSpacing: "sm" } },
  },
});
