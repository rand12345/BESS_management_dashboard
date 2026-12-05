import type { ReactNode } from "react";
import { Alert, Box, Center, Loader, Text } from "@mantine/core";
import type { Async } from "../hooks";
import type { Role } from "../api";
import ErrorBoundary from "./ErrorBoundary";

function Content<T>({ data, children }: { data: T; children: (data: T) => ReactNode }) {
  return <>{children(data)}</>;
}

/** Retain mounted content during polls, including disclosures and focus. */
export default function Loaded<T>({
  state,
  children,
  role,
  errorMessage = "Could not load this panel.",
}: {
  state: Async<T>;
  children: (data: T) => ReactNode;
  role?: Role;
  errorMessage?: string;
}) {
  if (state.data !== null) return (
    <ErrorBoundary>
      <Box pos="relative" className="loaded-content">
        <Content data={state.data}>{children}</Content>
        {state.error && <Box role="status" data-stale
          style={{ position: "absolute", top: 0, right: 0, background: "var(--mantine-color-body)", fontSize: "var(--mantine-font-size-xs)" }}>
          <Text size="xs" c="orange">Updates unavailable · showing last loaded data</Text>
          {role === "admin" && <details><summary>Diagnostics</summary>{state.error}</details>}
        </Box>}
      </Box>
    </ErrorBoundary>
  );
  if (state.loading) return <Center mih={240}><Loader aria-label="Loading panel" /></Center>;
  if (state.error) return (
    <Alert color="red" title="Failed to load" variant="light">
      {errorMessage}
      {role === "admin" && <details><summary>Diagnostics</summary>{state.error}</details>}
    </Alert>
  );
  return null;
}
