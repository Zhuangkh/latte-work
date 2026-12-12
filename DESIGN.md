# Continue Design System (`DESIGN.md`)

This document is the authoritative visual, geometric, optical-surface,
interaction, and component contract for the Continue desktop client
(`apps/desktop/`).

**Core rule — Component-First, Token-First:** Every new or refactored page,
workspace pane, toolbar, dialog, popover, composer surface, or settings view
**must** compose primitives from `apps/desktop/src/ui/` and tokens from
`apps/desktop/src/tokens.css`. Never introduce ad-hoc `border-radius`, control
`height`, raw hex colors, per-item padded boulder cards, or one-off
popover/dialog wrappers in feature stylesheets.

Detailed behavioral invariants for existing workflows (drag reorder, keyboard
shortcuts, session lifecycle, bounded pagination) remain documented in
`docs/design-system.md`. When older prose in `docs/design-system.md` conflicts
with token values, geometry, or component rules below, **`DESIGN.md` +
`tokens.css` + `src/ui/` win**.

---

## 1. Complete UI Control Catalog (`apps/desktop/src/ui/`)

Import all shared layout, form, surface, navigation, overlay, and feedback
controls from `./ui`:

```tsx
import {
  // 1. Stage & Pane Topology
  StageIsland,
  Topbar,
  Subbar,
  SplitHandle,
  // 2. Page, Section & Toolbar Layout
  PageContainer,
  PageHeader,
  Section,
  SectionHeader,
  FilterBar,
  // 3. Action Controls
  Button,
  IconButton,
  // 4. Form & Selection Controls
  Field,
  TextInput,
  InputGroup,
  TextArea,
  SearchInput,
  Select,
  Switch,
  Checkbox,
  Slider,
  ColorField,
  ChoiceGroup,
  // 5. Surfaces, Grouped Lists & Disclosures
  Card,
  CardHeader,
  CardFooter,
  CardList,
  ItemRow,
  SettingRow,
  NavRow,
  Disclosure,
  Well,
  FloatingPill,
  // 6. Mode Switchers, Category Tabs & Data Tables
  Segmented,
  Tabs,
  DataTable,
  // 7. Overlays & Modals
  Popover,
  MenuTitle,
  MenuRow,
  MenuSeparator,
  Dialog,
  // 8. Semantic Signals, Notices & Empty States
  StatusSignal,
  Badge,
  NoticeBanner,
  EmptyState,
  Kbd,
  DiffStat,
  StateBlock,
} from "./ui";
```

| Module | Primitives | Responsibility & When to Use |
| --- | --- | --- |
| `ui/Stage.tsx` | `StageIsland`, `Topbar`, `Subbar`, `SplitHandle` | Right-hand `12px` single stage island (`6px` inset, `overflow: clip; isolation: isolate`), `38px` island topbars (`44px - 6px` aligned with window drag bar), `38px` secondary toolbars, and `1px` orthogonal pane splits. |
| `ui/Layout.tsx` | `PageContainer`, `PageHeader`, `Section`, `SectionHeader`, `FilterBar` | Centered page rhythm (`680px` standard / `960px` wide), page title + description + primary CTA, grouped section headers (`icon + title + host + count`), and height-locked horizontal search/filter bars (provides `ControlSizeContext` `"md"`). |
| `ui/Button.tsx` | `Button`, `IconButton` | All action triggers (`primary`, `elevated`, `subtle`, `ghost`, `danger` across `lg:36`, `md:32`, `sm:28`, `xs:24`), with `busy` spinner, `leading`/`trailing` icons, `active` elevation, and `fullWidth` support. |
| `ui/Select.tsx` | `Select` | Application-owned dark/light-aware combobox (`size="lg" \| "md" \| "sm"`, `variant="well" \| "ghost"`, `leading` icon, `searchable`, `menuTitle`, `align="start" \| "end"`, full keyboard + IME safety). Re-exported by `src/Select.tsx`. |
| `ui/Form.tsx` | `Field`, `TextInput`, `InputGroup`, `TextArea`, `SearchInput`, `Switch`, `Checkbox`, `Slider`, `ColorField`, `ChoiceGroup` | Size-locked inputs (`lg:36`, `md:32`, `sm:28`), input + trailing button groups, monospace ENV/code textareas, clearable search inputs, accessible `role="switch"` toggles, optical `Checkbox`, tabular range sliders, `#RRGGBB` color fields, and `role="radiogroup"` choice pills/cards. |
| `ui/Surface.tsx` | `Card`, `CardHeader`, `CardFooter`, `CardList`, `Disclosure`, `Well`, `FloatingPill` | `10px` optical cards, dirty-state save footers, `1px` hairline-divided grouped record lists (`CardList`), `<details>` accordions (`Disclosure`), recessed `8px` slots (`Well`), and `28px` elevated floating pills (`FloatingPill`). |
| `ui/ListRow.tsx` | `ItemRow`, `SettingRow`, `NavRow` | Compact `48–54px` structured record rows (`ItemRow` for Agents, Archived Chats, SSH hosts, Providers), two-column preference rows (`SettingRow`, provides `ControlSizeContext` `"md"`), and matte borderless 2-axis sidebar/nav rows (`NavRow`). |
| `ui/Segmented.tsx` | `Segmented` | Mode switchers (`Unified / Split`, `源码 / 预览`) with `10px` recessed track and `8px` elevated active thumb (`default:28px` or `md:32px`). |
| `ui/Tabs.tsx` | `Tabs` | Category tab strips (`variant="pill" \| "underline"`, `role="tablist"` with roving arrow-key focus and tabular item counts, e.g. Skills scope tabs). |
| `ui/Table.tsx` | `DataTable` | `10px` framed compact data tables with muted headers, `1px` hairline dividers, and tabular numerals (e.g. Provider model catalog). |
| `ui/Overlay.tsx` | `Popover`, `MenuTitle`, `MenuRow`, `MenuSeparator`, `Dialog` | Viewport-clamped `10px` elevated menus and standardized `14px` modal dialogs (`sm:380`, `md:480`, `lg:600`) atop `Modal.tsx`'s nested `inert` focus containment stack. |
| `ui/Feedback.tsx` | `StatusSignal`, `Badge`, `NoticeBanner`, `EmptyState`, `Kbd`, `DiffStat`, `StateBlock` | 5-state semantic status signals, `5px` micro badges/keycaps, inline alert/status banners (`NoticeBanner`), calm `10px` zero-data blocks (`EmptyState`), and tabular `+add / -del` stats. |

---

## 2. Spatial Window Topology, Narrow-Viewport Budget & Concentric Geometry

### Multi-Plane Spatial Hierarchy

1. **`L1` Window Shell & Sidebar (`--color-shell` / `--color-sidebar`)**: Left
   navigation plane (`--color-sidebar`) with optional macOS vibrancy
   (`backdrop-filter: blur(28px) saturate(150%)`) and a pinned top-left sidebar
   toggle beside the macOS traffic lights (`x = 80px`, explicit click-only toggle
   without hover-peek popups).
2. **`L2` Left-Edge Sheet Stage (`StageIsland`, `--color-canvas`)**: Houses both
   the primary conversation canvas and the collapsible right workspace in one
   container whose **top, right, and bottom edges always stay `0px` flush** with
   the native macOS window (`margin: 0`, constant `44px` titlebar height), while
   its **left edge** carries `12px` rounded corners
   (`border-radius: var(--radius-island) 0 0 var(--radius-island)`) and subtle
   leftward elevation (`--shadow-island`) over the open sidebar — straightening
   cleanly to `border-radius: 0; box-shadow: none` when collapsed without any
   outer moat or top/right/bottom expansion jump.
3. **`L2b` Auxiliary Workspace Tint (`--workspace-bg`)**: Non-expanded right
   workspace panes (`任务概览`, `文件`, `变更 Diff`, `终端`, `浏览器`, `SideChat`)
   use a subtle recessed mix (`78% canvas + 22% shell`) separated from the focal
   conversation stage by a straight `1px` orthogonal `SplitHandle`.
4. **`L3` Optical Cards & Double-Bezel Composer (`--color-card` / `--color-composer`)**:
   Grouped cards (`10px`) and the elevated input cockpit (`12px`,
   `--shadow-composer` resting -> `--shadow-composer-focus` on `:focus-within`).

