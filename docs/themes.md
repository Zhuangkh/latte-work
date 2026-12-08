# Theme Import and Copy

The sole entry point is the **Import / Copy Theme** (`导入 / 复制主题`) actions placed directly to the left of the theme preset selector in **Settings → Appearance** (`设置 → 外观`).

- **Copy Theme**: Copies the complete appearance configuration to the system clipboard. Paste it into a plain-text editor and save as a UTF-8 `.json` file to share or back up.
- **Import**: Selects a `.json` file, validates all fields, and applies and saves the configuration atomically. Canceling selection modifies nothing; file-read errors, invalid schemas, or payloads exceeding `32 KiB` never overwrite the existing theme.
- Both import and copy carry **both Light and Dark theme configurations plus the active theme mode**, regardless of which polarity is currently being edited. Theme files contain appearance data only — never projects, chats, Agent permissions, or credentials.

Ready-to-import reference preset: [Default Light & Dark Theme](themes/latte-default.json).

## JSON Schema

All fields below are required. JSON comments are not permitted, and field names are case-sensitive.

| Top-Level Field | Description |
| --- | --- |
| `version` | Number `1` (schema version) |
| `mode` | `"system"` (follow OS), `"light"` (fixed light), or `"dark"` (fixed dark) |
| `light` | Light-mode `ThemeConfig` object |
| `dark` | Dark-mode `ThemeConfig` object |

`light` and `dark` share the exact same fields:

| Field | Meaning & Allowed Values |
| --- | --- |
| `accent` | 6-digit hex accent color, e.g. `"#6EA1F7"` |
| `background` | 6-digit hex canvas background, e.g. `"#121316"` |
| `foreground` | 6-digit hex primary text color, e.g. `"#F3F4F6"` |
| `contrast` | Surface hierarchy contrast, number `0` to `100` |
| `translucentSidebar` | In-app translucent sidebar tinting, boolean `true` or `false` |
| `uiFont` | UI font family: `"system"`, `"sans"`, `"serif"`, or `"mono"` |
| `contentFont` | Markdown prose font: any of the four above, or `"inherit"` (follow `uiFont`) |
| `codeFont` | Monospace font: `"system"`, `"menlo"`, or `"consolas"` |
| `uiWeight` | UI font weight: string `"400"`, `"500"`, or `"600"` |
| `contentWeight` | Prose font weight: `"400"`, `"500"`, or `"600"` |
| `codeWeight` | Code font weight: `"400"`, `"500"`, or `"600"` |

Arbitrary CSS, font file paths, and scripts are unsupported. Unknown fields are ignored without executing anything. Preset names are not stored in the JSON file; the UI recognizes matching preset colors automatically and labels any modified palette as **Custom** (`自定义`).
