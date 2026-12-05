import { Card, type CardProps } from "@mantine/core";
import type { ReactNode } from "react";
import ErrorBoundary from "./ErrorBoundary";

export default function Panel({ children, ...props }: CardProps & { children: ReactNode }) {
  return <ErrorBoundary><Card {...props}>{children}</Card></ErrorBoundary>;
}
