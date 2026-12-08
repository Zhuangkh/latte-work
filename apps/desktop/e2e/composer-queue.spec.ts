import { expect, test } from "@playwright/test";
import { MockWorkbenchHost } from "./mockTauri";

test.describe("Continue web-ui message queue and narrow-viewport composer stacking", () => {
  test("queues follow-up prompts while running and cancels queued items without replaying", async ({
    page,
  }) => {
    const host = new MockWorkbenchHost();
    host.seedSession({
      id: "sess-running",
      project_id: "proj-continue",
      title: "执行中任务",
      status: "running",
      agent_session_busy: true,
    });
    host.appendEvent("sess-running", {
      kind: "user",
      request_id: "req-initial",
      text: "先运行长耗时构建",
    });
    host.appendEvent("sess-running", {
      kind: "state",
      status: "running",
      message: null,
    });
    await host.install(page);

    await page.goto("/");
    await page.getByText("执行中任务").first().click();
    await expect(page.getByText("先运行长耗时构建")).toBeVisible();

    const composer = page.getByLabel("任务输入");
    await composer.click();
    await composer.fill("构建完成后跑冒烟检查");
    await page.getByRole("button", { name: /加入队列|发送任务/ }).click();

    await expect
      .poll(() => host.queuesBySession.get("sess-running")?.entries.length ?? 0)
      .toBe(1);
    const queueRegion = page.getByLabel("待发送消息");
    await expect(queueRegion).toBeVisible();
    await expect(queueRegion.getByText("构建完成后跑冒烟检查")).toBeVisible();

    await queueRegion
      .getByRole("button", { name: "删除排队消息：构建完成后跑冒烟检查" })
      .click();
    await expect
      .poll(() => host.queuesBySession.get("sess-running")?.entries.length ?? 0)
      .toBe(0);
    await expect(queueRegion).toBeHidden();
  });

  test("keeps attachment menu above Back-to-Latest pill in narrow viewport without jumping scroll", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 720, height: 640 });
    const host = new MockWorkbenchHost();
    host.seedSession({
      id: "sess-long",
      project_id: "proj-continue",
      title: "长对话滚动验证",
      status: "completed",
    });
    for (let i = 1; i <= 18; i++) {
      host.appendEvent("sess-long", {
        kind: "user",
        request_id: `req-${i}`,
        text: `第 ${i} 轮问题：检查窄窗口滚动与浮层叠放`,
      });
      host.appendEvent("sess-long", {
        kind: "text",
        text: `第 ${i} 轮回复：${"详细架构说明与验证结果。".repeat(8)}`,
      });
    }
    await host.install(page);

    await page.goto("/");
    await page.getByText("长对话滚动验证").first().click();
    await expect(page.getByText(/第 18 轮回复/)).toBeVisible();

    // Scroll to the top of the transcript so "回到最新" surfaces above the composer.
    const scrolled = await page.evaluate(() => {
      const scroller = document.querySelector<HTMLElement>(
        ".conversation-scroll, .messages, .transcript",
      );
      if (!scroller) return null;
      scroller.scrollTop = 0;
      scroller.dispatchEvent(new Event("scroll"));
      return {
        scrollHeight: scroller.scrollHeight,
        clientHeight: scroller.clientHeight,
        scrollTop: scroller.scrollTop,
      };
    });
    expect(scrolled).not.toBeNull();
    expect(scrolled!.scrollHeight).toBeGreaterThan(scrolled!.clientHeight);

    const jumpLatest = page.getByRole("button", { name: "回到最新" });
    await expect(jumpLatest).toBeVisible();

    // Opening the composer "+" menu and selecting workspace reference must NOT trigger "回到最新".
    await page.getByRole("button", { name: "添加文件" }).click();
    const refOption = page.getByRole("menuitem", { name: /引用工作区文件/ });
    await expect(refOption).toBeVisible();
    await refOption.click();

    await expect(page.getByRole("listbox", { name: "项目引用" })).toBeVisible();
    const scrollAfter = await page.evaluate(() => {
      const scroller = document.querySelector<HTMLElement>(
        ".conversation-scroll, .messages, .transcript",
      );
      return scroller?.scrollTop ?? -1;
    });
    expect(scrollAfter).toBeLessThan(120);
  });
});
