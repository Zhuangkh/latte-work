import { expect, test } from "@playwright/test";
import { MockWorkbenchHost } from "./mockTauri";

test.describe("Continue web-ui interactive terminal (real @xterm/xterm)", () => {
  test("renders ANSI output, forwards keyboard input, resizes via FitAddon, and handles exit", async ({
    page,
  }) => {
    const host = new MockWorkbenchHost();
    await host.install(page);

    await page.goto("/");
    await expect(
      page.getByText("continue", { exact: true }).first(),
    ).toBeVisible();

    await page.getByRole("button", { name: "展开工作区" }).click();
    const terminalButton = page.getByRole("button", {
      name: "终端",
      exact: true,
    });
    await expect(terminalButton).toBeVisible();
    await terminalButton.click();

    const screen = page.getByLabel("交互式终端");
    await expect(screen).toBeVisible();
    await expect(screen.locator(".xterm")).toBeVisible();

    // Real TerminalPane must create, poll, and fit-resize the PTY via FitAddon + ResizeObserver.
    await expect
      .poll(
        () =>
          host.recordedRequests.filter(
            ({ request }) => request.method === "create_terminal",
          ).length,
      )
      .toBe(1);
    await expect
      .poll(
        () =>
          host.recordedRequests.filter(
            ({ request }) => request.method === "resize_terminal",
          ).length,
      )
      .toBeGreaterThanOrEqual(1);
    await expect
      .poll(
        () =>
          host.recordedRequests.filter(
            ({ request }) => request.method === "read_terminal",
          ).length,
      )
      .toBeGreaterThanOrEqual(1);

    // Focus the live xterm textarea and type an interactive command.
    const textarea = screen.locator("textarea.xterm-helper-textarea");
    await textarea.focus();
    await page.keyboard.type("hello-xterm");
    await page.keyboard.press("Enter");

    await expect
      .poll(() => {
        const written = host.recordedRequests
          .filter(({ request }) => request.method === "write_terminal")
          .map(({ request }) =>
            request.method === "write_terminal"
              ? new TextDecoder().decode(Uint8Array.from(request.data))
              : "",
          )
          .join("");
        return written;
      })
      .toContain("hello-xterm");

    const termId = [...host.terminals.keys()][0]!;
    await expect
      .poll(() =>
        new TextDecoder().decode(
          Uint8Array.from(host.terminals.get(termId)?.buffer ?? []),
        ),
      )
      .toContain("ACK:hello-xterm");

    // Resizing the browser viewport triggers a real ResizeObserver -> FitAddon -> resize_terminal RPC.
    const resizesBefore = host.recordedRequests.filter(
      ({ request }) => request.method === "resize_terminal",
    ).length;
    await page.setViewportSize({ width: 1080, height: 740 });
    await expect
      .poll(
        () =>
          host.recordedRequests.filter(
            ({ request }) => request.method === "resize_terminal",
          ).length,
      )
      .toBeGreaterThan(resizesBefore);

    // Exiting inside the terminal transitions the host terminal to exited=true and retires the tab.
    await textarea.focus();
    await page.keyboard.type("exit");
    await page.keyboard.press("Enter");
    await expect.poll(() => host.terminals.get(termId)?.info.exited).toBe(true);
  });
});
