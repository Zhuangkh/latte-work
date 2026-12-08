import { useEffect, useMemo, useRef, useState } from "react";
import {
  Archive,
  Bot,
  Compass,
  Info,
  Keyboard,
  Palette,
  Plug,
  Server,
  Sparkles,
  type LucideIcon,
} from "lucide-react";
import { AboutSettings } from "./AboutSettings";
import { AgentSettings } from "./AgentSettings";
import { AppearanceSettings } from "./AppearanceSettings";
import { ArchivedChats } from "./ArchivedChats";
import { BrowserSettings } from "./BrowserSettings";
import { isHiddenOrInert, useModalBehavior } from "./Modal";
import { ProviderSettings } from "./ProviderSettings";
import { ShortcutsSettings } from "./ShortcutsSettings";
import { SkillsSettings } from "./SkillsSettings";
import { WindowControls } from "./WindowControls";
import { SSHSettings } from "./SSHSettings";
import type { Workbench } from "./useWorkbench";
import { NavRow, SearchInput } from "./ui";

export type SettingsTabId = Workbench["settingsTab"];

interface SettingsTabItem {
  id: SettingsTabId;
  label: string;
  icon: LucideIcon;
  keywords: readonly string[];
}

interface SettingsTabGroup {
  id: string;
  label: string;
  items: readonly SettingsTabItem[];
}

export const SETTINGS_GROUPS: readonly SettingsTabGroup[] = [
  {
    id: "ai",
    label: "AI 能力",
    items: [
      {
        id: "agents",
        label: "智能体",
        icon: Bot,
        keywords: [
          "连接与 agent",
          "agent",
          "agents",
          "claude",
          "codex",
          "opencode",
          "cursor",
          "traex",
          "环境变量",
          "env",
          "运行主机",
        ],
      },
      {
        id: "providers",
        label: "模型提供商",
        icon: Plug,
        keywords: [
          "模型",
          "provider",
          "providers",
          "anthropic",
          "openai",
          "api key",
          "base url",
          "1m",
        ],
      },
      {
        id: "skills",
        label: "技能",
        icon: Sparkles,
        keywords: [
          "skill",
          "skills",
          "slash",
          "斜杠命令",
          "全局技能",
          "导入技能",
          "创建技能",
        ],
      },
    ],
  },
  {
    id: "general",
    label: "通用",
    items: [
      {
        id: "browser",
        label: "浏览器",
        icon: Compass,
        keywords: [
          "browser",
          "链接",
          "打开方式",
          "内置浏览器",
          "系统默认浏览器",
          "url",
        ],
      },
      {
        id: "ssh",
        label: "SSH 主机",
        icon: Server,
        keywords: [
          "ssh 连接",
          "ssh",
          "远程主机",
          "远程连接",
          "端口",
          "私钥",
          "身份文件",
          "密码",
          "devbox",
        ],
      },
      {
        id: "archived",
        label: "已归档的聊天",
        icon: Archive,
        keywords: ["归档", "archive", "archived", "历史对话", "恢复聊天"],
      },
    ],
  },
  {
    id: "interface",
    label: "界面",
    items: [
      {
        id: "appearance",
        label: "外观",
        icon: Palette,
        keywords: [
          "appearance",
          "主题",
          "theme",
          "深色",
          "浅色",
          "配色",
          "字体",
          "字重",
          "对比度",
          "毛玻璃",
          "latte",
        ],
      },
      {
        id: "shortcuts",
        label: "快捷键",
        icon: Keyboard,
        keywords: [
          "shortcut",
          "shortcuts",
          "keybindings",
          "键盘",
          "热键",
          "cmd",
          "ctrl",
          "enter",
          "esc",
        ],
      },
    ],
  },
  {
    id: "about",
    label: "关于",
    items: [
      {
        id: "about",
        label: "关于",
        icon: Info,
        keywords: [
          "about",
          "版本",
          "version",
          "server",
          "服务实例",
          "诊断",
          "continue",
        ],
      },
    ],
  },
];

function filterSettingsGroups(query: string): SettingsTabGroup[] {
  const tokens = query.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) {
    return [...SETTINGS_GROUPS];
  }
  return SETTINGS_GROUPS.map((group) => ({
    ...group,
    items: group.items.filter((item) => {
      const haystack = [group.label, item.label, item.id, ...item.keywords]
        .join(" ")
        .toLocaleLowerCase();
      return tokens.every((token) => haystack.includes(token));
    }),
  })).filter((group) => group.items.length > 0);
}

