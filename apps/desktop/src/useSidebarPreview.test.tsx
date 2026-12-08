// @vitest-environment jsdom
import { useState } from "react";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useSidebarPreview } from "./useSidebarPreview";
import { SidebarToggle } from "./SidebarToggle";

const toggle = vi.fn();

function Harness() {
  const [open, setOpen] = useState(false);
  const handleToggle = () => {
    toggle();
    setOpen((old) => !old);
  };
  const preview = useSidebarPreview({
    open,
    enabled: true,
    interactionLocked: false,
    toggle: handleToggle,
  });
  return (
    <>
      {!open && <SidebarToggle toggle={handleToggle} />}
      <aside
        ref={preview.panel}
        aria-label="导航"
        hidden={!open || preview.visible}
      >
        <SidebarToggle open toggle={handleToggle} />
      </aside>
    </>
  );
}

beforeEach(() => {
  vi.useFakeTimers();
  toggle.mockClear();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it("keeps hover preview disabled and toggles sidebar state solely on click", () => {
  render(<Harness />);
  const trigger = screen.getByRole("button", { name: "展开侧栏" });
  fireEvent.pointerEnter(trigger);
  act(() => vi.advanceTimersByTime(1000));
  expect(screen.getByLabelText("导航").hidden).toBe(true);
  expect(toggle).not.toHaveBeenCalled();

  fireEvent.click(trigger);
  expect(toggle).toHaveBeenCalledTimes(1);
  expect(screen.getByLabelText("导航").hidden).toBe(false);
  const collapse = screen.getByRole("button", { name: "收起侧栏" });
  expect(collapse.getAttribute("aria-expanded")).toBe("true");

  fireEvent.click(collapse);
  expect(toggle).toHaveBeenCalledTimes(2);
  expect(screen.getByLabelText("导航").hidden).toBe(true);
});

it("transfers focus to the active visible expand button when earlier topbars are hidden or inert", () => {
  function MultiHeaderHarness() {
    const [open, setOpen] = useState(true);
    const flip = () => setOpen((prev) => !prev);
    return (
      <>
        <aside id="project-sidebar" hidden={!open}>
          {open && <SidebarToggle open toggle={flip} />}
        </aside>
        <main hidden inert>
          {!open && <SidebarToggle toggle={flip} />}
        </main>
        <header inert aria-hidden="true">
          {!open && <SidebarToggle toggle={flip} />}
        </header>
        <header data-testid="active-header">
          {!open && <SidebarToggle toggle={flip} />}
        </header>
      </>
    );
  }

  render(<MultiHeaderHarness />);
  const collapse = screen.getByRole("button", { name: "收起侧栏" });
  collapse.focus();
  expect(document.activeElement).toBe(collapse);

  fireEvent.click(collapse);
  act(() => vi.runAllTimers());

  const activeHeader = screen.getByTestId("active-header");
  const visibleExpand = activeHeader.querySelector<HTMLButtonElement>(
    "[data-sidebar-trigger]",
  );
  expect(visibleExpand).not.toBeNull();
  expect(document.activeElement).toBe(visibleExpand);

  fireEvent.click(visibleExpand!);
  act(() => vi.runAllTimers());
  expect(document.activeElement).toBe(
    screen.getByRole("button", { name: "收起侧栏" }),
  );
});
