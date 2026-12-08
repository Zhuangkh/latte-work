import { expect, test } from "@playwright/test";
import { MockWorkbenchHost } from "./mockTauri";

test.describe("Continue web-ui workspace files, Git changes, and skills", () => {
  test("browses workspace files, inspects Git diff, and toggles host skills", async ({
    page,
  }) => {
    const host = new MockWorkbenchHost();
    await host.install(page);

    await page.goto("/");
    await page.getByRole("button", { name: "展开工作区" }).click();

    // Files tab reads host directory tree and file contents.
    const filesButton = page.getByRole("button", { name: "文件", exact: true });
    await expect(filesButton).toBeVisible();
    await filesButton.click();
    await expect(page.getByText("README.md").first()).toBeVisible();
    await page.getByText("README.md").first().click();
    await expect(page.getByText("Modular E2E architecture.")).toBeVisible();

    // Changes tab loads Git review entries and unified diff hunks unconditionally.
    await page.getByRole("button", { name: "添加工作区标签" }).click();
    const changesItem = page.getByRole("menuitem", { name: "变更" });
    await expect(changesItem).toBeVisible();
    await changesItem.click();
    await expect
      .poll(() =>
        host.recordedRequests.some(
          ({ request }) => request.method === "git_review",
        ),
      )
      .toBe(true);
    await expect
      .poll(() =>
        host.recordedRequests.some(
          ({ request }) => request.method === "git_review_diff",
        ),
      )
      .toBe(true);
    await expect(
      page
        .getByRole("tabpanel", { name: "变更" })
        .getByText("Modular E2E architecture."),
    ).toBeVisible();

    // Skills page lists host-local skills and persists state toggles with explicit confirmation.
    await page.getByRole("button", { name: /技能/ }).first().click();
    await expect(page.getByText("continue-context").first()).toBeVisible();
    await expect(
      page.getByText("Built-in Continue context skill").first(),
    ).toBeVisible();

    await page
      .getByRole("button", { name: /continue-context/ })
      .first()
      .click();
    const toggle = page.getByRole("switch", { name: "启用技能" });
    await expect(toggle).toHaveAttribute("aria-checked", "true");
    await toggle.click();
    await expect(
      page.getByText("已保存。对后续新建的 Agent 会话生效。"),
    ).toBeVisible();
    await expect(
      page.getByRole("button", { name: /continue-context.*已禁用/ }).first(),
    ).toBeVisible();
    const stateChanges = host.recordedRequests.filter(
      ({ request }) => request.method === "set_skill_state",
    );
    expect(stateChanges).toHaveLength(1);
    expect(stateChanges[0]?.request).toMatchObject({
      method: "set_skill_state",
      id: "platform:continue-context",
      state: "disabled",
      expected_state: "enabled",
    });
  });
});