export function SettingsPage({
  state,
  active,
  onCreateSkill,
}: {
  state: Workbench;
  active: boolean;
  onCreateSkill?: (hostId: string) => void;
}) {
  const tab = state.settingsTab;
  const setTab = state.setSettingsTab;
  const [navQuery, setNavQuery] = useState("");
  const [agentBusy, setAgentBusy] = useState(false);
  const [providerBusy, setProviderBusy] = useState(false);
  const [skillsBusy, setSkillsBusy] = useState(false);
  const [sshBusy, setSshBusy] = useState(false);
  const [archiveBusy, setArchiveBusy] = useState(false);
  const navigation = useRef<HTMLDivElement>(null);
  const dialog = useRef<HTMLElement>(null);
  const busy =
    agentBusy || providerBusy || skillsBusy || sshBusy || archiveBusy;

  const filteredGroups = useMemo(
    () => filterSettingsGroups(navQuery),
    [navQuery],
  );
  const visibleTabs = useMemo(
    () => filteredGroups.flatMap((group) => group.items),
    [filteredGroups],
  );

  useModalBehavior(dialog, active);

  useEffect(() => {
    if (!active) {
      setNavQuery("");
      return;
    }
    navigation.current
      ?.querySelector<HTMLButtonElement>(`#settings-tab-${tab}`)
      ?.focus();
  }, [active]);

  function updateNavQuery(nextQuery: string) {
    setNavQuery(nextQuery);
    if (!nextQuery.trim() || busy) return;
    const nextMatches = filterSettingsGroups(nextQuery).flatMap(
      (group) => group.items,
    );
    if (
      nextMatches.length > 0 &&
      !nextMatches.some((entry) => entry.id === tab)
    ) {
      setTab(nextMatches[0].id);
    }
  }

  function close() {
    if (!busy) {
      state.setModal(state.settingsReturnToProject ? "project" : null);
      state.setSettingsReturnToProject(false);
    }
  }

  return (
    <div
      className="ui-dialog-backdrop settings-modal-backdrop"
      hidden={!active}
      onPointerDown={(event) => {
        if (event.target === event.currentTarget && !busy) close();
      }}
    >
      <section
        ref={dialog}
        className="settings-modal"
        role="dialog"
        aria-modal="true"
        aria-label="设置"
        tabIndex={-1}
        onKeyDown={(event) => {
          if (
            !event.defaultPrevented &&
            !event.nativeEvent.isComposing &&
            event.key === "Escape" &&
            !busy &&
            !isHiddenOrInert(dialog.current) &&
            !document.querySelector(".ssh-password-modal")
          ) {
            event.preventDefault();
            event.stopPropagation();
            close();
          }
        }}
      >
        <div className="settings-window-drag" data-tauri-drag-region>
          {active && <WindowControls />}
        </div>
        <aside className="settings-navigation">
          <div className="settings-nav-header">
            <h1>设置</h1>
            <SearchInput
              size="sm"
              className="settings-nav-search"
              aria-label="搜索设置"
              placeholder="搜索设置..."
              value={navQuery}
              clearLabel="清空设置搜索"
              onChange={(event) => updateNavQuery(event.target.value)}
              onClear={() => setNavQuery("")}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing) return;
                if (event.key === "Escape" && navQuery.length > 0) {
                  event.preventDefault();
                  event.stopPropagation();
                  setNavQuery("");
                  return;
                }
                if (
                  (event.key === "ArrowDown" || event.key === "Enter") &&
                  visibleTabs.length > 0 &&
                  !busy
                ) {
                  event.preventDefault();
                  const target = visibleTabs.some((entry) => entry.id === tab)
                    ? tab
                    : visibleTabs[0].id;
                  setTab(target);
                  navigation.current
                    ?.querySelector<HTMLButtonElement>(
                      `#settings-tab-${target}`,
                    )
                    ?.focus();
                }
              }}
            />
          </div>

          <div className="settings-nav-scroll">
            <div
              ref={navigation}
              className="settings-nav-list"
              role="tablist"
              aria-label="设置分类"
              aria-orientation="vertical"
              onKeyDown={(event) => {
                if (
                  busy ||
                  visibleTabs.length === 0 ||
                  !["ArrowUp", "ArrowDown", "Home", "End"].includes(event.key)
                )
                  return;
                event.preventDefault();
                const current = Math.max(
                  0,
                  visibleTabs.findIndex((entry) => entry.id === tab),
                );
                const next =
                  event.key === "Home"
                    ? 0
                    : event.key === "End"
                      ? visibleTabs.length - 1
                      : (current +
                          (event.key === "ArrowDown" ? 1 : -1) +
                          visibleTabs.length) %
                        visibleTabs.length;
                const nextId = visibleTabs[next].id;
                setTab(nextId);
                if (!active) return;
                navigation.current
                  ?.querySelector<HTMLButtonElement>(`#settings-tab-${nextId}`)
                  ?.focus();
              }}
            >
              {filteredGroups.map((group) => (
                <div key={group.id} className="settings-nav-group">
                  <div className="settings-nav-group-label" role="presentation">
                    {group.label}
                  </div>
                  <div className="settings-nav-group-items" role="presentation">
                    {group.items.map(({ id, label, icon: Icon }) => {
                      const isSelected = tab === id;
                      const isTabbable =
                        isSelected ||
                        (!visibleTabs.some((entry) => entry.id === tab) &&
                          visibleTabs[0]?.id === id);
                      return (
                        <NavRow
                          key={id}
                          id={`settings-tab-${id}`}
                          role="tab"
                          selected={isSelected}
                          aria-selected={isSelected}
                          aria-controls={`settings-panel-${id}`}
                          tabIndex={isTabbable ? 0 : -1}
                          disabled={busy}
                          icon={<Icon size={15.5} />}
                          onClick={() => setTab(id)}
                        >
                          {label}
                        </NavRow>
                      );
                    })}
                  </div>
                </div>
              ))}
            </div>
            {visibleTabs.length === 0 && (
              <p className="settings-nav-empty" role="status">
                未找到匹配的设置项
              </p>
            )}
          </div>
        </aside>

        <div className="settings-body">
          <section
            id="settings-panel-agents"
            className="settings-tabpanel"
            role="tabpanel"
            aria-labelledby="settings-tab-agents"
            hidden={tab !== "agents"}
          >
            <AgentSettings
              state={state}
              active={active && tab === "agents"}
              onBusy={setAgentBusy}
              onClose={close}
              closeDisabled={busy}
            />
          </section>
          <section
            id="settings-panel-providers"
            className="settings-tabpanel"
            role="tabpanel"
            aria-labelledby="settings-tab-providers"
            hidden={tab !== "providers"}
          >
            <ProviderSettings
              active={active && tab === "providers"}
              onBusy={setProviderBusy}
              onClose={close}
              closeDisabled={busy}
            />
          </section>
          <section
            id="settings-panel-skills"
            className="settings-tabpanel"
            role="tabpanel"
            aria-labelledby="settings-tab-skills"
            hidden={tab !== "skills"}
          >
            {tab === "skills" && (
              <SkillsSettings
                state={state}
                active={active && tab === "skills"}
                onBusy={setSkillsBusy}
                onCreate={onCreateSkill}
                onClose={close}
                closeDisabled={busy}
              />
            )}
          </section>
          <section
            id="settings-panel-browser"
            className="settings-tabpanel"
            role="tabpanel"
            aria-labelledby="settings-tab-browser"
            hidden={tab !== "browser"}
          >
            <BrowserSettings onClose={close} closeDisabled={busy} />
          </section>
          <section
            id="settings-panel-ssh"
            className="settings-tabpanel"
            role="tabpanel"
            aria-labelledby="settings-tab-ssh"
            hidden={tab !== "ssh"}
          >
            <SSHSettings
              state={state}
              onBusy={setSshBusy}
              onClose={close}
              closeDisabled={busy}
            />
          </section>
          <section
            id="settings-panel-archived"
            className="settings-tabpanel"
            role="tabpanel"
            aria-labelledby="settings-tab-archived"
            hidden={tab !== "archived"}
          >
            <ArchivedChats
              state={state}
              active={active && tab === "archived"}
              onBusy={setArchiveBusy}
              onClose={close}
              closeDisabled={busy}
            />
          </section>
          <section
            id="settings-panel-appearance"
            className="settings-tabpanel"
            role="tabpanel"
            aria-labelledby="settings-tab-appearance"
            hidden={tab !== "appearance"}
          >
            {tab === "appearance" && (
              <AppearanceSettings onClose={close} closeDisabled={busy} />
            )}
          </section>
          <section
            id="settings-panel-shortcuts"
            className="settings-tabpanel"
            role="tabpanel"
            aria-labelledby="settings-tab-shortcuts"
            hidden={tab !== "shortcuts"}
          >
            {tab === "shortcuts" && (
              <ShortcutsSettings onClose={close} closeDisabled={busy} />
            )}
          </section>
          <section
            id="settings-panel-about"
            className="settings-tabpanel"
            role="tabpanel"
            aria-labelledby="settings-tab-about"
            hidden={tab !== "about"}
          >
            {tab === "about" && (
              <AboutSettings
                state={state}
                onClose={close}
                closeDisabled={busy}
              />
            )}
          </section>
        </div>
      </section>
    </div>
  );
}