### Narrow-Window Stage Budget (`workspaceState.ts` & `@container` Queries)

- **Stage Width Floor**: `CONVERSATION_MIN_WIDTH = 340px`,
  `WORKSPACE_MIN_WIDTH = 280px`, `STAGE_ISLAND_INSET = 0px`,
  `SIDEBAR_HANDLE_WIDTH = 4px`, `WORKSPACE_HANDLE_WIDTH = 1px`. Right workspace
  width clamps dynamically to `stageWidth - 340 - 1` so opening the right pane on
  a `960 × 640` window never crushes the conversation column.
- **Container-Driven Responsive Gutters**:
  - `@container conversation (max-width: 480px)` shrinks `--content-gutter` to
    `12px`; `(max-width: 380px)` shrinks it to `8px`.
  - `@container composer (max-width: 480px)` tightens composer padding and hides
    secondary effort labels before truncating the model name; permission text
    collapses to icon-only strictly below `260px`.

### Concentric Corner Radius Ladder (`R_outer = R_inner + padding`)

| Token | Value | Scope |
| --- | --- | --- |
| `--radius-window` | `16px` | Native macOS window frame |
| `--radius-dialog` | `14px` | Modal dialogs (`Dialog`, `SettingsPage` `.settings-modal`) |
| `--radius-island` | `12px` | `StageIsland`, `.sidebar-preview`, `Composer`, user message bubble |
| `--radius-card` / `--radius-track` | `10px` | `Card`, `CardList`, `DataTable`, `EmptyState`, `ApprovalCard`, `Popover`, `.composer-menu`, `Segmented` track |
| `--radius-control` | `8px` | **All** buttons, icon buttons, inputs, `SearchInput`, `Select`, `NoticeBanner`, `NavRow`, `MenuRow`, `FloatingPill`, `.activity-well`, workspace tabs, segmented thumbs |
| `--radius-badge` | `5px` | `<Kbd>`, `<Badge>`, inline `<code>`, `.composer-link-pill`, `.annotation-marker`, tool status tags |
| `--radius-pill` | `999px` | Reserved strictly for `Switch` tracks, status dots, and circular swatches |

Do not introduce arbitrary intermediate radii (`3px`, `18px`, `20px`, `24px`, or
`50%` action buttons; only ultra-dense `28px` `.composer-menu-option` rows inside
`4px`-padded `10px` autocomplete menus use concentric `6px` `10 - 4` inner radius).

---

## 3. Control Heights, Horizontal Bar Lock & Typography

### Four-Tier Control Height Matrix (Strict Horizontal Alignment Rule)

Controls placed side-by-side in the same horizontal bar **must** use the exact
same `size` token so heights, text baselines, and `8px` corner radii align to
the subpixel:

| Size Token | CSS Variable | Height | Mandatory Scope |
| --- | --- | --- | --- |
| `lg` | `--control-height-lg` | `36px` (`34px` on `Button`) | Standalone vertical form fields inside `Dialog`s and subview forms (`Field` + `TextInput size="lg"` / `Select size="lg"`). |
| `md` | `--control-height-md` | `32px` (`30px` `--button-height` standalone; `32px` inside `FilterBar` / `InputGroup`) | **Default** for `FilterBar` (`SearchInput` + `Select` + `Button`), `SettingRow` controls, `NavRow`, `MenuRow`, and modal/subview footer CTAs. |
| `sm` | `--control-height-sm` | `28px` | Compact `Topbar` / `Subbar` / `SettingsPane` header actions (`+ 添加`), `IconButton` hit targets (`28×28px`), `FloatingPill`, `.composer-menu-option`, and inline `ItemRow` actions (`取消归档`, `编辑`). |
| `xs` | `--control-height-xs` | `24px` | Dense inline micro actions (`查看完整输入`, `重试`) and compact `Segmented` items. |

- **Tactile Keycap Button Grammar (`Button` & `IconButton`)**:
  - **Unified `border-box` Geometry & Optical Icon Compensation**: Every `Button` and
    `IconButton` reserves a `1px solid` border slot (`transparent` on `ghost`) with
    size-proportional radii (`8px / 7px / 6px / 5px`) and tighter inline padding on
    any edge carrying a `leading` or `trailing` icon (`data-has-leading` /
    `data-has-trailing`), plus crisp `translateY(0.5px)` vertical press without
    blur-inducing `scale()`.
  - **Semantic Variant Hierarchy**:
    - `primary`: Reserved strictly for the single commit CTA of a form, dialog, or
      approval card (`保存并连接`, `保存`, `创建项目`, `允许一次`, `提交回答`). Never place a
      high-contrast `primary` slab in `SettingsPane` headers or `FilterBar`s.
    - `elevated`: Tactile raised keycap (`--color-btn-elevated` + `--color-border-strong`
      + top inner rim `--color-btn-rim`) for page/toolbar creation triggers (`+ 添加`
      in `SSHSettings` / `ProviderSettings` / `SkillAddMenu`). Inside
      `.settings-pane-header`, separate `.settings-pane-toolbar` from the modal
      close `×` button with a `1px` vertical hairline.
    - `subtle`: Default secondary keycap (`--color-btn-bg` + `--color-border`) for
      `取消`, `编辑` (clean label without redundant trailing `>` chevrons), `拒绝`, and
      `跳过`.
    - `ghost` (`IconButton` default across `Topbar`, `Workspace` tab header, `Subbar`,
      `Sidebar`, `BrowserPane`, and `TaskInfo`): `28×28` (`size="sm"`, `6px` radius)
      borderless chrome control — transparent at rest, `--color-hover` on hover, and
      flat borderless neutral fill (`background: var(--color-selected)`,
      `border-color: transparent`, `color: var(--color-text)`, `box-shadow: none`,
      never brand-blue icon tint) whenever toggled on or holding an open popover/menu.
      Across workspace `Subbar`s (`子智能体` `List`, `文件` `Folders`, `变更` `PanelRight`,
      `浏览器` `MoreHorizontal`), transient actions (`刷新`) precede stateful view toggles
      (`源码/预览`, `自动换行`, `并排差异`) and the right-rail/menu toggle anchors in the
      far-right `8px` slot directly aligned beneath the workspace header's `PanelRight`.
    - `danger` & `intent="danger"`: Calibrated crimson keycap (`--color-danger-surface`,
      `--color-danger-border`, `--color-danger-text`) for destructive confirmations
      (`确认移除`, `确认删除`, `卸载`). Row-level delete icons use `variant="ghost"
      intent="danger"` (muted at rest, crimson on hover), and inline row
      confirmations always follow left-to-right `[取消 (subtle)] [确认移除/删除 (danger)]`
      ordering matching Dialog footers.
    - **Busy vs Inert Disabled States (`aria-busy="true"` vs `:disabled`)**:
      Inert `:disabled` controls flatten via explicit token mixes (`opacity: 1`,
      `transition: none`) rather than group `opacity < 1` transitions so flex
      reflows inside frosted dialogs never leave WKWebView backing-store strips;
      actively submitting `busy` buttons (`aria-busy="true"`) wrap their spinner
      inside `.ui-btn-spinner` and preserve their semantic `primary` / `danger` /
      `subtle` fill at calm active intensity instead of collapsing into
      `--color-disabled-bg`.

- **Toolbar Non-Wrap Priority**: Inside `.ui-page-actions > .ui-filter-bar` (e.g.
  `SkillsSettings`), `.ui-search-wrap` uses `flex: 0 1 220px` (`min-width: 150px`)
  and `.ui-select-trigger` uses `flex: 0 0 auto` so search, host selector,
  refresh, and primary `+ 添加` stay on one horizontal row on wide viewports and
  wrap cleanly only when constrained.
- **Zero Baked Margin**: Never bake outer `margin-top` onto individual form
  controls (`TextInput`, `SearchInput`, `Select`); parent layout containers
  (`Field`, `FilterBar`, `InputGroup`, `SettingRow`) own all inter-element spacing.

### Typography & Strict Two-Family Specification

