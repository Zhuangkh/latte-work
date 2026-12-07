// @vitest-environment jsdom
import React from "react";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AppErrorBoundary } from "./ErrorBoundary";
import * as reporting from "./errorReporting";

afterEach(() => {
  cleanup();
  reporting.resetErrorReportingForTests();
  vi.restoreAllMocks();
});

describe("AppErrorBoundary", () => {
  it("catches render crashes, reports structured context, and recovers on retry", () => {
    const spy = vi
      .spyOn(reporting, "reportFrontendError")
      .mockImplementation(() => undefined);
    const consoleError = vi
      .spyOn(console, "error")
      .mockImplementation(() => undefined);
    let shouldCrash = true;

    function FlakyChild() {
      if (shouldCrash) {
        throw new Error("boom in render");
      }
      return <div>healthy workbench</div>;
    }

    render(
      <AppErrorBoundary>
        <FlakyChild />
      </AppErrorBoundary>,
    );

    expect(screen.getByRole("alert").textContent).toContain("boom in render");
    expect(
      (screen.getByRole("alert").parentElement as HTMLElement).style.background,
    ).toBe("var(--color-shell)");
    expect(screen.getByRole("button", { name: "刷新窗口" })).toBeTruthy();
    expect(spy).toHaveBeenCalledWith(
      "react.error_boundary",
      "boom in render",
      expect.any(String),
    );

    shouldCrash = false;
    fireEvent.click(screen.getByRole("button", { name: "重新加载界面" }));
    expect(screen.getByText("healthy workbench")).toBeTruthy();
    consoleError.mockRestore();
  });
});
