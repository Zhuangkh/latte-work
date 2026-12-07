import { shortcutLabel } from "./shortcutLabel";
import { useState } from "react";
import { SettingsPane } from "./SettingsPane";
import {
  CardList,
  EmptyState,
  FilterBar,
  Kbd,
  SearchInput,
  Section,
  SectionHeader,
  SettingRow,
} from "./ui";

interface ShortcutItem {
  id: string;
  label: string;
  description: string;
  keys: readonly string[];
  keywords?: readonly string[];
}

interface ShortcutGroup {
  id: string;
  title: string;
  items: readonly ShortcutItem[];
}

const SHORTCUT_GROUPS: readonly ShortcutGroup[] = [
  {
    id: "global",
    title: "全局与导航",
    items: [
      {
        id: "new-task",
        label: "新建任务",
        description: "在当前项目创建新对话。",
        keys: ["⌘", "N"],
        keywords: ["cmd+n", "ctrl+n", "对话", "会话"],
      },
      {
        id: "open-settings",
        label: "打开设置",
        description: "快速唤起设置弹窗。",
        keys: ["⌘", ","],
        keywords: ["cmd+,", "ctrl+,", "偏好设置", "preferences"],
      },
      {
        id: "dismiss-layer",
        label: "逐层关闭菜单或弹窗",
        description: "依次关闭下拉浮层、子视图或当前弹窗。",
        keys: ["Esc"],
        keywords: ["escape", "取消", "返回"],
      },
      {
        id: "reorder-list",
        label: "调整项目与置顶对话顺序",
        description: "聚焦侧栏项目或置顶对话行后上下移动位置。",
        keys: ["⌥", "↑ / ↓"],
        keywords: ["option", "alt", "排序", "置顶"],
      },
    ],
  },
  {
    id: "composer",
    title: "对话与输入",
    items: [
      {
        id: "send-message",
        label: "发送消息",
        description: "提交当前输入框内容（输入法候选确认不触发发送）。",
        keys: ["Enter"],
        keywords: ["回车", "提交"],
      },
      {
        id: "newline-list",
        label: "换行或续写列表项",
        description: "在输入框内插入软换行，或自动编号下一条列表。",
        keys: ["Shift", "Enter"],
        keywords: ["列表", "多行"],
      },
      {
        id: "mention-file",
        label: "引用项目文件或目录",
        description: "唤起引用搜索菜单；选中目录按 Tab 可浏览下级目录。",
        keys: ["@"],
        keywords: ["tab", "附件", "路径"],
      },
      {
        id: "slash-command",
        label: "调用斜杠命令与技能",
        description: "在行首或空格后唤起当前智能体支持的命令与技能。",
        keys: ["/"],
        keywords: ["skill", "command", "技能"],
      },
      {
        id: "submit-annotation",
        label: "提交消息划词批注",
        description: "在回复文本划词评论框中快速确认批注。",
        keys: ["⌘", "Enter"],
        keywords: ["批注", "评论", "quote"],
      },
    ],
  },
  {
    id: "workspace",
    title: "工作区与视图",
    items: [
      {
        id: "open-internal-browser",
        label: "在内置浏览器中打开链接",
        description: "按住 Command 点击外部链接时在右侧工作区打开网页标签。",
        keys: ["⌘", "点击"],
        keywords: ["browser", "链接", "url"],
      },
      {
        id: "browser-find",
        label: "页面内查找",
        description: "在内置浏览器当前网页中检索文本。",
        keys: ["⌘", "F"],
        keywords: ["搜索", "查找", "find"],
      },
      {
        id: "browser-zoom",
        label: "网页缩放与实际大小",
        description: "放大、缩小内置浏览器页面，或按 ⌘ 0 恢复 100%。",
        keys: ["⌘", "+ / - / 0"],
        keywords: ["zoom", "比例"],
      },
      {
        id: "browser-history-print",
        label: "浏览历史与打印页面",
        description: "查看内置浏览器历史记录（⌘ Y）或打印／导出 PDF（⌘ P）。",
        keys: ["⌘", "Y / P"],
        keywords: ["history", "pdf", "print"],
      },
      {
        id: "diagram-zoom",
        label: "缩放架构图与 Mermaid 画板",
        description: "在消息图表画板内以鼠标指针为中心无级缩放。",
        keys: ["⌘", "滚轮"],
        keywords: ["mermaid", "画板", "diagram"],
      },
    ],
  },
];

export function ShortcutsSettings({
  onClose,
  closeDisabled = false,
}: {
  onClose?: () => void;
  closeDisabled?: boolean;
} = {}) {
  const [query, setQuery] = useState("");
  const needle = query.trim().toLocaleLowerCase();

  const groups = SHORTCUT_GROUPS.map((group) => ({
    ...group,
    items: group.items.map((item) => ({
      ...item,
      description: shortcutLabel(item.description),
      keys: item.keys.map((key) => shortcutLabel(key)),
    })),
  }));
  const filteredGroups = groups
    .map((group) => ({
      ...group,
      items: needle
        ? group.items.filter((item) =>
            [
              group.title,
              item.label,
              item.description,
              ...item.keys,
              ...(item.keywords ?? []),
            ]
              .join(" ")
              .toLocaleLowerCase()
              .includes(needle),
          )
        : group.items,
    }))
    .filter((group) => group.items.length > 0);

  return (
    <SettingsPane
      title="快捷键"
      description="工作台、对话输入与内置视图的常用键盘操作。"
      className="shortcuts-settings"
      onClose={onClose}
      closeDisabled={closeDisabled}
    >
      <FilterBar className="shortcuts-filter-bar">
        <SearchInput
          aria-label="筛选快捷键"
          placeholder="筛选快捷键..."
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          onClear={() => setQuery("")}
        />
      </FilterBar>

      {filteredGroups.length === 0 ? (
        <EmptyState
          title="没有匹配的快捷键"
          description={shortcutLabel(
            "可尝试按功能名称或按键（如 Enter、Esc、⌘）检索。",
          )}
        />
      ) : (
        filteredGroups.map((group) => (
          <Section key={group.id}>
            <SectionHeader title={group.title} count={group.items.length} />
            <CardList>
              {group.items.map((item) => (
                <SettingRow
                  key={item.id}
                  label={item.label}
                  description={item.description}
                >
                  <span className="shortcuts-keycaps">
                    {item.keys.map((key, index) => (
                      <Kbd key={`${item.id}-${index}`}>{key}</Kbd>
                    ))}
                  </span>
                </SettingRow>
              ))}
            </CardList>
          </Section>
        ))
      )}
    </SettingsPane>
  );
}