- **5-Step Type Scale**: `11px` (`--text-xs` micro metadata/badges) · `12px`
  (`--text-sm` labels/toolbars/code/descriptions) · `13px` (`--text-md` default UI,
  lists, tool rows, composer editor) · `14px` (`--text-lg` UI primary actions &
  user bubbles) / `14.5px` (`--text-body` Markdown prose & tables, `line-height: 1.7`) ·
  `18px` (`--text-heading` page titles; `15px` `--text-subheading` for modal/pane
  headers; `20px` `--text-page-title` for welcome hero; `18.5px / 16.5px / 15.5px / 14.5px`
  for Markdown `h1`–`h4+` headings).
- **Strict Two-Family Font Norm (`fonts.css` + `tokens.css` + `appearance.ts`)**:
  To prevent visual fragmentation across dense Chinese + English engineering screens,
  every surface in Continue obeys a strict **Two-Family Rule** (`--font-ui` unified
  sans-serif + `--font-code` 5-category whitelist), backed by native Apple optical
  pairings on macOS and offline bundled SIL OFL variable `.woff2` fonts (`Inter Variable`,
  `JetBrains Mono Variable`, `Newsreader Variable` in `apps/desktop/src/fonts/`):
  1. **Unified Primary Sans-Serif (`--font-ui`, inherited by `--font-content` via default `contentFont: "inherit"`)**:
     - Stack: `-apple-system, BlinkMacSystemFont, "SF Pro Text", "Inter Variable", "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei UI", sans-serif` (`--weight-ui: 500`, `--weight-content: 400`, `--weight-content-emphasis: 600`).
     - Covers **95% of the interface**: sidebar navigation, topbars, welcome screen,
       assistant/SideChat Markdown headings & prose (`14.5px`, `line-height: 1.7`,
       with `strong` rendered at `600` in high-contrast `--color-text-strong`),
       GFM data tables, composer controls, `ModelPicker` (`claude-opus[1m]`,
       fixed-width `auto / high`), `AgentPicker` / `.agent-badge` (`Claude Code`), host labels
       (`Devbox`), status `<Badge>`s, turn elapsed summaries (`用时 53秒`), phase step
       counts (`· 71 步`), timestamps (`今天 16:43`), and usage readouts.
     - **"Dim the Ink, Keep the Weight" (`减色不减骨`)**: Navigation rows (`14px` top
       actions, `13.5px` section headers and project rows, `13px` session rows) hold
       full-bodied `500` strokes paired with `1.75–1.85px` icons, expressing hierarchy
       via ink luminosity (`88%` primary ink vs `--color-text-secondary`) rather than
       frail `400` hairlines, with polarity-aware smoothing (`antialiased` in dark mode;
       `auto` in light mode).
     - **Tabular Numerals Without Font Switching**: Align counts, timestamps, durations,
       slider values, and table metrics via `font-variant-numeric: tabular-nums` on
       `--font-ui` — **never** switch UI labels or Chinese text to `--font-code` merely
       for numeric alignment, and never default `--font-content` to serif (`Newsreader` /
       `Songti SC` remains strictly user opt-in via `AppearanceSettings`).
  2. **Monospace 5-Category Whitelist (`--font-code` = `ui-monospace, "SF Mono", "JetBrains Mono Variable", ..., "PingFang SC", monospace`)**:
     `--font-code` is permitted **only** in five genuine code/technical contexts:
     - ① **Code & Preformatted Blocks**: Inline `<code>`, `<pre>`, `.code-view`, and
       `.composer-md-codeblock`.
     - ② **Terminal & Raw Execution Output**: `.activity-terminal-prompt`,
       `.activity-output pre`, `.turn-error-well pre`, `.ssh-setup pre`, and xterm.
     - ③ **Code Diffs & Line Stats**: `.activity-diff-lines`, `.review-diff`, and
       `<DiffStat>` (`+add -del`).
     - ④ **Filesystem Paths, Technical IDs & ENV/Hex Inputs**: File/folder references
       (`@file` chips, `TurnChangesCard` / `GitReview` / `WorkspaceFiles` / `Skills`
       paths, commit SHAs, raw model/server IDs), `.ui-textarea--mono` (`ENV`), and
       `#RRGGBB` `<ColorField>` inputs.
     - ⑤ **Keyboard Keycaps**: `<Kbd>` (`.ui-kbd`, `.new-task span` `⌘N`, `Tab` hint).
     - Explicit `"PingFang SC"` fallback before `monospace` prevents CJK glyphs inside
       code blocks from degrading to `STHeiti`, and `font-variant-ligatures: none` on
       `code`/`pre`/diffs keeps `--flag` and `---` unambiguous.
  3. **Terminal ANSI SGR Sanitization (`ansi.tsx`)**: `FullToolOutput` and
     `TurnErrorRow` parse SGR ANSI color/weight sequences into theme-synced `.ansi-*`
     spans (`--color-ansi-0`..`--color-ansi-15`) while stripping non-SGR CSI/OSC/control
     bytes (`0x1B`) so CLI tools never leak missing-glyph tofu boxes.
- **Markdown GFM Table & Inline Code Readability (`.markdown-table-wrap` + `MessageContent.tsx`)**:
  - **Semantic Inline Code vs. Interactive File Pills**: Static Markdown inline
    `<code>` spans use restrained neutral graphite capsules (`--color-code-inline-bg`,
    `--color-code-inline-fg`, `--color-code-inline-border` — `#202228` / `#E6EAF2`
    in default dark and `#F2F4F7` / `#1F242D` in default light) so code-dense
    technical replies stay calm without blue saturation, whereas interactive
    workspace file pills (`.inline-ref-button`, `.inline-ref-link`) pair
    `--color-brand-text` with a subtle `--color-brand-soft` tint for immediate
    clickability recognition.
  - **Framed `10px` Horizontal-Hairline Scroll Container**: Wrap Markdown `<table>`
    inside `.markdown-table-wrap` (`border-radius: var(--radius-card); border: 1px solid
    var(--color-border); overflow-x: auto`) while preserving native `display: table;
    width: 100%` layout, top-aligned cells (`vertical-align: top`), clean horizontal
    row hairlines without noisy vertical column grid lines, distinct `12px` `thead`
    fill, and subtle even-row / hover tracking.
  - **Adaptive CJK Column Floors**: Compute content-aware `minWidth` floors per
    `<th>`/`<td>` (`6.5rem–14.5rem` for CJK/prose columns while leaving tiny `#` /
    status columns unconstrained) so CJK category columns never collapse into
    1-character-wide vertical strips.
  - **Safe `<br>` Cell Paragraph Splitting**: Convert literal `<br>` / `<br/>` /
    `<br />` tags (outside `code` / `inlineCode`, without enabling `rehype-raw`)
    into `6px`-spaced `.markdown-cell-block` paragraphs inside `<td>`.
  - **CJK-Friendly Emphasis & Double-Tilde Strikethrough (`remarkCjkFriendly.ts`)**:
    Relax CommonMark `*` / `**` flanking across CJK characters and CJK fullwidth /
    typographic punctuation (e.g. `**故障：**全作业`, `请见**（注 1）**详情`) without
    injecting invisible DOM characters, and configure `remark-gfm` with
    `singleTilde: false` so range tildes (`` `FC-045`~`FC-066` ``, `10~20ms`) never
    render as `<del>` while preserving explicit `~~strikethrough~~`.
- **Icons**: Lucide icons at `15.5px` (`13px–14px` for auxiliary chevrons, search
  icons, and tool stream icons) with `stroke-width: 1.6`.

---

## 4. Page, Modal Settings & View Composition Recipes (Anti-Bloat Rules)

To keep every page visually calm, dense, and cohesive:

