import { expect, test } from "@playwright/test";
import {
  RealServerBridge,
  verifyGitEnvIsolation,
} from "./realServerBridge.mjs";

test.describe("Continue full-stack E2E (real React UI <-> real latte-continue-server)", () => {
  test("drives a real Claude fixture approval turn, writes to disk, and reloads from SQLite", async ({
    page,
  }) => {
    const server = await RealServerBridge.start();
    try {
      await server.install(page);
      await page.goto("/");

      await expect(
        page.getByText("fullstack-demo", { exact: true }).first(),
      ).toBeVisible();

      // Send "approve" through the real composer -> real latte-continue-server -> claude.py fixture.
      const composer = page.getByLabel("任务输入");
      await composer.click();
      await composer.fill("approve");
      await page.getByRole("button", { name: "发送任务" }).click();

      // Real server surfaces a Write tool approval card for approved.txt.
      await expect(
        page.getByRole("region", { name: "待审批操作" }),
      ).toBeVisible();
      await expect(page.getByText("approved.txt").first()).toBeVisible();
      await page.getByRole("button", { name: "允许一次" }).click();

      // Approving lets claude.py actually write approved.txt into the real project directory.
      await expect
        .poll(() => server.readProjectFile("approved.txt"), { timeout: 10_000 })
        .toBe("approved");

      // Reload the browser and confirm the durable SQLite conversation survives reload.
      await page.reload();
      await expect(
        page.getByText("fullstack-demo", { exact: true }).first(),
      ).toBeVisible();
      await page
        .getByRole("button", { name: /approve/ })
        .first()
        .click();
      await expect(page.getByText("approved.txt").first()).toBeVisible();
    } finally {
      await server.close();
    }
  });

  test("connects real @xterm/xterm in Chromium to a real latte-continue-server portable-pty shell", async ({
    page,
  }) => {
    const server = await RealServerBridge.start();
    try {
      await server.install(page);
      await page.goto("/");
      await expect(
        page.getByText("fullstack-demo", { exact: true }).first(),
      ).toBeVisible();

      await page.getByRole("button", { name: "展开工作区" }).click();
      await page.getByRole("button", { name: "终端", exact: true }).click();

      const screen = page.getByLabel("交互式终端");
      await expect(screen).toBeVisible();
      await expect(screen.locator(".xterm")).toBeVisible();

      // Type a real shell command in @xterm/xterm and verify the host PTY executes it on disk.
      const textarea = screen.locator("textarea.xterm-helper-textarea");
      await expect(textarea).toBeAttached();
      await page.waitForTimeout(300);
      await textarea.focus();
      await page.keyboard.type("printf 'FULLSTACK_PTY_OK' > pty_proof.txt");
      await page.keyboard.press("Enter");

      await expect
        .poll(() => server.readProjectFile("pty_proof.txt"), {
          timeout: 10_000,
        })
        .toBe("FULLSTACK_PTY_OK");

      // Exit cleanly so the real server reaps the PTY child process.
      await textarea.focus();
      await page.keyboard.type("exit");
      await page.keyboard.press("Enter");
      await expect
        .poll(async () => {
          const projects = await server.request({ method: "projects" });
          if (projects.kind !== "projects" || projects.projects.length === 0)
            return -1;
          const terms = await server.request({
            method: "terminals",
            project_id: projects.projects[0]!.id,
          });
          if (terms.kind !== "terminals") return -1;
          return terms.terminals.filter((t) => !t.exited).length;
        })
        .toBe(0);
    } finally {
      await server.close();
    }
  });

  test("reads real project files, real Git diffs, and persists skills.json across browser reloads", async ({
    page,
  }) => {
    const server = await RealServerBridge.start();
    try {
      server.writeProjectFile(
        "README.md",
        "# Fullstack Project\nBaseline line.\nFullstack diff proof.\n",
      );
      await server.install(page);
      await page.goto("/");
      await expect(
        page.getByText("fullstack-demo", { exact: true }).first(),
      ).toBeVisible();

      // Real Files tab reads README.md directly from the host filesystem.
      await page.getByRole("button", { name: "展开工作区" }).click();
      await page.getByRole("button", { name: "文件", exact: true }).click();
      await expect(page.getByText("README.md").first()).toBeVisible();
      await page.getByText("README.md").first().click();
      await expect(page.getByText("Fullstack diff proof.")).toBeVisible();

      // Real Changes tab runs real `git` against projectDir and renders the added line.
      await page.getByRole("button", { name: "添加工作区标签" }).click();
      await page.getByRole("menuitem", { name: "变更" }).click();
      const scopeSelect = page.getByRole("combobox", { name: "变更范围" });
      await scopeSelect.click();
      await page.getByRole("option", { name: "未提交" }).click();
      await expect(
        page
          .getByRole("tabpanel", { name: "变更" })
          .getByText("Fullstack diff proof."),
      ).toBeVisible();

      // Real Skills page toggles built-in `Continue Context`, writes stateDir/skills.json, and survives reload.
      await page.getByRole("button", { name: /技能/ }).first().click();
      await expect(page.getByText("Continue Context").first()).toBeVisible();
      await page
        .getByRole("button", { name: /Continue Context/ })
        .first()
        .click();
      await page.getByRole("switch", { name: "启用技能" }).click();
      await expect(
        page.getByText("已保存。对后续新建的 Agent 会话生效。"),
      ).toBeVisible();

      await expect
        .poll(() => {
          const raw = server.readStateFile("skills.json");
          return raw
            ? JSON.parse(raw).platform?.["platform:continue-context"]
            : null;
        })
        .toBe("disabled");

      await page.reload();
      await page.getByRole("button", { name: /技能/ }).first().click();
      await expect(
        page.getByRole("button", { name: /Continue Context.*已禁用/ }).first(),
      ).toBeVisible();
    } finally {
      await server.close();
    }
  });

  test("isolates fixture git setup from inherited caller GIT_DIR / GIT_WORK_TREE / GIT_INDEX_FILE", async () => {
    const result = await verifyGitEnvIsolation();
    expect(result).toEqual({
      callerHeadUnchanged: true,
      callerCommitCount: 1,
      callerUserName: "Caller",
      callerStatus: "",
      fixtureHasDistinctHead: true,
    });
  });
});
