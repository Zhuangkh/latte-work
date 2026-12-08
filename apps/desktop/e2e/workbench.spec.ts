import { expect, test } from "@playwright/test";
import { MockWorkbenchHost } from "./mockTauri";

test.describe("Continue web-ui standalone browser E2E", () => {
  test("creates a task, approves a gated Bash tool once, and renders completed transcript", async ({
    page,
  }) => {
    const host = new MockWorkbenchHost();
    host.nextTurnMode = "approval";
    await host.install(page);

    await page.goto("/");
    await expect(
      page.getByText("continue", { exact: true }).first(),
    ).toBeVisible();

    const composer = page.getByLabel("任务输入");
    await composer.click();
    await composer.fill("运行协议契约检查");
    await page.getByRole("button", { name: "发送任务" }).click();

    await expect(page.getByText("是否允许运行以下命令？")).toBeVisible();
    await expect(
      page
        .getByRole("region", { name: "待审批操作" })
        .getByText("cargo test -p continue-protocol", { exact: true }),
    ).toBeVisible();

    await page.getByRole("button", { name: "允许一次" }).click();
    await expect(page.getByText("命令审批通过，测试全部绿灯。")).toBeVisible();

    const approvals = host.recordedRequests.filter(
      ({ request }) => request.method === "approve",
    );
    expect(approvals).toHaveLength(1);
    expect(approvals[0]?.request).toMatchObject({
      method: "approve",
      request_id: "approval-1",
      allow: true,
    });
  });

  test("attaches @ workspace file references into the outgoing user manifest", async ({
    page,
  }) => {
    const host = new MockWorkbenchHost();
    await host.install(page);

    await page.goto("/");
    const composer = page.getByLabel("任务输入");
    await composer.click();
    await page.keyboard.type("请审阅 @");

    const picker = page.getByRole("listbox", { name: "项目引用" });
    await expect(picker).toBeVisible();
    await picker.getByText("README.md").click();

    await page.keyboard.type(" 的结构说明");
    await page.getByRole("button", { name: "发送任务" }).click();

    await expect(page.getByText(/已收到并完成处理/)).toBeVisible();
    const sends = host.recordedRequests.filter(
      ({ request }) =>
        request.method === "send" || request.method === "send_queued",
    );
    expect(sends).toHaveLength(1);
    const sendReq = sends[0]!.request;
    if (sendReq.method !== "send" && sendReq.method !== "send_queued")
      throw new Error("expected send request");
    expect(sendReq.text).toContain("README.md");
  });

  test("surfaces HOST_CONNECTION_LOST without auto-replaying prompts and recovers on reconnect", async ({
    page,
  }) => {
    const host = new MockWorkbenchHost();
    host.seedSession({
      id: "sess-existing",
      project_id: "proj-continue",
      title: "稳定性回归",
      status: "completed",
    });
    host.appendEvent("sess-existing", {
      kind: "user",
      request_id: "req-seed",
      text: "检查主机连接恢复",
    });
    host.appendEvent("sess-existing", {
      kind: "text",
      text: "连接正常，随时可以继续。",
    });
    await host.install(page);

    await page.goto("/");
    await page.getByText("稳定性回归").first().click();
    await expect(page.getByText("连接正常，随时可以继续。")).toBeVisible();

    // Simulate broken daemon transport before sending a new turn.
    host.disconnectedHosts.add("local");
    const composer = page.getByLabel("任务输入");
    await composer.click();
    await composer.fill("断连期间不应自动重发的请求");
    await page.getByRole("button", { name: "发送任务" }).click();

    await expect
      .poll(
        () =>
          host.recordedRequests.filter(
            ({ request }) =>
              request.method === "send" || request.method === "send_queued",
          ).length,
      )
      .toBe(1);

    // StatusCenter must visibly report the disconnect and expose an explicit reconnect action.
    const statusTrigger = page.getByRole("button", {
      name: /^状态提示（\d+）$/,
    });
    await expect(statusTrigger).toBeVisible();
    await statusTrigger.click();
    const statusDialog = page.getByRole("dialog", { name: "状态提示" });
    await expect(statusDialog).toBeVisible();
    await expect(statusDialog.getByText("与主机的连接已断开")).toBeVisible();
    const reconnectButton = statusDialog.getByRole("button", {
      name: "重新连接",
    });
    await expect(reconnectButton).toBeVisible();

    // While the host remains unreachable, clicking reconnect must keep the host disconnected.
    const failedConnectsBefore = host.connectAttempts;
    await reconnectButton.click();
    await expect
      .poll(() => host.connectAttempts)
      .toBeGreaterThan(failedConnectsBefore);
    await expect(statusDialog.getByText(/本机 连接不可用/)).toBeVisible();
    await expect(reconnectButton).toBeVisible();

    // Restore host availability and verify explicit reconnect recovers without auto-replaying.
    host.disconnectedHosts.delete("local");
    const connectsBefore = host.connectAttempts;
    await reconnectButton.click();
    await expect
      .poll(() => host.connectAttempts)
      .toBeGreaterThan(connectsBefore);
    await expect(statusDialog.getByText("当前没有状态提示")).toBeVisible();
    await statusDialog.getByRole("button", { name: "关闭状态提示" }).click();

    const sendsAfterReconnect = host.recordedRequests.filter(
      ({ request }) =>
        request.method === "send" || request.method === "send_queued",
    );
    expect(sendsAfterReconnect).toHaveLength(1);

    // Sending a fresh prompt after recovery succeeds and never replays the failed prompt.
    await composer.click();
    await composer.fill("重连后手动发送的新任务");
    await page.getByRole("button", { name: "发送任务" }).click();
    await expect(
      page.getByText("已收到并完成处理：重连后手动发送的新任务"),
    ).toBeVisible();
    const finalSends = host.recordedRequests.filter(
      ({ request }) =>
        request.method === "send" || request.method === "send_queued",
    );
    expect(finalSends).toHaveLength(2);
    const secondSend = finalSends[1]!.request;
    if (secondSend.method !== "send" && secondSend.method !== "send_queued") {
      throw new Error("expected send request");
    }
    expect(secondSend.text).toBe("重连后手动发送的新任务");
  });
});