1. **Modal Settings Shell & Zero Modal-on-Modal (`SettingsPage` + `SettingsPane`)**:
   - `SettingsPage` renders as a centered two-column `14px` modal
     (`width: min(940px, 100vw - 48px)`, `height: min(660px, 100dvh - 64px)`,
     `216px` grouped `NavRow` category rail with a top `SearchInput size="sm"`
     filter + `SettingsPane` content column) over the inert workbench
     (`Modal.tsx` focus/inert stack, opened via the Sidebar Settings action or `CmdOrCtrl+,`).
   - Grouped categories:
     - **AI Capabilities**: `environments`, `providers`, `skills`
     - **General**: `browser`, `archived`
     - **Interface**: `appearance`, `shortcuts`
     - **About**: `about`
   - **Never stack a child form `<Dialog>` atop `SettingsPage`** (except transient
     system/SSH password prompts and skill detail/import dialogs). Entity-list
     pages (`EnvironmentSettings`, `ProviderSettings`) start on a collapsed
     `<CardList>` summary view and transition in-place into **Drill-down Subviews**
     (`52px` sticky breadcrumb header `< Parent / Edit Item` + scrollable
     `.settings-subview-form` + optional `54px` sticky Save/Cancel footer, with
     depth-stacked `Escape` focus restoration).
   - `EnvironmentSettings` unifies execution machines (`本机` local machine and SSH
     environments) and their installed Code Agents in one two-level hierarchy:
     Level 1 lists all Environments (`+ 添加` SSH environment); Level 2 displays
     the Environment's connection status/edit trigger alongside `<CardList>`
     `<ItemRow>`s for installed Code Agents, each with an inline ghost Default
     Provider `<Select size="sm">` (`CLI 默认` + protocol-compatible Providers)
     and an `环境变量` (`ENV`) subview button.
2. **Grouped `CardList` + `ItemRow` Over Per-Item Boulder Cards**:
   Never render a list of records (Agents, Archived Chats, SSH Hosts, Providers,
   Subagents) as separate `padding: 20px` cards or pre-expanded multi-footer
   forms. Group related records inside **one** `10px` `<CardList>` and render each
   record as a compact `48–54px` `<ItemRow>` (`10px 16px` padding) separated by
   `1px` `--color-border-subtle` hairlines, with summary `<Badge>`s and `size="sm"`
   subtle or ghost action buttons on the right.
3. **Preference Rows & Global Switcher Rules (`SettingRow` / `Select` / `Segmented`)**:
   - **Static 2–4 view modes** (`Unified | Split`, `源码 | 预览`):
     use `<Segmented>`.
   - **Dynamic entity scopes** (`运行主机`, `技能所在主机`, `所有项目`): place
     `<Select size="md">` with a leading icon in `.settings-pane-actions` or
     `<FilterBar>`.
   - **Single-choice preference rows** inside `<SettingRow>`: use borderless
     `<Select variant="ghost" align="end">` triggers opening an opaque popover
     menu with checkmarks and descriptions rather than boxed inputs on every row.
4. **Progressive Disclosure (`Disclosure`)**:
   Tuck secondary setup guides (`准备远程设备`), diagnostics (`服务与实例诊断`), and
   manual overrides (`手动输入路径`, `操作参数`) inside `<Disclosure>` rather than
   permanently expanding multi-paragraph instructions inline.

---

## 5. Perceptual OKLCH Palette, Official Preset Alignment & Signals

- **Neutral Carbon / Pure Daylight Base, Official 12-Theme Palettes & OKLCH Custom Engine (`appearance.ts` + `terminalTheme.ts`)**:
  - **12 Symmetric Built-in Presets (`Continue`, `Material`, `GitHub`, `One`, `Tokyo Night`, `Catppuccin`, `Nord`, `Rosé Pine`, `Ayu`, `Solarized`, `Everforest`, `Gruvbox`)**:
    - Every preset name is paired 1:1 across Dark and Light modes and backed by a
      complete official palette specification (multi-plane surfaces, border ramp,
      monotonic subtext hierarchy, code syntax tokens, inline code capsules, semantic
      status and diff colors, and 16-color xterm ANSI terminal palette), while keeping
      the `version: 1` `ThemeConfig` JSON schema (`accent`, `background`, `foreground`)
      100% backward compatible:
      - Dark: `Continue` (default micro-cool Neutral Carbon `#121316` canvas / `#0D0E10`
        sidebar, `#F3F4F6` crisp alabaster ink with `#FFFFFF` emphasis and `#C9CBD2`
        high-legibility secondary ink, restrained `#202228` / `#E6EAF2` inline code
        capsules, and `#6EA1F7` Glacier Ice Blue point accent),
        `Material` (`#263238` / `#EEFFFF` / `#82AAFF`), `GitHub` (`#0D1117` /
        `#E6EDF3` / `#2F81F7`), `One` (`#282C34` / `#ABB2BF` / `#528BFF`),
        `Tokyo Night` (`#1A1B26` / `#C0CAF5` / `#7AA2F7`), `Catppuccin` (Mocha
        `#1E1E2E` / `#CDD6F4` / `#CBA6F7`), `Nord` (`#2E3440` / `#ECEFF4` /
        `#88C0D0`), `Rosé Pine` (`#191724` / `#E0DEF4` / `#EBBCBA`), `Ayu`
        (`#0F1419` / `#BFBDB6` / `#E6B450`), `Solarized` (`#002B36` / `#93A1A1` /
        `#268BD2`), `Everforest` (`#2D353B` / `#D3C6AA` / `#A7C080`), and
        `Gruvbox` (`#282828` / `#EBDBB2` / `#FABD2F`).
      - Light: `Continue` (default Pure Daylight `#FFFFFF` canvas / `#F5F6F8`
        sidebar with recessed `#F3F5F8` control wells, `#15171A` deep carbon ink
        with `#090A0C` emphasis and `#3D4148` secondary ink, restrained `#F2F4F7` /
        `#1F242D` inline code capsules, and `#2563EB` royal blue point accent),
        `Material` (Lighter `#FAFAFA` / `#546E7A` / `#2962FF`),
        `GitHub` (`#FFFFFF` / `#1F2328` / `#0969DA`), `One` (`#FAFAFA` / `#383A42` /
        `#526FFF`), `Tokyo Night` (Day `#E1E2E7` / `#343B58` / `#2E7DE9`),
        `Catppuccin` (Latte `#EFF1F5` / `#4C4F69` / `#8839EF`), `Nord` (`#ECEFF4` /
        `#2E3440` / `#5E81AC`), `Rosé Pine` (Dawn `#FAF4ED` / `#575279` / `#D7827E`),
        `Ayu` (`#FCFCFC` / `#5C6166` / `#FF9940`), `Solarized` (`#FDF6E3` /
        `#586E75` / `#268BD2`), `Everforest` (`#FDF6E3` / `#5C6A72` / `#8DA101`),
        and `Gruvbox` (`#FBF1C7` / `#3C3836` / `#B57614`).
    - **Legacy Default & Preset Migration**: `readAppearance()` (`migrated-v3`)
      performs source-versioned migration (`v0` -> `v1` -> `v2` -> `v3`), upgrading
      untouched legacy `Continue`/`Latte` defaults and earlier drifted third-party
      preset triples in `localStorage` to their aligned official palettes while
      preserving user-customized palettes, imported historical JSON files, explicit
      `400` UI font weights saved on `main`, contrast, translucency, and font
      preferences.
  - **5-Step High-Clarity Luminosity Ladder**: Preserves crisp figure-ground
    readability across all seven surface planes (`canvas`, `sidebar`, `surface`,
    `card`, `elevated`, `input`, `composer`) without dimming navigation or tool
    streams into murky mid-gray:
    1. `--color-text-strong`: Maximum-anchor emphasis ink for Markdown headings,
       `**strong**` spans (`600`), and active rows (`#FFFFFF` dark / `#090A0C` light).
    2. `--color-text`: High-polarity primary prose ink (`#F3F4F6` `16.8:1` dark /
       `#15171A` `18.0:1` light).
    3. `--color-text-secondary`: Clear reading support for sidebar lists, tool
       wells, blockquotes, and diff context (`#C9CBD2` `11.3:1` dark / `#3D4148`
       `10.3:1` light).
    4. `--color-text-muted`: Quiet metadata, timestamps, step counts, and
       placeholders (`>= 4.52:1` across all surfaces; `#9397A1` `~6.3:1` dark /
       `#646A75` `~5.5:1` light), meeting WCAG AA `>= 4.5:1`.
    5. `--color-text-faint`: Non-textual decorative chrome (`$` prompt sigils,
       `/` separators, resting chevrons, diff line-number gutters; `>= 2.52:1`).
  - **Surgical Point Anchors & Soft Composer Focus Halo**: `--color-primary` is
    reserved for high-signal semantic anchors — Markdown hyperlinks, Composer
    `:focus-within` soft halo (`--shadow-composer-focus`: `1px` `32%–34%`
    accent-mixed ring + `1.5px` ultra-low-alpha whisper ring + `8px` diffused
    optical bloom) + `caret-color`,
    active sidebar session/nav capsule (`2.5px × 14px`), selected project folder
    icon, `TurnNavigator` `aria-current="location"` bar, `BrandLogo` working
    pupil glint, and the Welcome empty-state ambient spotlight + built-in
    atmospheric effects (`WelcomeSnow.tsx`, `welcomeSnowStore.ts`). Because default
    Glacier Slate Blue (`#7CA6F2` / `#2B5CD9`) is decoupled from warning amber
    (`--color-warning` `#E8B658`), the focused Composer remains unmistakable
    without colliding with elevated permission warnings.
  - **Ambient Motion & Task Lifecycle Atmosphere (`WelcomeSnowStage` & `ComposerWinterDecor`)**:
    - `.welcome-ambient-spotlight` renders a smooth multi-stop radial spotlight
      derived from `--color-primary` strictly on unsaved blank New Task stages
      (`!session && !preparingHistory && events.length === 0`), paired with subtle
      overlay noise dithering to prevent 8-bit gradient banding on dark displays.
      Switching to any existing session (`Boolean(session)` or `preparingHistory`)
      disables the spotlight and effect layers with `transition: none` on Frame 0
      so uncached history loads maintain a uniform `--color-canvas` background
      with zero gradient flash before messages render.
    - **Dual-Control Preference (`continue.ambient-motion.v2`)**: **Settings →
      Appearance** separates a global **Interface Motion** (`界面动效`) master
      `<Switch>` from an **Effect Style** (`动效风格`) `<Select>` (`自适应`
      adaptive day/night & polarity resolver plus `雾凇飘雪`, `细雨落檐`,
      `静谧极光`, `浮光微萤`, `深夜星轨`, `落樱微风`). Toggling the master
      switch off (or clicking the blank welcome stage's top-right `隐藏动效 ×`
      `<FloatingPill>`) disables every ambient effect across the workspace while
      preserving the remembered style for later re-enablement.
    - When enabled, blank New Task stages render a `30fps`-capped,
      theme-adaptive `<canvas>` effect confined to a central spotlight envelope
      (attenuated behind `.welcome h1` for crisp text legibility and harmonized
      with `.composer`), paired with `.composer-snow-crest` +
      `.composer-frost-clip` for `rime-snow` or `.composer-effect-sheen` for the
      other five styles (softening on `.composer:focus-within` and suppressed
      whenever autocomplete menus, drag overlays, approvals, or questions open).
      Submitting the first prompt smoothly fades out the welcome layer (`560ms`)
      and cancels `requestAnimationFrame` completely (`0%` idle CPU/GPU during
      active coding sessions, and paused immediately when `settingsOpen`,
      `document.hidden`, `preparingHistory`, or `prefers-reduced-motion: reduce`
      is active).
    - **Task Lifecycle, Status Signal & Focus Motion** (pure GPU-composited CSS,
      globally gated on `:root[data-ambient-motion="on"]` — so turning off
      `界面动效` freezes welcome stages, `.composer-running-stream`, completion
      glints, `<WorkingStatus>` `•••`, `<StatusSignal>` `•••` / `>_`, and task
      dock icon breathing into crisp static glyphs — and also disabled under
      `prefers-reduced-motion`):
      - **Single-Heartbeat Bottom Budget**: While `<WorkingStatus>` (`•••` in
        `--color-primary`, calm static label without text shimmer) is visible in
        the `.conversation-scroll` viewport, it owns the sole turn heartbeat;
        `.composer-running-stream` activates softly along `.composer`'s top edge
        **only** when `<WorkingStatus>` is outside the scroll viewport (measured
        directly via viewport bounds / `IntersectionObserver`, never decoupled
        scroll-distance thresholds).
      - Pending approval and question cards (`.approval-card` / `.question-card`)
        use a calm, unclipped static `inset 0 0 0 1px` `--color-primary`-tinted
        border (`color-mix(in srgb, var(--color-primary) 34%, var(--color-border))`)
        without outer pulsing halos that would clip inside `.approval-dock`.
      - Long-running tasks (`>= 15s`) emit a single `880ms` emerald-primary
        completion glint (`.conversation-completion-glint`) along the top edge
        when transitioning to `completed`.
      - Collapsing the sidebar into Focus Mode reveals a serene static top-edge
        ambient wash (`.conversation-focus-ambient`) on active conversations.
  - **Light-Mode 3-Tier Paper & Recessed Control Elevation**: In light themes
    with pure or near-white canvases (`#FFFFFF` in `Continue` and `GitHub`,
    `#FAFAFA` in `One` and `Material`), the shell/sidebar (`#F6F7F9` in `Continue`)
    and form control slots (`--color-control-bg`: `#F4F6F9`) recede cleanly below
    `#FFFFFF` cards, dialogs, and popovers, separated by `1px` `--color-border`
    hairlines and soft diffusion shadows so inputs inside `#FFFFFF` cards never
    flatten into white-on-white.
  - **Placeholder Contrast Invariant**: `--color-placeholder` equals the contrast-
    verified `--color-text-muted` token directly (`opacity: 1`), never diluted
    with background `color-mix`, so empty composer and search prompts remain
    calmly legible (`>= 3.65:1`) in Material and custom dark themes.
