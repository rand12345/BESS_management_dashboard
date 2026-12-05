import { act, cleanup, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { availableListHeight, Pager, pageRange, pageSizeForHeight, usePagedList } from "../src/components/ui/Pager";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("reserves space for controls and fits only whole rows", () => {
  expect(pageSizeForHeight(248, 48)).toBe(4);
  expect(pageSizeForHeight(247, 48)).toBe(3);
  expect(pageSizeForHeight(20, 48)).toBe(1);
  expect(pageSizeForHeight(-10, 0, -10)).toBe(1);
});

it("reports empty lists and clamps a page removed by filtering", () => {
  expect(pageRange(0, 4, 5)).toEqual({ page: 0, pages: 1, start: 0, end: 0, text: "0–0 of 0" });
  expect(pageRange(11, 4, 5)).toEqual({ page: 2, pages: 3, start: 11, end: 11, text: "11–11 of 11" });
  expect(pageRange(1, -1, 0).text).toBe("1–1 of 1");
});

it("subtracts occupied height, margins, padding, borders and gaps from the region", () => {
  const { getByTestId } = render(<div style={{ rowGap: 10, padding: 5, border: "2px solid" }}>
    <div data-testid="sibling" style={{ marginTop: 3, marginBottom: 2 }} />
    <div style={{ display: "none" }} />
    <div data-testid="list" />
  </div>);
  const list = getByTestId("list");
  vi.spyOn(list.parentElement!, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 500, 200));
  vi.spyOn(getByTestId("sibling"), "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 500, 30));
  expect(availableListHeight(list)).toBe(141);
});

it("compacts, navigates and resets the hook when the list identity changes", () => {
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 500, 136));
  function List({ identity }: { identity: string }) {
    const { ref, items, ...pager } = usePagedList(["One", "Two", "Three", "Four"], 60, 40, identity, 40);
    return <section><div ref={ref}>
      <ol>{items.map((item) => <li key={item}>{item}</li>)}</ol>
      <Pager {...pager} onChange={pager.setPage} />
    </div></section>;
  }
  const view = render(<List identity="original" />);
  expect(view.getByText("1–2 of 4")).toBeDefined();
  act(() => view.getByRole("button", { name: "Next page" }).click());
  expect(view.getByText("3–4 of 4")).toBeDefined();
  expect(view.queryByText("One")).toBeNull();
  view.rerender(<List identity="changed" />);
  expect(view.getByText("One")).toBeDefined();
  expect(view.getByText("1–2 of 4")).toBeDefined();
});
