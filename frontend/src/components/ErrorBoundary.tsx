import { Component, type ReactNode } from "react";

/** Keep a failed page or panel from taking its siblings down with it. */
export default class ErrorBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  render() {
    return this.state.failed
      ? <div role="alert" style={{ padding: 16 }}>This panel failed to render.</div>
      : this.props.children;
  }
}