- **Three Optical Surface Tiers & Cohesive 4-Step Border Ramp**:
  All container rings, control borders, popover frames, and focus rings derive from
  one OKLCH-interpolated, `contrast`-scaled ramp (`--color-border-subtle` ->
  `--color-border` -> `--color-border-strong` -> `--color-focus-ring`) — never
  disconnected `rgba(255, 255, 255, ...)` outer rings that vanish over dark
  backdrops or stark `#FFFFFF` focus outlines:
  1. `Well` & Form Controls (`--color-well` / `--color-control-bg` + `--shadow-well`):
     `8px` `1px` inner hairline (`inset 0 0 0 1px var(--color-border)`) — crisp
     canvas-white fill in light mode (`--color-control-bg`) for inputs, selects,
     and color fields, and subtle recessed track fill (`--color-well`) for
     `Segmented` tracks; focuses in-place via `1px` `--focus-ring-inset` without
     outer geometry expansion. Code and terminal output wells use `--color-input`
     (`#131313` deep obsidian in dark / `#F8F8F8` soft paper-zinc in light).
  2. `Card` (`--color-card` + `--shadow-card`): `10px` grouped surface (`#FFFFFF`
     white-on-white + `1px` `--color-border` in light; `#1C1C1C` + `1px`
     `--color-border-subtle` + `3%` top specular inner rim in dark).
  3. `Elevated` (`--color-elevated` + `--shadow-elevated` / `--shadow-popover`):
     `8px`/`10px` raised surface with opaque `1px` `--color-border` /
     `--color-border-strong` perimeter. Menu and listbox rows (`MenuRow`,
     `Select`, `ModelSelector`, context menus) indicate hover/focus strictly via
     soft row fills (`--color-hover` / `--color-row-selected`) with zero focus
     border rings (`box-shadow: none`).
- **Six-State Semantic Signal Grammar (`StatusSignal`)**:
  - `running`: 3-dot `--color-primary` wave (`•••`, `3.5px` micro-dots, `1.8s`
    calm `0.21 → 0.88` wave) — primary foreground heartbeat reserved for active
    conversation turns (main conversation or side chat).
  - `background`: Baseline-aligned micro terminal prompt (`>_`
    `<TerminalPromptIcon animated />` in `16×16` viewBox, `strokeWidth: 1.28` /
    `~1.12px` physical stroke, secondary `--color-primary` mix, `1.8s` 2-beat
    left-to-right `>` → `_` soft wave at `0.86` peak) — optically lighter than
    `running` `•••`, used when conversation turns are idle while subagents or
    background commands are running, and inside `ComposerTaskDrawer` rows.
  - `waiting`: Amber `CirclePause` (`13.5px`, `--color-warning`)
  - `unread`: `5.5px` sky-blue solid dot (`--color-unread`)
  - `failed`: Coral-red `CircleAlert` (`13.5px`, `--color-danger`)
  - `unknown`: Muted `CircleHelp` (`13.5px`, `--color-text-muted`) — **Safety
    invariant:** never infer completion or success after a transport/daemon
    interruption; preserve `unknown` (`状态待确认`) until reconciled.
  - `idle`: **Visual silence** (render nothing across project, pinned, and
    recent session rows — never add decorative host globes to idle history rows).

---

## 6. Sidebar Calm Density, Vertical-Line Whitelist & Session Execution Stream

### Sidebar & Global Vertical-Line Whitelist

- **Sidebar Calm Density**: Zero colored rectangular badges on sidebar rows;
  strict 2-axis left alignment (`7px` project row vs `31px` child session title,
  flush under parent project name); single right-edge `.row-status` swapped cleanly
  with hover action buttons.
- **Global Vertical-Line Whitelist (`No Scaffold Rails for Depth <= 2`)**:
  Never draw vertical indent guide lines in the Sidebar (`项目 → 会话`) or
  Session Process Stream (`阶段簇 → 工具行 → 展开卡`). Vertical bars are allowed
  only for: ① `2.5px` `+ / -` bars inside inline code diffs, ② `2px`
  Markdown/SideChat blockquotes, and ③ `WorkspaceFiles` directory trees at depth
  `>= 3`. Level-2 tool children (`.activity-children`) indent on a pure **`22px`
  whitespace axis**, while expanded `.activity-output` wells align **flush with
  their own parent row's left edge** (`0px` at top level alongside prose/code
  blocks; `22px` inside `.activity-children`).

### Graded Tool Failure Folding & Terminal-Prompt Execution Icons (`ToolGroup` + `activity.ts`)

- **Semantic Folded Process Summary (`ProcessSummary` in `TurnTranscript.tsx`)**:
  - Completed turns fold pre-reply execution into a single-line `>_` trajectory
    summary (`<TerminalPromptIcon />` + action breakdown such as `探索 6 处 · 编辑 2 个文件 · 运行 3 条命令`
    or `思考推理`, partial failure count `N 项失败` when recovered failures occurred,
    inline `<DiffStat>` `+add -del` for confirmed edits, compact tabular duration
    `1m 26s`, and step/token counts in the hover tooltip).
  - Stopped turns (`status === "stopped"`) fold tool segments while keeping prose
    and rejected approvals visible: single-segment stopped turns render an amber
    `CircleStop` (`--color-warning`) + semantic action breakdown + confirmed
    `<DiffStat>` + compact duration + trailing `已停止` warning pill (`--color-warning`);
    multi-segment stopped turns show one top `.turn-stop-summary` banner (`CircleStop`
    + total step count + `<DiffStat>` + compact duration + `已停止` pill) so child
    `ProcessSummary` segments do not repeat `已停止`.
  - Unconfirmed tools never assert completed edits or reads (`发起 N 项操作`), and
    folded `<ProcessSummary>` headers keep a calm static `>_` icon so active
    background work does not duplicate motion above `ComposerTaskTriggers`. When
    expanded, `.turn-process-content` separates process logs from the final reply
    below with a `1px` `--color-border-subtle` bottom hairline.
- **Unified `>_` Terminal Prompt Execution Icon (`TerminalPromptIcon`)**:
  - Collapsed Level-1 `<ToolGroup>` headers and collapsed standalone Level-1
    `<ToolRow>` rows render a static `14px` `<TerminalPromptIcon />` so they do
    not compete with `<WorkingStatus>` right below them; expanded standalone
    `<ToolRow>` items and expanded Level-2 pending `<ToolRow>` items inside a
    `<ToolGroup>` render `<TerminalPromptIcon animated />` (`1.8s` 2-beat wave)
    in place of a spinning loader ring.
  - Once completed, `Bash`, `Monitor`, and subagent (`Task` / `Agent` / `Subagent`)
    rows and groups settle into the static `>_` `<TerminalPromptIcon />`.
- **Live Background Task & Async Subagent Stream Projection (`TurnTranscript.tsx`)**:
  - Launch-receipt `Bash(run_in_background: true)` / `Monitor` and async `Agent`
    tool calls reconcile by `tool_use_id` against live `subagents` and additive
    `settled_background_tasks` snapshots so active items stay `pending` (`执行中`)
    with `后台运行` / `调用子智能体` verbs until explicit terminal settlement, and
    settle as `unconfirmed` (`结果待确认`) rather than fabricated `completed` if
    an active entry disappears without a terminal record.
  - Active `backgroundTasks` spawned inside subagents or carried over from earlier
    turns merge into the latest turn's active `<ToolGroup>` alongside subagent rows
    using the same calm unbolded row anatomy (`>_ 后台运行 <title>  执行中`).
- **Keep Exploratory Failures Folded in Level-2 Phase Clusters**: Intermediate
  `failed` tool calls (e.g. probing whether a file exists or checking a command
  exit code before recovering) are grouped together with adjacent `completed` /
  `pending` / `unconfirmed` tool calls inside the same `<ToolGroup>`. Only human-
  gated interactive items (`approval`, `askuserquestion`) break out to Level 1.
- **Two-Tier Level-1 Failure Signaling**:
  1. **Calm Passthrough (Recovered / Partial Failure)**: When a phase cluster has
     both succeeded and failed steps (and did not halt the turn unrecovered),
     Level 1 keeps its neutral phase icon and appends a muted tabular count
     `探索了文件并运行了命令 · 71 步（2 项失败）` — zero red icons or red pills on
     Level 1, while preserving per-row red `CircleAlert` + `失败` badges inside
     Level 2 when expanded.
  2. **Escalated Failure (All Failed or Unrecovered Tail Halt)**: Level 1
     renders coral-red `CircleAlert` + trailing `失败` status pill **only** when
     every tool in the group failed, or when the turn ended `failed`/`stopped`
     with no assistant recovery after a trailing failed tool. Settled (`!pending`)
     `<ToolGroup>` headers also display net confirmed `<DiffStat>` (`+add -del`)
     across completed non-approximate file edits (counting `Write` `+N` only when
     tool output explicitly confirms brand-new file creation).

### Unified Semantic Execution Wells (`ToolRow` & `ApprovalCard`)

Both regular `<ToolRow>` items and `<ApprovalCard>` items (`presentation="request"`
in the live approval dock and `presentation="record"` in the transcript) share the
exact same `<ToolDetailBody>` semantic `8px` (`--radius-control`, `1px solid
var(--color-border)`) `.activity-well` containers:

- **Terminal Well (`.activity-well--terminal`)**:
  - **Conditional `cwd` Header**: Renders `.activity-well-header` with folder icon
    + directory path **only** when `input.cwd` is outside `projectPath` (or uses a
    subpath relative to `projectPath`), omitting redundant headers when running in
    the project root.
  - **`$` Prompt & Output**: `.activity-terminal-prompt` (`$` sigil + wrapped
    monospace command) above a `1px` hairline-separated `.activity-terminal-stdout`
    section (labeled `错误输出` when `status === "failed"`).
- **Diff Well (`.activity-well--diff`)**: Header with `file_path` + tabular
  `<DiffStat>` (`+add -del` or `差异已简化` warning badge) above `.activity-diff-lines`
  with GitHub-style dual `38px + 38px` old/new tabular line-number gutters
  (`--color-diff-add-gutter-bg` / `--color-diff-del-gutter-bg`), a `22px`
  non-selectable `+` / `-` sign column, `2.5px` emerald/coral left bars, and
  distinct green/crimson row fills + `<CodeSyntax>` lexical highlighting.
- **Code / Search Well (`.activity-well--code`)**: Header with target path/pattern
  + `行范围` metadata above bounded monospace output.
- **Approval Alignment Contract**: Resolved `<ApprovalCard presentation="record">`
  renders `<details class="approval-result activity-row">` with `ShieldCheck`
  (`14px`), two-tone verb + monospace target, status pill (`已完成` / `执行失败` /
  `已拒绝`), and `.activity-output` flush with its own row's left edge (`0px` top-
  level) housing `<ToolDetailBody>` + collapsible `操作参数`.

### Borderless Stream Error Row & Dual-Layer Deduplication (`TurnErrorRow`)

- **Dual-Layer Synthetic Error Deduplication**:
  - **Server (`agents/claude.rs`)**: Synthetic API error `"assistant"` frames
    (`isApiErrorMessage: true` or non-null `error`) suppress duplicate
    `EventKind::Text` and synthetic zero-token `Usage` emission so only the
    terminal `Action::Finished { failed: true, message }` is recorded.
  - **Transcript Projection (`transcript.ts`)**: Historical sessions containing
    a synthetic `text` event immediately preceding `state(status: "failed")` with
    identical trimmed text deduplicate that `text` event while preserving any
    genuine partial assistant prose streamed earlier in the turn.
- **Zero-Border Stream Row (`TurnErrorRow.tsx`)**:
  - **No Tinted Card or Colored Border**: Renders as a pure borderless stream row
    (`.turn-error-toggle`: `min-height: 28px; padding: 2px 6px; margin-left: -6px;
    border-radius: 8px`) sharing the exact `0px` icon / `22px` label axis and
    `--color-hover` feedback of `ToolRow` and `ToolGroup`.
  - **Collapsed Single-Line Anatomy**: `14px` `CircleAlert` (`--color-warning`
    for `429`/`529` rate-limit or overload; `--color-danger` for auth, upstream,
    context, and general failures) + concise parsed title (`--color-text`,
    `font-weight: 500`) + single-line human detail (`--color-text-muted`,
    stripping raw `[1302]` numeric codes and `[trace_id]` / `[req_...]` tokens)
    + optional compact turn duration (`· 28m 51s`, `tabular-nums`) + trailing
    `执行失败` status pill when `parsed.title` names a specific upstream/rate-limit
    cause + `13px` rotating `ChevronRight` (with step and output-token telemetry
    in the hover tooltip).
  - **Single Contextual Recovery Button (`size="xs"`, `variant="subtle"`)**:
    Rendered on the right **only** on the latest halted turn (`模型设置` for
    `401`/`403` auth/quota failures; `继续` when tools, approvals, or prose
    already ran in the turn; `重试` when zero progress ran before failure;
    omitted for context-window overflow or once retired by a newer turn), using
    `preserveDraft: true` so unsent Composer drafts are never cleared.
  - **Row-Edge Flush Neutral Raw Drawer**: Clicking the row in either active or
    historical turns expands `.activity-output` (`margin: 5px 0 12px`) flush with
    the `0px` row start, housing a neutral `.activity-well.turn-error-well` (`<pre>`
    full raw error message + `复制` / `已复制` ghost micro-button).

---

## 7. Timeline Navigation, Feed Auto-Load & Rich Markdown Composer

### 12-Turn Paginated `TurnNavigator` & Feed Upward Auto-Loading

- **`TurnNavigator` (`TURN_PAGE_SIZE = 12`)**:
  - Anchored along the left conversation gutter (`width: 28px`), rendering up to
    **12** compact horizontal turn bars (`6px` resting, `10px` hover, `12px` solid
    `--color-primary` — exact `2×` resting length — for `aria-current="location"`),
    all centered symmetrically along the rail's `x = 14px` vertical spine inside a
    constant `12px` opaque paint box.
  - When a session exceeds 12 turns (or `hasEarlierHistory` on host), renders `^`
    (`上一页轮次`) and `v` (`下一页轮次`) pagination buttons centered on the exact
    same `x = 14px` axis that page the 12-bar preview window (fetching earlier turns
    on demand with `LoaderCircle`) without jumping the user's scroll viewport until
    a bar is clicked.
  - Hovering or focusing any bar opens `.turn-navigator-preview` (`max-width:
    360px`) showing a 2-line prompt excerpt, 3-line reply excerpt, and turn status.
- **Feed-Style Upward Scroll Auto-Loading**:
  - Scrolling or wheeling upward within `max(320px, 65% viewport)` of the top
    automatically prefetches the previous page of turns (initial server window:
    12 turns) and chains loads if a page is shorter than the viewport, preserving
    scroll anchor position without rendering a permanent `"加载之前的记录"` button
    (which appears only as a manual fallback if auto-loading stalls or errors).
- **Centered `28px` Floating Status Pills**:
  - `.agent-session-opening` (`••• 正在打开`) and `.return-latest` (`回到最新`) sit
    centered in `.composer-context` with `display: inline-flex; align-items:
    center; height: 28px; padding: 0 10px; line-height: 1` and zero vertical
    baseline drift.
- **Composer Active Task Dock (`ComposerTaskDock.tsx`)**:
  - Left-aligned inside `.composer-context` (`height: var(--control-height-sm)`
    `28px`, `border-radius: var(--radius-control)` `8px` — never `999px` pills,
    paired directly above `<MessageQueue />` + `<Composer />` so pending
    `.approval-dock` / `.question-dock` cards stack above `.composer-context`),
    rendering borderless ghost `子智能体` and `后台任务` triggers (`transparent` at
    rest, `--color-hover` on hover, matching `TaskProjectPicker`) **only** while
    `running` or `paused` items exist in that category (collapsed by default;
    zero idle chrome; unconfirmed/disconnected items downgrade to `unknown` and
    do not claim live activity).
  - Each trigger preserves its category icon (`Bot` for `子智能体` and micro `>_`
    `<StatusSignal status="background" />` for `后台任务`, switching to `waiting`
    amber pause when paused) + label + tabular count (`tabular-nums`) + rotating
    `13px` chevron, staying static while the main turn is actively running and
    gently breathing only when the main turn is idle.
  - Clicking a trigger opens an anchored non-full-width `10px` elevated popover
    (`.composer-task-drawer`: `width: min(360px, 100%)`, `--color-elevated`,
    `--shadow-popover`, `32px` header + `6px`-rounded scrollable rows) floating
    `6px` above the active trigger inside `.composer-context` (clamped within
    composer bounds), showing live `1s`-ticking elapsed durations (`--font-ui` +
    `tabular-nums`), raw shell commands in `--font-code`, click-to-open subagent
    detail navigation, outside-click dismissal, `Escape` focus restoration, and
    automatic collapse as soon as active tasks finish.
- **Workspace Terminal Directory Switcher (`Workspace.tsx` + `terminalDirectoryHistory.ts`)**:
  - When a `terminal` tab is active, renders a right-aligned `28px` borderless
    `.terminal-dir-trigger` button in the workspace topbar displaying the live
    short directory name (`FolderOpen` + live `cwd` badge + rotating chevron, zero
    extra vertical height).
  - Opens an elevated `.terminal-dir-popover` (`width: min(336px, calc(100vw - 24px))`)
    with stateless repeatable jump actions for `工作区主目录` (`project.path`),
    `Agent 工作目录` (resolved via `terminal_workdir` when distinct from root), up
    to **12** per-project persisted MRU `最近目录` (`localStorage` with one-click
    `清空`), and `返回上一目录` (`cd -`), each paired with a trailing `+` action to
    spawn a new terminal tab in that directory.
  - When the active PTY has no foreground child process group, clicking a target
    sends a line-cleared POSIX-quoted `cd` (`\x05\x15cd -- '...'\r`); when
    `foreground_busy` is true, clicking automatically opens a fresh terminal tab
    in the target directory (`create_terminal` `cwd`) without polluting the
    running foreground process.
- **Unified Single-Tab Subagents Master-Detail Pane (`SubagentsPanel.tsx` + `workspaceState.ts`)**:
  - Each conversation workspace maintains at most **one** `子智能体` (`id: "subagents"`,
    `kind: "subagents"`, optional `taskId`) tab; legacy persisted per-child
    `kind: "subagent"` tabs coalesce automatically into this unified tab on load.
  - **`0` Subagents (Full-Pane Calm Empty State)**: Hides the secondary `<Subbar>`
    and right task rail so an empty session never renders a double-empty split
    view, centering `<EmptyState>` (`当前对话尚未启动子智能体`) across the pane.
  - **`>= 1` Subagents (Responsive Master-Detail + Always-Toggleable Task List)**:
    Renders a `38px` `<Subbar>` with the selected subagent's live status glyph,
    title, `role · duration` badge, tabular `i/N` position counter, and a
    `[≡ 列表]` toggle button (`aria-expanded`, usable even when `N === 1`).
    Containers `>= 560px` dock the `228px` right task rail alongside the live
    `<SubagentTranscript>`; narrower panes (`< 560px`, e.g. default `350px`
    sidebar) collapse the list into an in-pane slide-over drawer that dismisses
    on selection, scrim click, or `Escape`.

### Rich WYSIWYG Markdown Composer & Ultra-Compact `@` / `/` Menus

- **Rich Markdown Composer (`ComposerRichInput` + `composerMarkdown.ts`)**:
  - Live WYSIWYG editing inside `.composer` (`12px` double-bezel container) with
    lossless Markdown serialization:
    - **Lists**: Ordered (`1. `), unordered (`- `), and task lists (`- [ ] `);
      `Shift+Enter` splits and auto-numbers the next list item (`2. `), `Enter`
      on an empty item exits the list, and `Enter` on non-empty content submits
      the prompt.
    - **Inline Link Pills (`.composer-link-pill`)**: Markdown links `[文档](https://...)`
      render as compact atomic inline pills with a `Globe` icon + label (`🌐 文档`).
    - **Inline Command & Skill Pills (`.composer-command-pill`)**: Completed
      slash commands and skills (`/doc-coauthoring`, `/compact`, `/agents`,
      `/model`, `/effort`, `/side`) render as sky-blue atomic inline tokens
      (`14px` semantic command/skill SVG icon with `align-self: center` +
      baseline-aligned bare command/skill `name` using `overflow: clip` and an
      inset `1px` selection ring so adjacent CJK/Latin text shares an exact
      baseline without top-border clipping), reveal a `350ms`-delayed hover
      card displaying the command/skill badge, title, description, argument
      hint, and resolved skill directory when available, and serialize
      losslessly back to `/name` on submit or copy.
    - **GFM Tables & Code Blocks**: Live bordered Markdown tables (`th` in
      `--color-well`) and fenced `.composer-md-codeblock` blocks displaying their
      `data-language` label in the top-left header strip.
    - **Inline `@` Reference Chips (`.composer-inline-reference`)**: Atomic
      file/directory/image chips interleaved seamlessly with prose and Markdown
      blocks.
- **Sent User Message Lightweight Markdown (`UserMessage` + `UserMessageMarkdown`)**:
  - Plain-text prompts render directly inside `.user-message` without extra DOM wrappers; prompts containing `@` inline file/directory references, Markdown links, bare `http(s)` URLs, inline/fenced code, emphasis, lists, blockquotes, or GFM tables render via `.user-message-markdown` while preserving single-newline (`\n`) soft breaks and exact raw-text copy via `CopyButton`.
  - Inline `@` file and directory references persist their character `offset` inside the reference manifest and render in-place inside `.user-message` via `.composer-inline-reference.user-inline-reference` (matching Composer's inline reference chip, with click-to-open and right-click file actions when available), while uploaded/pasted external attachments continue rendering in `.user-message-attachments`.
  - Web links (`[label](https://...)` and bare `https://...` autolinks, including URLs adjacent to Chinese fullwidth punctuation) render as interactive `<WebLink className="user-message-link">` pills (`Globe` icon + single-line `text-overflow: ellipsis` `.user-message-link-label` matching `.composer-link-pill` + full URL tooltip and right-click `LinkMenu`).
  - Cross-conversation forwarded quotes (Main Chat -> Side Chat and Side Chat -> Main Chat) collapse out of `.user-message` into an annotation-style `<ForwardedQuoteSummary>` chip (`来自主对话` / `来自侧边对话`, or `· N 条` for multiple snippets) inside `.user-message-chips` right above the user bubble, opening the anchored `AnnotationPopover` on click while preserving full raw-text copy via `CopyButton`.
- **Ultra-Compact `28px` `@` Reference & `/` Command Menus (`.composer-menu`)**:
  - **High-Density Chrome-Free List**: `10px` elevated popover (`padding: 4px`,
    `gap: 1px`, zero horizontal row dividers, zero redundant top title bar or
    bottom keybinding footer). Every `.composer-menu-option` is locked to a single
    `28px` row (`padding: 0 8px`, `border-radius: 6px`):
    - `@` menu: `14px` file/folder icon + primary filename/dirname + muted
      relative parent directory (`small`), with a subtle right chevron on folders
      and an inline `28px` `.composer-menu-search` input at the top.
    - `/` menu: `14px` command/skill icon + bare command/skill `name` (without
      leading `/`) + muted single-line description (`small`).
  - **Keyboard Navigation Contract**:
    - `ArrowUp` / `ArrowDown`: Roving highlight across `.composer-menu-option`s.
    - `Tab`: On a directory (`@dir`), drills into `@dir/` to browse its children
      in-place; on a file or `/` command, completes the token.
    - `Enter`: Immediately selects and attaches the highlighted file, directory
      chip, or slash command.
    - `Escape`: Dismisses the menu while preserving typed text.
- **Composer Toolbar, Fixed-Size Model Popover, Independent Effort Picker & Compact Usage Card**:
  - **Bottom Toolbar Topology (`.composer-toolbar`)**: Left side holds `+`
    (`.composer-add`) + `PermissionPicker`; right side orders `UsageIndicator`
    (`[◔]`, immediately left of the Model trigger) -> `Model` trigger ->
    fixed-width `94px` `Reasoning effort` trigger (`SlidersHorizontal` +
    `auto | low | medium | high | xhigh | max` + `ChevronDown`, preventing
    horizontal layout jitter across effort switches) -> `ComposerAction`.
  - **Model Trigger & Fixed `268 × 244px` Anchored Popover (`ModelSelector`)**:
    - Closed trigger displays only the clean model display name or bracketed
      `1M` context suffix (`claude-opus`, `claude-opus[1m]`), without Provider
      prefixes.
    - Opening anchors a fixed `268 × 244px` popover `6px` directly above the
      Model trigger with hidden list scrollbars (`scrollbar-width: none`):
      in New Chat (`!session`), the top header (`🔌 <Provider> ⌄`) toggles an
      in-place searchable list of compatible Providers without resizing the
      outer box; once Turn 1 locks the session's `ProviderSelection`, the top
      header settles into a static non-interactive `.select-menu-title`.
    - Model rows preserve dual `label` + muted raw-ID alias display when
      different, reveal a side `.model-details-tooltip` (`支持的上下文：200K  1M` /
      `200K` / `未提供`), and pair with a bottom `上下文` `<Segmented>` (`200K` /
      `1M`) footer when `1M`-capable models are present.
  - **Compact Context Usage Card (`UsageIndicator`)**: Displays only context
    window utilization (`上下文` + `% 已用`, `4px` `.usage-track` when capacity is
    known, `上下文用量`) and `缓存命中率`.
  - **Scroll-Bounded Selection Toolbar & Main-Chat Default Focus**:
    `AnnotatedMessage` anchors `.annotation-selection-menu` and
    `AnnotationEditor` above short/upward selections and `8px` below the last
    visible line of downward multi-line or top-clipped selections, clamped
    strictly inside the enclosing scroll viewport; switching back to a
    conversation via the Sidebar restores default focus to the Main Chat
    composer rather than an open Side Chat pane.

### Interactive Diagram Whiteboard (`DiagramWhiteboard`, `asciiDiagram`, `mermaidDiagram`)

- **Dual-Engine Diagram Recognition in `MessageContent`**:
  - **2D Box-Drawing Architecture Diagrams (`ascii`)**: Automatically detects
    closed Unicode/ASCII 2D boxes and multi-line connector-arrow topologies in
    unlabeled/`text`/`ascii` code blocks (while leaving directory `tree` outputs,
    Markdown pipe tables, and typed source code as plain `<CodeBlock>`), mapping
    East Asian wide code points to 2 columns and normalizing CJK width-drifted
    right borders into rounded vector cards, double-line buses, arrowheads, and
    `[Node]` chips.
  - **Lazy Theme-Synced `mermaid` Diagrams**: Splits `mermaid` into an on-demand
    async chunk, enforces `securityLevel: "strict"` + pure SVG `<text>`
    (`htmlLabels: false`) + DOM SVG sanitization, and re-renders live on
    `continue:appearance` theme switches.
- **Shadow-Isolated Dot-Grid Canvas & Fullscreen Lightbox**:
  - Mounts rendered SVGs inside an open `ShadowRoot` while keeping `<pre hidden>`
    in the light DOM so CSS `<style>` rules stay isolated and `annotations.ts`
    character-offset prose ranges remain 100% invariant across board/source
    toggles, zooming, panning, and async Mermaid streaming.
  - Supports pointer drag-to-pan, cursor-anchored `Cmd/Ctrl + Wheel` (or trackpad
    pinch) zoom, floating zoom, fit-to-view, and fullscreen HUD controls, and a
    focus-trapped fullscreen `<Modal>` preview.
