import {
  readStorageItem,
  removeLegacyStorageItem,
  writeStorageItem,
} from "./storageMigration";

export type ThemeMode = "system" | "light" | "dark";
export type ThemeKind = "light" | "dark";
export type FontChoice = "system" | "sans" | "serif" | "mono";
export type FontWeight = "400" | "500" | "600";
export interface ThemeConfig {
  accent: string;
  background: string;
  foreground: string;
  contrast: number;
  translucentSidebar: boolean;
  uiFont: FontChoice;
  contentFont: FontChoice | "inherit";
  codeFont: "system" | "menlo" | "consolas";
  uiWeight: FontWeight;
  contentWeight: FontWeight;
  codeWeight: FontWeight;
}
export interface Appearance {
  version: 1;
  mode: ThemeMode;
  light: ThemeConfig;
  dark: ThemeConfig;
}
export type AnsiPalette = readonly [
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
];

interface PresetPalette {
  accent: string;
  background: string;
  foreground: string;
  shell: string;
  sidebar: string;
  surface: string;
  card: string;
  controlBg: string;
  elevated: string;
  input: string;
  composer: string;
  borderSubtle: string;
  border: string;
  borderStrong: string;
  focusRing: string;
  textStrong: string;
  textSecondary: string;
  textMuted: string;
  textFaint: string;
  codeKeyword: string;
  codeString: string;
  codeNumber: string;
  codeType: string;
  codeInlineBg: string;
  codeInlineFg: string;
  codeInlineBorder: string;
  success: string;
  warning: string;
  danger: string;
  unread: string;
  ansi: AnsiPalette;
}

export const APPEARANCE_KEY = "continue.appearance.v1";
export const APPEARANCE_MIGRATED_KEY = "continue.appearance.migrated-v3";
const LEGACY_MIGRATED_V1_KEY = "continue.appearance.migrated-v1";
const LEGACY_MIGRATED_V2_KEY = "continue.appearance.migrated-v2";
const INTERIM_EDITORIAL_SERIF_KEY = "continue.appearance.editorial-v2";
export const APPEARANCE_EVENT = "continue:appearance";
export const MAX_THEME_BYTES = 32 * 1024;

export const fonts = {
  system:
    '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Inter Variable", "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei UI", sans-serif',
  sans: '"Inter Variable", -apple-system, BlinkMacSystemFont, Arial, "PingFang SC", "Hiragino Sans GB", sans-serif',
  serif:
    '"Newsreader Variable", "New York", Georgia, "Songti SC", "STSong", "Noto Serif CJK SC", serif',
  mono: 'ui-monospace, "SF Mono", "SFMono-Regular", "JetBrains Mono Variable", Menlo, Consolas, "PingFang SC", "Hiragino Sans GB", monospace',
};
export const codeFonts = {
  system: fonts.mono,
  menlo: 'Menlo, Monaco, "PingFang SC", "Courier New", monospace',
  consolas: 'Consolas, "PingFang SC", "Courier New", monospace',
};

const PRESET_PALETTES: Record<ThemeKind, Record<string, PresetPalette>> = {
  dark: {
    Continue: {
      accent: "#6EA1F7",
      background: "#121316",
      foreground: "#F3F4F6",
      shell: "#0C0D0F",
      sidebar: "#0D0E10",
      surface: "#181A1E",
      card: "#18191D",
      controlBg: "#0F1013",
      elevated: "#1E2026",
      input: "#0E0F12",
      composer: "#191B20",
      borderSubtle: "#1E2026",
      border: "#282B33",
      borderStrong: "#343843",
      focusRing: "#4E5363",
      textStrong: "#FFFFFF",
      textSecondary: "#C9CBD2",
      textMuted: "#9397A1",
      textFaint: "#616570",
      codeKeyword: "#C792EA",
      codeString: "#A5D6A7",
      codeNumber: "#7FDBCA",
      codeType: "#FFCB6B",
      codeInlineBg: "#202228",
      codeInlineFg: "#E6EAF2",
      codeInlineBorder: "#2D3039",
      success: "#4ADE80",
      warning: "#FBBF24",
      danger: "#F87171",
      unread: "#60A5FA",
      ansi: [
        "#8D94A2",
        "#F87171",
        "#4ADE80",
        "#FBBF24",
        "#6EA1F7",
        "#C792EA",
        "#5EEAD4",
        "#D6DAE2",
        "#A3AAB8",
        "#FCA5A5",
        "#86EFAC",
        "#FDE047",
        "#93C5FD",
        "#E0B8FF",
        "#99F6E4",
        "#F3F4F6",
      ],
    },
    Material: {
      accent: "#82AAFF",
      background: "#263238",
      foreground: "#EEFFFF",
      shell: "#1B2428",
      sidebar: "#1E272C",
      surface: "#2A373E",
      card: "#29363D",
      controlBg: "#1E272C",
      elevated: "#2D3B42",
      input: "#1E272C",
      composer: "#2A373E",
      borderSubtle: "#303E46",
      border: "#3A4B54",
      borderStrong: "#465A65",
      focusRing: "#607885",
      textStrong: "#FFFFFF",
      textSecondary: "#B2CCD6",
      textMuted: "#93AEB8",
      textFaint: "#6A838D",
      codeKeyword: "#C792EA",
      codeString: "#C3E88D",
      codeNumber: "#F78C6C",
      codeType: "#FFCB6B",
      codeInlineBg: "#1E272C",
      codeInlineFg: "#82AAFF",
      codeInlineBorder: "#314048",
      success: "#C3E88D",
      warning: "#FFCB6B",
      danger: "#F07178",
      unread: "#82AAFF",
      ansi: [
        "#8F9BA0",
        "#F07178",
        "#C3E88D",
        "#FFCB6B",
        "#82AAFF",
        "#C792EA",
        "#89DDFF",
        "#EEFFFF",
        "#A5B3B9",
        "#FF8B92",
        "#D5F2A8",
        "#FFE082",
        "#A3C2FF",
        "#DDB4F6",
        "#A8E6FF",
        "#FFFFFF",
      ],
    },
    GitHub: {
      accent: "#2F81F7",
      background: "#0D1117",
      foreground: "#E6EDF3",
      shell: "#010409",
      sidebar: "#010409",
      surface: "#161B22",
      card: "#161B22",
      controlBg: "#0D1117",
      elevated: "#1C2128",
      input: "#0D1117",
      composer: "#161B22",
      borderSubtle: "#21262D",
      border: "#30363D",
      borderStrong: "#3D444D",
      focusRing: "#566171",
      textStrong: "#FFFFFF",
      textSecondary: "#C9D1D9",
      textMuted: "#8B949E",
      textFaint: "#6E7681",
      codeKeyword: "#FF7B72",
      codeString: "#A5D6FF",
      codeNumber: "#79C0FF",
      codeType: "#FFA657",
      codeInlineBg: "#1C232D",
      codeInlineFg: "#A5D6FF",
      codeInlineBorder: "#2B3340",
      success: "#3FB950",
      warning: "#D29922",
      danger: "#F85149",
      unread: "#58A6FF",
      ansi: [
        "#8B949E",
        "#FF7B72",
        "#3FB950",
        "#D29922",
        "#58A6FF",
        "#BC8CFF",
        "#39C5CF",
        "#B1BAC4",
        "#9EA7B3",
        "#FFA198",
        "#56D364",
        "#E3B341",
        "#79C0FF",
        "#D2A8FF",
        "#56D4DD",
        "#FFFFFF",
      ],
    },
    One: {
      accent: "#528BFF",
      background: "#282C34",
      foreground: "#ABB2BF",
      shell: "#1E2227",
      sidebar: "#21252B",
      surface: "#2C313A",
      card: "#2C313A",
      controlBg: "#21252B",
      elevated: "#313640",
      input: "#1E2227",
      composer: "#2C313A",
      borderSubtle: "#323742",
      border: "#3C424F",
      borderStrong: "#495060",
      focusRing: "#636C80",
      textStrong: "#D7DAE0",
      textSecondary: "#9DA5B4",
      textMuted: "#8E96A6",
      textFaint: "#6D7482",
      codeKeyword: "#C678DD",
      codeString: "#98C379",
      codeNumber: "#D19A66",
      codeType: "#E5C07B",
      codeInlineBg: "#21252B",
      codeInlineFg: "#61AFEF",
      codeInlineBorder: "#353B45",
      success: "#98C379",
      warning: "#E5C07B",
      danger: "#E06C75",
      unread: "#61AFEF",
      ansi: [
        "#949BA8",
        "#E06C75",
        "#98C379",
        "#E5C07B",
        "#61AFEF",
        "#C678DD",
        "#56B6C2",
        "#ABB2BF",
        "#A7AEBC",
        "#BE5046",
        "#B1D694",
        "#F0D196",
        "#7EC0F6",
        "#D694EA",
        "#72C8D3",
        "#E6EAF2",
      ],
    },
    "Tokyo Night": {
      accent: "#7AA2F7",
      background: "#1A1B26",
      foreground: "#C0CAF5",
      shell: "#15161E",
      sidebar: "#16161E",
      surface: "#222436",
      card: "#1F2335",
      controlBg: "#16161E",
      elevated: "#24283B",
      input: "#16161E",
      composer: "#202334",
      borderSubtle: "#252737",
      border: "#31354B",
      borderStrong: "#3E4460",
      focusRing: "#596187",
      textStrong: "#E4E9FF",
      textSecondary: "#A9B1D6",
      textMuted: "#8C95BE",
      textFaint: "#606789",
      codeKeyword: "#BB9AF7",
      codeString: "#9ECE6A",
      codeNumber: "#FF9E64",
      codeType: "#2AC3DE",
      codeInlineBg: "#24283B",
      codeInlineFg: "#7DCFFF",
      codeInlineBorder: "#323852",
      success: "#9ECE6A",
      warning: "#E0AF68",
      danger: "#F7768E",
      unread: "#7AA2F7",
      ansi: [
        "#8B93B8",
        "#F7768E",
        "#9ECE6A",
        "#E0AF68",
        "#7AA2F7",
        "#BB9AF7",
        "#7DCFFF",
        "#A9B1D6",
        "#9DA5CB",
        "#FF899D",
        "#B9F27C",
        "#FF9E64",
        "#8DB0FF",
        "#C7A9FF",
        "#A4DAFF",
        "#C0CAF5",
      ],
    },
    Catppuccin: {
      accent: "#CBA6F7",
      background: "#1E1E2E",
      foreground: "#CDD6F4",
      shell: "#11111B",
      sidebar: "#181825",
      surface: "#27283D",
      card: "#242538",
      controlBg: "#181825",
      elevated: "#2E3047",
      input: "#181825",
      composer: "#25263A",
      borderSubtle: "#2B2C40",
      border: "#383A52",
      borderStrong: "#474A66",
      focusRing: "#64688C",
      textStrong: "#EAEEFF",
      textSecondary: "#BAC2DE",
      textMuted: "#A6ADC8",
      textFaint: "#6C7086",
      codeKeyword: "#CBA6F7",
      codeString: "#A6E3A1",
      codeNumber: "#FAB387",
      codeType: "#F9E2AF",
      codeInlineBg: "#2A2B3F",
      codeInlineFg: "#F5C2E7",
      codeInlineBorder: "#3A3C54",
      success: "#A6E3A1",
      warning: "#F9E2AF",
      danger: "#F38BA8",
      unread: "#89B4FA",
      ansi: [
        "#9399B2",
        "#F38BA8",
        "#A6E3A1",
        "#F9E2AF",
        "#89B4FA",
        "#F5C2E7",
        "#94E2D5",
        "#BAC2DE",
        "#A6ADC8",
        "#F38BA8",
        "#A6E3A1",
        "#F9E2AF",
        "#89B4FA",
        "#CBA6F7",
        "#89DCEB",
        "#CDD6F4",
      ],
    },
    Nord: {
      accent: "#88C0D0",
      background: "#2E3440",
      foreground: "#ECEFF4",
      shell: "#242933",
      sidebar: "#272C36",
      surface: "#373E4C",
      card: "#353C4A",
      controlBg: "#272C36",
      elevated: "#3B4252",
      input: "#252A34",
      composer: "#353C4A",
      borderSubtle: "#383F4E",
      border: "#434C5E",
      borderStrong: "#505B70",
      focusRing: "#6B7891",
      textStrong: "#FFFFFF",
      textSecondary: "#D8DEE9",
      textMuted: "#A9B4C7",
      textFaint: "#788397",
      codeKeyword: "#81A1C1",
      codeString: "#A3BE8C",
      codeNumber: "#B48EAD",
      codeType: "#8FBCBB",
      codeInlineBg: "#3B4252",
      codeInlineFg: "#88C0D0",
      codeInlineBorder: "#485266",
      success: "#A3BE8C",
      warning: "#EBCB8B",
      danger: "#BF616A",
      unread: "#81A1C1",
      ansi: [
        "#9AA5B8",
        "#BF616A",
        "#A3BE8C",
        "#EBCB8B",
        "#81A1C1",
        "#B48EAD",
        "#88C0D0",
        "#E5E9F0",
        "#B0BACB",
        "#D57780",
        "#B5CEA0",
        "#F0D69F",
        "#96B4D2",
        "#C6A3C0",
        "#8FBCBB",
        "#ECEFF4",
      ],
    },
    "Rosé Pine": {
      accent: "#EBBCBA",
      background: "#191724",
      foreground: "#E0DEF4",
      shell: "#13111C",
      sidebar: "#1F1D2E",
      surface: "#211F31",
      card: "#1F1D2E",
      controlBg: "#15131F",
      elevated: "#26233A",
      input: "#14121D",
      composer: "#201E2F",
      borderSubtle: "#252235",
      border: "#322E47",
      borderStrong: "#413C5B",
      focusRing: "#5E5880",
      textStrong: "#F5F4FF",
      textSecondary: "#C4C1DE",
      textMuted: "#908CAA",
      textFaint: "#6E6A86",
      codeKeyword: "#C4A7E7",
      codeString: "#F6C177",
      codeNumber: "#EBBCBA",
      codeType: "#9CCFD8",
      codeInlineBg: "#26233A",
      codeInlineFg: "#9CCFD8",
      codeInlineBorder: "#363252",
      success: "#9CCFD8",
      warning: "#F6C177",
      danger: "#EB6F92",
      unread: "#C4A7E7",
      ansi: [
        "#908CAA",
        "#EB6F92",
        "#9CCFD8",
        "#F6C177",
        "#74A8C2",
        "#C4A7E7",
        "#EBBCBA",
        "#E0DEF4",
        "#A6A2C0",
        "#F289A7",
        "#B1DCE3",
        "#F9CE8F",
        "#8CBBD2",
        "#D3BBEF",
        "#F2CECC",
        "#F5F4FF",
      ],
    },
    Ayu: {
      accent: "#E6B450",
      background: "#0F1419",
      foreground: "#BFBDB6",
      shell: "#0A0D12",
      sidebar: "#0B0E14",
      surface: "#151A21",
      card: "#141920",
      controlBg: "#0B0E14",
      elevated: "#1A2029",
      input: "#0B0E14",
      composer: "#151B23",
      borderSubtle: "#1B2129",
      border: "#262E39",
      borderStrong: "#343E4C",
      focusRing: "#505D6F",
      textStrong: "#E6E4DC",
      textSecondary: "#A9A8A1",
      textMuted: "#8A9099",
      textFaint: "#5C636E",
      codeKeyword: "#FF8F40",
      codeString: "#AAD94C",
      codeNumber: "#D2A6FF",
      codeType: "#59C2FF",
      codeInlineBg: "#171D26",
      codeInlineFg: "#FFB454",
      codeInlineBorder: "#262F3D",
      success: "#7FD962",
      warning: "#E6B450",
      danger: "#F07178",
      unread: "#59C2FF",
      ansi: [
        "#868D96",
        "#F07178",
        "#AAD94C",
        "#FFB454",
        "#59C2FF",
        "#D2A6FF",
        "#95E6CB",
        "#BFBDB6",
        "#9BA2AB",
        "#F28779",
        "#BFE673",
        "#FFD173",
        "#73D0FF",
        "#DFBFFF",
        "#B8F2DE",
        "#E6E4DC",
      ],
    },
    Solarized: {
      accent: "#268BD2",
      background: "#002B36",
      foreground: "#93A1A1",
      shell: "#00232C",
      sidebar: "#04313D",
      surface: "#073642",
      card: "#063440",
      controlBg: "#00242E",
      elevated: "#093946",
      input: "#00232C",
      composer: "#073642",
      borderSubtle: "#093743",
      border: "#144451",
      borderStrong: "#215361",
      focusRing: "#3E7382",
      textStrong: "#EEE8D5",
      textSecondary: "#8EA0A0",
      textMuted: "#8A9B9C",
      textFaint: "#5E747B",
      codeKeyword: "#859900",
      codeString: "#2AA198",
      codeNumber: "#D33682",
      codeType: "#B58900",
      codeInlineBg: "#073642",
      codeInlineFg: "#36B5AC",
      codeInlineBorder: "#144754",
      success: "#859900",
      warning: "#B58900",
      danger: "#DC322F",
      unread: "#268BD2",
      ansi: [
        "#8D9E9F",
        "#F26D68",
        "#9DB318",
        "#C99B16",
        "#4DA3E3",
        "#EE6CA5",
        "#2EB0A6",
        "#EEE8D5",
        "#899A9C",
        "#F07643",
        "#93A3A4",
        "#9AA9AA",
        "#A3B1B2",
        "#9498E0",
        "#AEBABA",
        "#FDF6E3",
      ],
    },
    Everforest: {
      accent: "#A7C080",
      background: "#2D353B",
      foreground: "#D3C6AA",
      shell: "#232A2E",
      sidebar: "#232A2E",
      surface: "#343F44",
      card: "#333D43",
      controlBg: "#252C30",
      elevated: "#39444A",
      input: "#232A2E",
      composer: "#343F44",
      borderSubtle: "#374147",
      border: "#424E55",
      borderStrong: "#505E66",
      focusRing: "#6D7E87",
      textStrong: "#EAE0C8",
      textSecondary: "#C5BA9F",
      textMuted: "#A5AD9F",
      textFaint: "#7A8478",
      codeKeyword: "#E67E80",
      codeString: "#A7C080",
      codeNumber: "#D699B6",
      codeType: "#DBBC7F",
      codeInlineBg: "#343F44",
      codeInlineFg: "#83C092",
      codeInlineBorder: "#435057",
      success: "#A7C080",
      warning: "#DBBC7F",
      danger: "#E67E80",
      unread: "#7FBBB3",
      ansi: [
        "#9DA9A0",
        "#E67E80",
        "#A7C080",
        "#DBBC7F",
        "#7FBBB3",
        "#D699B6",
        "#83C092",
        "#D3C6AA",
        "#B0BBA9",
        "#EE9496",
        "#B8CE95",
        "#E5CA94",
        "#94C9C2",
        "#E0ACC4",
        "#97CCA4",
        "#EAE0C8",
      ],
    },
    Gruvbox: {
      accent: "#FABD2F",
      background: "#282828",
      foreground: "#EBDBB2",
      shell: "#1D2021",
      sidebar: "#1D2021",
      surface: "#32302F",
      card: "#32302F",
      controlBg: "#1F2020",
      elevated: "#3A3735",
      input: "#1D2021",
      composer: "#32302F",
      borderSubtle: "#343230",
      border: "#423E3B",
      borderStrong: "#524C48",
      focusRing: "#736A63",
      textStrong: "#FBF1C7",
      textSecondary: "#D5C4A1",
      textMuted: "#BDAE93",
      textFaint: "#7C6F64",
      codeKeyword: "#FB4934",
      codeString: "#B8BB26",
      codeNumber: "#D3869B",
      codeType: "#FABD2F",
      codeInlineBg: "#363331",
      codeInlineFg: "#8EC07C",
      codeInlineBorder: "#4A4440",
      success: "#B8BB26",
      warning: "#FABD2F",
      danger: "#FB4934",
      unread: "#83A598",
      ansi: [
        "#928374",
        "#FB4934",
        "#B8BB26",
        "#FABD2F",
        "#83A598",
        "#D3869B",
        "#8EC07C",
        "#D5C4A1",
        "#A89984",
        "#FE6C5A",
        "#C9CC42",
        "#FCCB55",
        "#99B7AC",
        "#DF9FB0",
        "#A3CE93",
        "#FBF1C7",
      ],
    },
  },
  light: {
    Continue: {
      accent: "#2563EB",
      background: "#FFFFFF",
      foreground: "#15171A",
      shell: "#F3F4F7",
      sidebar: "#F5F6F8",
      surface: "#F4F5F8",
      card: "#FFFFFF",
      controlBg: "#F3F5F8",
      elevated: "#FFFFFF",
      input: "#F4F6F9",
      composer: "#FFFFFF",
      borderSubtle: "#ECEEF2",
      border: "#DFE2EA",
      borderStrong: "#CCCED8",
      focusRing: "#9BA0AE",
      textStrong: "#090A0C",
      textSecondary: "#3D4148",
      textMuted: "#646A75",
      textFaint: "#8E94A0",
      codeKeyword: "#7C3AED",
      codeString: "#15803D",
      codeNumber: "#0F766E",
      codeType: "#B45309",
      codeInlineBg: "#F2F4F7",
      codeInlineFg: "#1F242D",
      codeInlineBorder: "#E2E6EE",
      success: "#177A3E",
      warning: "#945800",
      danger: "#C02E2E",
      unread: "#2563EB",
      ansi: [
        "#1E293B",
        "#C81E1E",
        "#15803D",
        "#92400E",
        "#1D4ED8",
        "#7E22CE",
        "#0F766E",
        "#475569",
        "#4B5563",
        "#DC2626",
        "#16A34A",
        "#B45309",
        "#2563EB",
        "#9333EA",
        "#0D9488",
        "#64748B",
      ],
    },
    Material: {
      accent: "#2962FF",
      background: "#FAFAFA",
      foreground: "#546E7A",
      shell: "#EEF1F4",
      sidebar: "#F0F2F5",
      surface: "#EFF2F5",
      card: "#FFFFFF",
      controlBg: "#F1F3F6",
      elevated: "#FFFFFF",
      input: "#F0F2F5",
      composer: "#FFFFFF",
      borderSubtle: "#EAECEF",
      border: "#DCE1E6",
      borderStrong: "#C7CFD7",
      focusRing: "#99A6B2",
      textStrong: "#263238",
      textSecondary: "#58727E",
      textMuted: "#5E7885",
      textFaint: "#7E949E",
      codeKeyword: "#7C4DFF",
      codeString: "#558B2F",
      codeNumber: "#D84315",
      codeType: "#B26A00",
      codeInlineBg: "#EDF2F6",
      codeInlineFg: "#2C5E9E",
      codeInlineBorder: "#D7E1EA",
      success: "#2E7D32",
      warning: "#B26A00",
      danger: "#D32F2F",
      unread: "#2962FF",
      ansi: [
        "#263238",
        "#C62828",
        "#2E7D32",
        "#8F5700",
        "#2856B8",
        "#6A1B9A",
        "#006978",
        "#546E7A",
        "#455A64",
        "#D32F2F",
        "#388E3C",
        "#9E6000",
        "#3367D6",
        "#7B1FA2",
        "#007687",
        "#607D8B",
      ],
    },
    GitHub: {
      accent: "#0969DA",
      background: "#FFFFFF",
      foreground: "#1F2328",
      shell: "#F3F5F8",
      sidebar: "#F6F8FA",
      surface: "#F6F8FA",
      card: "#FFFFFF",
      controlBg: "#F6F8FA",
      elevated: "#FFFFFF",
      input: "#F6F8FA",
      composer: "#FFFFFF",
      borderSubtle: "#EAEEF2",
      border: "#D0D7DE",
      borderStrong: "#AFB8C1",
      focusRing: "#8C959F",
      textStrong: "#0D1117",
      textSecondary: "#424A53",
      textMuted: "#59636E",
      textFaint: "#8C959F",
      codeKeyword: "#CF222E",
      codeString: "#0A3069",
      codeNumber: "#0550AE",
      codeType: "#953800",
      codeInlineBg: "#EFF2F5",
      codeInlineFg: "#0550AE",
      codeInlineBorder: "#DCE2E8",
      success: "#1A7F37",
      warning: "#9A6700",
      danger: "#CF222E",
      unread: "#0969DA",
      ansi: [
        "#24292F",
        "#CF222E",
        "#116329",
        "#7D4E00",
        "#0550AE",
        "#8250DF",
        "#1B7C83",
        "#57606A",
        "#424A53",
        "#A40E26",
        "#1A7F37",
        "#825600",
        "#0969DA",
        "#6639BA",
        "#13737A",
        "#656D76",
      ],
    },
    One: {
      accent: "#526FFF",
      background: "#FAFAFA",
      foreground: "#383A42",
      shell: "#E8E8EA",
      sidebar: "#EAEAEB",
      surface: "#F0F0F1",
      card: "#FFFFFF",
      controlBg: "#F0F0F2",
      elevated: "#FFFFFF",
      input: "#EFEFF1",
      composer: "#FFFFFF",
      borderSubtle: "#E9E9EC",
      border: "#DCDCE0",
      borderStrong: "#C8C8CE",
      focusRing: "#9A9BA3",
      textStrong: "#181A1F",
      textSecondary: "#4A4D57",
      textMuted: "#60636E",
      textFaint: "#8E919B",
      codeKeyword: "#A626A4",
      codeString: "#50A14F",
      codeNumber: "#986801",
      codeType: "#C18401",
      codeInlineBg: "#EFEFF2",
      codeInlineFg: "#3456D1",
      codeInlineBorder: "#DFDFE5",
      success: "#2E8540",
      warning: "#986801",
      danger: "#D13831",
      unread: "#4078F2",
      ansi: [
        "#23252C",
        "#C93831",
        "#2E7D32",
        "#8A5D00",
        "#2E5CE6",
        "#942092",
        "#01749B",
        "#565965",
        "#383A42",
        "#D84339",
        "#388E3C",
        "#986801",
        "#3A68F0",
        "#A626A4",
        "#017AA3",
        "#636773",
      ],
    },
    "Tokyo Night": {
      accent: "#2E7DE9",
      background: "#E1E2E7",
      foreground: "#343B58",
      shell: "#D5D7DF",
      sidebar: "#D8DAE1",
      surface: "#D7D9E0",
      card: "#ECEEF3",
      controlBg: "#D9DBE3",
      elevated: "#F2F3F7",
      input: "#D7D9E0",
      composer: "#ECEEF3",
      borderSubtle: "#D2D4DC",
      border: "#C3C6D1",
      borderStrong: "#AFB3C2",
      focusRing: "#858B9E",
      textStrong: "#1A1E30",
      textSecondary: "#40486A",
      textMuted: "#515878",
      textFaint: "#787E9C",
      codeKeyword: "#7847BD",
      codeString: "#385F0D",
      codeNumber: "#965027",
      codeType: "#007197",
      codeInlineBg: "#D5D7E0",
      codeInlineFg: "#1B57B5",
      codeInlineBorder: "#C5C8D4",
      success: "#385F0D",
      warning: "#8F5E15",
      danger: "#C6264E",
      unread: "#2E7DE9",
      ansi: [
        "#1D2233",
        "#B81D47",
        "#385F0D",
        "#7A5110",
        "#1E5CC4",
        "#693AA8",
        "#006182",
        "#474F6E",
        "#343B58",
        "#C8234F",
        "#426E12",
        "#855813",
        "#2463CE",
        "#7847BD",
        "#006A8E",
        "#505776",
      ],
    },
    Catppuccin: {
      accent: "#8839EF",
      background: "#EFF1F5",
      foreground: "#4C4F69",
      shell: "#E4E7EE",
      sidebar: "#E6E9EF",
      surface: "#E4E7EE",
      card: "#FFFFFF",
      controlBg: "#E6E9EF",
      elevated: "#FFFFFF",
      input: "#E6E9EF",
      composer: "#FFFFFF",
      borderSubtle: "#E0E3EB",
      border: "#D0D4DF",
      borderStrong: "#BCC1D0",
      focusRing: "#9197AA",
      textStrong: "#292C3C",
      textSecondary: "#5C5F77",
      textMuted: "#64677F",
      textFaint: "#8C8FA1",
      codeKeyword: "#8839EF",
      codeString: "#2D8620",
      codeNumber: "#C75109",
      codeType: "#9C6314",
      codeInlineBg: "#E4E8F0",
      codeInlineFg: "#1E66F5",
      codeInlineBorder: "#D2D7E3",
      success: "#2D8620",
      warning: "#9C6314",
      danger: "#D20F39",
      unread: "#1E66F5",
      ansi: [
        "#2E3042",
        "#D20F39",
        "#2D7A1F",
        "#8A580F",
        "#1E66F5",
        "#8839EF",
        "#12737A",
        "#545773",
        "#4C4F69",
        "#C40E35",
        "#348524",
        "#965F12",
        "#1A5CE0",
        "#7A31DA",
        "#157B82",
        "#5C5F77",
      ],
    },
    Nord: {
      accent: "#5E81AC",
      background: "#ECEFF4",
      foreground: "#2E3440",
      shell: "#E1E6EE",
      sidebar: "#E5E9F0",
      surface: "#E3E8F0",
      card: "#F8FAFC",
      controlBg: "#E4E8F0",
      elevated: "#FFFFFF",
      input: "#E4E8F0",
      composer: "#F8FAFC",
      borderSubtle: "#DDE2EC",
      border: "#CED5E3",
      borderStrong: "#B9C3D6",
      focusRing: "#8D9AB3",
      textStrong: "#1B1F27",
      textSecondary: "#3B4252",
      textMuted: "#4C566A",
      textFaint: "#7E889E",
      codeKeyword: "#5E81AC",
      codeString: "#4E6E3A",
      codeNumber: "#84587C",
      codeType: "#366E6D",
      codeInlineBg: "#E2E7F0",
      codeInlineFg: "#3D608C",
      codeInlineBorder: "#CFD7E6",
      success: "#4E6E3A",
      warning: "#8C6218",
      danger: "#AD3E48",
      unread: "#5E81AC",
      ansi: [
        "#2E3440",
        "#AD3E48",
        "#4A6B36",
        "#825B14",
        "#436794",
        "#82567A",
        "#346C7A",
        "#4C566A",
        "#3B4252",
        "#B8444F",
        "#52753D",
        "#8C6218",
        "#4D72A1",
        "#8E5F86",
        "#3B7685",
        "#556076",
      ],
    },
    "Rosé Pine": {
      accent: "#D7827E",
      background: "#FAF4ED",
      foreground: "#575279",
      shell: "#EFE7DF",
      sidebar: "#F2E9E1",
      surface: "#F2E9E1",
      card: "#FFFAF3",
      controlBg: "#F3ECE4",
      elevated: "#FFFAF3",
      input: "#F2E9E1",
      composer: "#FFFAF3",
      borderSubtle: "#ECE4DC",
      border: "#DED4CA",
      borderStrong: "#CABDB2",
      focusRing: "#9E9187",
      textStrong: "#353150",
      textSecondary: "#5E597E",
      textMuted: "#676286",
      textFaint: "#9893A5",
      codeKeyword: "#286983",
      codeString: "#B36B12",
      codeNumber: "#907AA9",
      codeType: "#3B7A85",
      codeInlineBg: "#F2E9E1",
      codeInlineFg: "#286983",
      codeInlineBorder: "#E2D7CE",
      success: "#3B7A85",
      warning: "#B36B12",
      danger: "#B4637A",
      unread: "#286983",
      ansi: [
        "#353150",
        "#A84662",
        "#2D6E7A",
        "#94580B",
        "#286983",
        "#785F94",
        "#A35350",
        "#575279",
        "#474366",
        "#B44D6A",
        "#357884",
        "#A1610E",
        "#2E738F",
        "#8369A0",
        "#AF5B58",
        "#635E82",
      ],
    },
    Ayu: {
      accent: "#FF9940",
      background: "#FCFCFC",
      foreground: "#5C6166",
      shell: "#F1F2F4",
      sidebar: "#F3F4F5",
      surface: "#F3F4F5",
      card: "#FFFFFF",
      controlBg: "#F3F4F6",
      elevated: "#FFFFFF",
      input: "#F3F4F5",
      composer: "#FFFFFF",
      borderSubtle: "#ECEDEF",
      border: "#DFE1E5",
      borderStrong: "#CACED4",
      focusRing: "#9BA1AA",
      textStrong: "#272B2F",
      textSecondary: "#60666C",
      textMuted: "#666C73",
      textFaint: "#8A9199",
      codeKeyword: "#C75C0A",
      codeString: "#577A00",
      codeNumber: "#7E52A8",
      codeType: "#1B76B8",
      codeInlineBg: "#F2F4F7",
      codeInlineFg: "#1B76B8",
      codeInlineBorder: "#E1E5EB",
      success: "#478523",
      warning: "#A35F00",
      danger: "#D13B3B",
      unread: "#1B76B8",
      ansi: [
        "#272B2F",
        "#C93636",
        "#467D22",
        "#945700",
        "#196DAB",
        "#7B4FA6",
        "#1F7A68",
        "#5C6166",
        "#43484D",
        "#D64040",
        "#4F8A28",
        "#A16000",
        "#2078B8",
        "#8759B3",
        "#248572",
        "#656A70",
      ],
    },
    Solarized: {
      accent: "#268BD2",
      background: "#FDF6E3",
      foreground: "#586E75",
      shell: "#EFE8D5",
      sidebar: "#F2EBD9",
      surface: "#F2EBD9",
      card: "#FFFBF0",
      controlBg: "#F3ECD9",
      elevated: "#FFFBF0",
      input: "#F2EBD9",
      composer: "#FFFBF0",
      borderSubtle: "#EEE7D3",
      border: "#DFD7C1",
      borderStrong: "#CBC2AA",
      focusRing: "#9F9680",
      textStrong: "#073642",
      textSecondary: "#5B7178",
      textMuted: "#5E757C",
      textFaint: "#839496",
      codeKeyword: "#5F6E00",
      codeString: "#1E7872",
      codeNumber: "#B0286B",
      codeType: "#876500",
      codeInlineBg: "#EFE8D5",
      codeInlineFg: "#1B6E8C",
      codeInlineBorder: "#DFD7C0",
      success: "#5F6E00",
      warning: "#876500",
      danger: "#C42927",
      unread: "#268BD2",
      ansi: [
        "#073642",
        "#C42927",
        "#5A6900",
        "#826100",
        "#1B6CA8",
        "#AD2769",
        "#18706A",
        "#576D74",
        "#002B36",
        "#B53D12",
        "#4A6067",
        "#4E646B",
        "#52686F",
        "#565BBF",
        "#566C73",
        "#455B62",
      ],
    },
    Everforest: {
      accent: "#8DA101",
      background: "#FDF6E3",
      foreground: "#5C6A72",
      shell: "#F1ECDA",
      sidebar: "#F4F0D9",
      surface: "#F4F0D9",
      card: "#FFFBEF",
      controlBg: "#F4F0DA",
      elevated: "#FFFBEF",
      input: "#F4F0D9",
      composer: "#FFFBEF",
      borderSubtle: "#EEE8D4",
      border: "#DFD9C3",
      borderStrong: "#CBC4AC",
      focusRing: "#9E9882",
      textStrong: "#354046",
      textSecondary: "#606E76",
      textMuted: "#64727A",
      textFaint: "#8A948C",
      codeKeyword: "#D63E3C",
      codeString: "#637300",
      codeNumber: "#B34B93",
      codeType: "#966B00",
      codeInlineBg: "#F2EED7",
      codeInlineFg: "#247A5A",
      codeInlineBorder: "#E1DCBE",
      success: "#5E6E00",
      warning: "#946900",
      danger: "#D63E3C",
      unread: "#2B7872",
      ansi: [
        "#354046",
        "#CC3735",
        "#5A6900",
        "#876000",
        "#276E82",
        "#A84489",
        "#227355",
        "#5C6A72",
        "#48555C",
        "#D94240",
        "#637300",
        "#946900",
        "#2D788D",
        "#B54D95",
        "#287D5E",
        "#546269",
      ],
    },
    Gruvbox: {
      accent: "#B57614",
      background: "#FBF1C7",
      foreground: "#3C3836",
      shell: "#EFE2B7",
      sidebar: "#F2E5BC",
      surface: "#EFE2B8",
      card: "#F9F5D7",
      controlBg: "#F2E5BC",
      elevated: "#F9F5D7",
      input: "#F2E5BC",
      composer: "#F9F5D7",
      borderSubtle: "#ECE1B6",
      border: "#DDD0A3",
      borderStrong: "#C9BA8B",
      focusRing: "#9D8F66",
      textStrong: "#282828",
      textSecondary: "#504945",
      textMuted: "#665C54",
      textFaint: "#928374",
      codeKeyword: "#9D0006",
      codeString: "#6A660A",
      codeNumber: "#8F3F71",
      codeType: "#8F5C0D",
      codeInlineBg: "#EFE2B8",
      codeInlineFg: "#356648",
      codeInlineBorder: "#DECFA0",
      success: "#68640A",
      warning: "#8C5A0C",
      danger: "#9D0006",
      unread: "#076678",
      ansi: [
        "#282828",
        "#9D0006",
        "#635F09",
        "#85550B",
        "#076678",
        "#8F3F71",
        "#386B4C",
        "#504945",
        "#3C3836",
        "#AF3A03",
        "#6D690B",
        "#915D0D",
        "#0A7084",
        "#9B467B",
        "#3F7655",
        "#5E5650",
      ],
    },
  },
};

export const presets: Record<
  ThemeKind,
  Record<string, Pick<ThemeConfig, "accent" | "background" | "foreground">>
> = {
  dark: Object.fromEntries(
    Object.entries(PRESET_PALETTES.dark).map(([name, p]) => [
      name,
      { accent: p.accent, background: p.background, foreground: p.foreground },
    ]),
  ),
  light: Object.fromEntries(
    Object.entries(PRESET_PALETTES.light).map(([name, p]) => [
      name,
      { accent: p.accent, background: p.background, foreground: p.foreground },
    ]),
  ),
};

type PresetMigrationEntry = {
  from: Pick<ThemeConfig, "accent" | "background" | "foreground">;
  to: keyof (typeof PRESET_PALETTES)["dark"];
};

/** Pre-v1 legacy Latte defaults (migrated only when upgrading from unversioned v0 storage). */
const LEGACY_V0_PRESET_MIGRATIONS: Record<
  ThemeKind,
  ReadonlyArray<PresetMigrationEntry>
> = {
  dark: [
    {
      from: { accent: "#F2F2F2", background: "#181818", foreground: "#F2F2F2" },
      to: "Continue",
    },
    {
      from: { accent: "#E0A458", background: "#161616", foreground: "#F0F0F0" },
      to: "Continue",
    },
    {
      from: { accent: "#E5A454", background: "#121212", foreground: "#F2F2F2" },
      to: "Continue",
    },
    {
      from: { accent: "#7CA6F2", background: "#121212", foreground: "#F2F2F2" },
      to: "Continue",
    },
  ],
  light: [
    {
      from: { accent: "#2563EB", background: "#FFFFFF", foreground: "#181818" },
      to: "Continue",
    },
    {
      from: { accent: "#A66022", background: "#FFFFFF", foreground: "#111111" },
      to: "Continue",
    },
    {
      from: { accent: "#A66022", background: "#FFFFFF", foreground: "#0F0F0F" },
      to: "Continue",
    },
    {
      from: { accent: "#2B5CD9", background: "#FFFFFF", foreground: "#0F0F0F" },
      to: "Continue",
    },
  ],
};

/** Built-in preset triples shipped in v1 (`main`, marked by `continue.appearance.migrated-v1`). */
const LEGACY_V1_PRESET_MIGRATIONS: Record<
  ThemeKind,
  ReadonlyArray<PresetMigrationEntry>
> = {
  dark: [
    {
      from: { accent: "#7CA6F2", background: "#161514", foreground: "#F2F0EC" },
      to: "Continue",
    },
    {
      from: { accent: "#82AAFF", background: "#1E272C", foreground: "#F5F7FA" },
      to: "Material",
    },
    {
      from: { accent: "#58A6FF", background: "#0D1117", foreground: "#E6EDF3" },
      to: "GitHub",
    },
    {
      from: { accent: "#61AFEF", background: "#21252B", foreground: "#E6EAF2" },
      to: "One",
    },
    {
      from: { accent: "#7AA2F7", background: "#1A1B26", foreground: "#E1E7FA" },
      to: "Tokyo Night",
    },
    {
      from: { accent: "#CBA6F7", background: "#1E1E2E", foreground: "#E6E9F8" },
      to: "Catppuccin",
    },
    {
      from: { accent: "#88C0D0", background: "#242933", foreground: "#ECEFF4" },
      to: "Nord",
    },
    {
      from: { accent: "#EBBCBA", background: "#191724", foreground: "#E6E4F5" },
      to: "Rosé Pine",
    },
    {
      from: { accent: "#FFAD66", background: "#131721", foreground: "#E6E1CF" },
      to: "Ayu",
    },
    {
      from: { accent: "#55B2F5", background: "#002B36", foreground: "#EEE8D5" },
      to: "Solarized",
    },
    {
      from: { accent: "#A7C080", background: "#232A2E", foreground: "#EAE4CA" },
      to: "Everforest",
    },
    {
      from: { accent: "#FABD2F", background: "#1D2021", foreground: "#EBDBB2" },
      to: "Gruvbox",
    },
  ],
  light: [
    {
      from: { accent: "#2B5CD9", background: "#F8F7F4", foreground: "#181816" },
      to: "Continue",
    },
    {
      from: { accent: "#2962FF", background: "#F7F9FB", foreground: "#263238" },
      to: "Material",
    },
    {
      from: { accent: "#0969DA", background: "#F6F8FA", foreground: "#1F2328" },
      to: "GitHub",
    },
    {
      from: { accent: "#2F6FEB", background: "#FAFAFA", foreground: "#23272E" },
      to: "One",
    },
    {
      from: { accent: "#2B6CB0", background: "#F2F4F8", foreground: "#1F2335" },
      to: "Tokyo Night",
    },
    {
      from: { accent: "#5C6BC0", background: "#EFF1F5", foreground: "#1E2030" },
      to: "Catppuccin",
    },
    {
      from: { accent: "#4C6A92", background: "#ECEFF4", foreground: "#2E3440" },
      to: "Nord",
    },
    {
      from: { accent: "#A84A67", background: "#FAF4ED", foreground: "#26233A" },
      to: "Rosé Pine",
    },
    {
      from: { accent: "#B35000", background: "#FCFCFD", foreground: "#24292F" },
      to: "Ayu",
    },
    {
      from: { accent: "#1E70B8", background: "#FDF6E3", foreground: "#073642" },
      to: "Solarized",
    },
    {
      from: { accent: "#357A24", background: "#FAF6E8", foreground: "#2D353B" },
      to: "Everforest",
    },
    {
      from: { accent: "#AF3A03", background: "#FBF1C7", foreground: "#282828" },
      to: "Gruvbox",
    },
  ],
};

/** Interim v2 preset triples (`continue.appearance.migrated-v2`). */
const LEGACY_V2_PRESET_MIGRATIONS: Record<
  ThemeKind,
  ReadonlyArray<PresetMigrationEntry>
> = {
  dark: [
    {
      from: { accent: "#6EA1F7", background: "#131519", foreground: "#F3F4F6" },
      to: "Continue",
    },
    {
      from: { accent: "#80CBC4", background: "#263238", foreground: "#EEFFFF" },
      to: "Material",
    },
  ],
  light: [
    {
      from: { accent: "#2563EB", background: "#FFFFFF", foreground: "#14161A" },
      to: "Continue",
    },
    {
      from: { accent: "#39ADB5", background: "#FAFAFA", foreground: "#546E7A" },
      to: "Material",
    },
  ],
};

export type AppearanceMigrationSource = 0 | 1 | 2;

function migratePresetTable(
  kind: ThemeKind,
  theme: ThemeConfig,
  entries: ReadonlyArray<PresetMigrationEntry>,
): ThemeConfig {
  const match = entries.find(
    (entry) =>
      theme.accent === entry.from.accent &&
      theme.background === entry.from.background &&
      theme.foreground === entry.from.foreground,
  );
  return match ? { ...theme, ...presets[kind][match.to] } : theme;
}

function migrateLegacyDefaultTheme(
  kind: ThemeKind,
  theme: ThemeConfig,
  sourceVersion: AppearanceMigrationSource,
): ThemeConfig {
  const entries: ReadonlyArray<PresetMigrationEntry> =
    sourceVersion === 0
      ? [
          ...LEGACY_V0_PRESET_MIGRATIONS[kind],
          ...LEGACY_V1_PRESET_MIGRATIONS[kind],
          ...LEGACY_V2_PRESET_MIGRATIONS[kind],
        ]
      : sourceVersion === 1
        ? LEGACY_V1_PRESET_MIGRATIONS[kind]
        : LEGACY_V2_PRESET_MIGRATIONS[kind];
  return migratePresetTable(kind, theme, entries);
}

export function migrateLegacyAppearance(
  settings: Appearance,
  hadInterimEditorialSerif = false,
  sourceVersion: AppearanceMigrationSource = 0,
): Appearance {
  let light = migrateLegacyDefaultTheme("light", settings.light, sourceVersion);
  let dark = migrateLegacyDefaultTheme("dark", settings.dark, sourceVersion);
  if (
    sourceVersion === 0 &&
    light.uiFont === "system" &&
    dark.uiFont === "system"
  ) {
    if (
      hadInterimEditorialSerif &&
      light.contentFont === "serif" &&
      dark.contentFont === "serif"
    ) {
      light = { ...light, contentFont: "inherit" };
      dark = { ...dark, contentFont: "inherit" };
    }
    if (light.uiWeight === "400" && dark.uiWeight === "400") {
      light = { ...light, uiWeight: "500" };
      dark = { ...dark, uiWeight: "500" };
    }
  }
  return light === settings.light && dark === settings.dark
    ? settings
    : { ...settings, light, dark };
}

export function defaultTheme(kind: ThemeKind): ThemeConfig {
  return {
    ...presets[kind].Continue,
    contrast: 50,
    translucentSidebar: false,
    uiFont: "system",
    contentFont: "inherit",
    codeFont: "system",
    uiWeight: "500",
    contentWeight: "400",
    codeWeight: "400",
  };
}

export function defaultAppearance(): Appearance {
  return {
    version: 1,
    mode: "system",
    light: defaultTheme("light"),
    dark: defaultTheme("dark"),
  };
}

export function isColor(value: unknown): value is string {
  return typeof value === "string" && /^#[\da-f]{6}$/i.test(value);
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function choice(value: unknown, choices: string[]): boolean {
  return typeof value === "string" && choices.includes(value);
}

function parseTheme(value: unknown): ThemeConfig {
  if (
    !record(value) ||
    ![value.accent, value.background, value.foreground].every(isColor) ||
    typeof value.contrast !== "number" ||
    !Number.isFinite(value.contrast) ||
    value.contrast < 0 ||
    value.contrast > 100 ||
    typeof value.translucentSidebar !== "boolean" ||
    !choice(value.uiFont, ["system", "sans", "serif", "mono"]) ||
    !choice(value.contentFont, [
      "inherit",
      "system",
      "sans",
      "serif",
      "mono",
    ]) ||
    !choice(value.codeFont, ["system", "menlo", "consolas"]) ||
    ![value.uiWeight, value.contentWeight, value.codeWeight].every(
      (v) => typeof v === "string" && ["400", "500", "600"].includes(v),
    )
  ) {
    throw new Error("主题字段无效，请使用从 Continue 复制的主题 JSON。");
  }
  // Copy only known fields; imported data is never interpreted as CSS or HTML.
  return {
    accent: String(value.accent).toUpperCase(),
    background: String(value.background).toUpperCase(),
    foreground: String(value.foreground).toUpperCase(),
    contrast: value.contrast,
    translucentSidebar: value.translucentSidebar,
    uiFont: value.uiFont as FontChoice,
    contentFont: value.contentFont as ThemeConfig["contentFont"],
    codeFont: value.codeFont as ThemeConfig["codeFont"],
    uiWeight: value.uiWeight as FontWeight,
    contentWeight: value.contentWeight as FontWeight,
    codeWeight: value.codeWeight as FontWeight,
  };
}

export function parseAppearance(text: string): Appearance {
  if (new TextEncoder().encode(text).length > MAX_THEME_BYTES)
    throw new Error("主题文件不能超过 32 KB。");
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    throw new Error("JSON 格式不正确。");
  }
  if (
    !record(value) ||
    value.version !== 1 ||
    !choice(value.mode, ["system", "light", "dark"])
  ) {
    throw new Error("不支持的主题格式或版本。");
  }
  return {
    version: 1,
    mode: value.mode as ThemeMode,
    light: parseTheme(value.light),
    dark: parseTheme(value.dark),
  };
}

export function readAppearance(): { settings: Appearance; error: string } {
  try {
    const raw = readStorageItem(APPEARANCE_KEY);
    if (!raw) {
      return { settings: defaultAppearance(), error: "" };
    }
    const parsed = parseAppearance(raw);
    if (readStorageItem(APPEARANCE_MIGRATED_KEY)) {
      return { settings: parsed, error: "" };
    }
    const sourceVersion: AppearanceMigrationSource = readStorageItem(
      LEGACY_MIGRATED_V2_KEY,
    )
      ? 2
      : readStorageItem(LEGACY_MIGRATED_V1_KEY)
        ? 1
        : 0;
    const hadInterimEditorialSerif =
      sourceVersion === 0 &&
      readStorageItem(INTERIM_EDITORIAL_SERIF_KEY) === "1";
    return {
      settings: migrateLegacyAppearance(
        parsed,
        hadInterimEditorialSerif,
        sourceVersion,
      ),
      error: "",
    };
  } catch {
    return {
      settings: defaultAppearance(),
      error: "无法读取已保存的外观，当前使用默认主题。重新调整后可保存。",
    };
  }
}

export function saveAppearance(settings: Appearance): string {
  try {
    writeStorageItem(APPEARANCE_KEY, JSON.stringify(settings));
    writeStorageItem(APPEARANCE_MIGRATED_KEY, "1");
    localStorage.removeItem(LEGACY_MIGRATED_V1_KEY);
    localStorage.removeItem(LEGACY_MIGRATED_V2_KEY);
    localStorage.removeItem(INTERIM_EDITORIAL_SERIF_KEY);
    removeLegacyStorageItem(LEGACY_MIGRATED_V1_KEY);
    removeLegacyStorageItem(LEGACY_MIGRATED_V2_KEY);
    removeLegacyStorageItem(INTERIM_EDITORIAL_SERIF_KEY);
    return "";
  } catch {
    return "外观已应用，但无法保存到本机。重启后可能丢失。";
  }
}

export function resolveTheme(mode: ThemeMode, systemDark: boolean): ThemeKind {
  return mode === "system" ? (systemDark ? "dark" : "light") : mode;
}

function rgb(color: string): [number, number, number] {
  return [
    parseInt(color.slice(1, 3), 16),
    parseInt(color.slice(3, 5), 16),
    parseInt(color.slice(5, 7), 16),
  ];
}

function srgbToLinear(channel: number): number {
  const n = channel / 255;
  return n <= 0.04045 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4;
}

function linearToSrgbByte(linear: number): number {
  const c = Math.max(0, Math.min(1, linear));
  const encoded = c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055;
  return Math.max(0, Math.min(255, Math.round(encoded * 255)));
}

function hexToOklab(color: string): [number, number, number] {
  const [r, g, b] = rgb(color).map(srgbToLinear);
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

function oklabToHex(L: number, a: number, b: number, neutral = false): string {
  const clampedL = Math.max(0, Math.min(1, L));
  if (neutral) {
    const lin = clampedL ** 3;
    const byte = linearToSrgbByte(lin).toString(16).padStart(2, "0");
    return `#${byte}${byte}${byte}`;
  }
  const l_ = clampedL + 0.3963377774 * a + 0.2158037573 * b;
  const m_ = clampedL - 0.1055613458 * a - 0.0638541728 * b;
  const s_ = clampedL - 0.0894841775 * a - 1.291485548 * b;
  const l = l_ * l_ * l_;
  const m = m_ * m_ * m_;
  const s = s_ * s_ * s_;
  const r = +4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s;
  const g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s;
  const bl = -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s;
  return (
    "#" +
    [r, g, bl]
      .map((v) => linearToSrgbByte(v).toString(16).padStart(2, "0"))
      .join("")
  );
}

function isNeutralHex(color: string): boolean {
  const [r, g, b] = rgb(color);
  return r === g && g === b;
}

/** Perceptually uniform OKLab/OKLCH interpolation serialized to 6-digit hex. */
export function mix(a: string, b: string, ratio: number): string {
  const t = Math.max(0, Math.min(1, ratio));
  const [L1, a1, b1] = hexToOklab(a);
  const [L2, a2, b2] = hexToOklab(b);
  const neutral = isNeutralHex(a) && isNeutralHex(b);
  return oklabToHex(
    L1 + (L2 - L1) * t,
    a1 + (a2 - a1) * t,
    b1 + (b2 - b1) * t,
    neutral,
  );
}

/** Shift perceptual lightness while preserving (and gently retaining) hue/chroma. */
function shiftLightness(
  color: string,
  deltaL: number,
  chromaScale = 1,
): string {
  const [L, a, b] = hexToOklab(color);
  const neutral = isNeutralHex(color);
  const baseL = deltaL > 0 ? Math.max(L, 0.16) : L;
  return oklabToHex(
    baseL + deltaL,
    neutral ? 0 : a * chromaScale,
    neutral ? 0 : b * chromaScale,
    neutral,
  );
}

/** Modulate an official preset surface/border relative to canvas lightness around contrast=50. */
function modulateFromCanvas(bg: string, target: string, scale: number): string {
  if (Math.abs(scale - 1) < 1e-6) return target.toLowerCase();
  if (scale < 1) return mix(bg, target, scale);
  const [L0] = hexToOklab(bg);
  const [L1, a1, b1] = hexToOklab(target);
  return oklabToHex(
    L0 + (L1 - L0) * scale,
    a1,
    b1,
    isNeutralHex(bg) && isNeutralHex(target),
  );
}

/** Modulate an official preset surface while keeping primary foreground text >= WCAG AA. */
function modulateSurfaceForText(
  bg: string,
  target: string,
  scale: number,
  fg: string,
): string {
  const candidate = modulateFromCanvas(bg, target, scale);
  const baseRatio = contrastRatio(fg, bg);
  if (baseRatio < 4.55) return candidate;
  const minRatio = Math.min(4.62, baseRatio - 0.15);
  if (contrastRatio(fg, candidate) >= minRatio) return candidate;
  let lo = 0;
  let hi = 1;
  let best = bg.toLowerCase();
  for (let i = 0; i < 20; i++) {
    const mid = (lo + hi) / 2;
    const cur = mix(bg, candidate, mid);
    if (contrastRatio(fg, cur) >= minRatio) {
      best = cur;
      lo = mid;
    } else {
      hi = mid;
    }
  }
  return best;
}

function srgbComposite(
  baseHex: string,
  overlayHex: string,
  alpha: number,
): string {
  const baseRgb = rgb(baseHex);
  const overRgb = rgb(overlayHex);
  const r = Math.round(baseRgb[0] * (1 - alpha) + overRgb[0] * alpha);
  const g = Math.round(baseRgb[1] * (1 - alpha) + overRgb[1] * alpha);
  const b = Math.round(baseRgb[2] * (1 - alpha) + overRgb[2] * alpha);
  return "#" + [r, g, b].map((v) => v.toString(16).padStart(2, "0")).join("");
}

function capContrastAgainst(
  bg: string,
  candidate: string,
  maxRatio: number,
): string {
  if (contrastRatio(bg, candidate) <= maxRatio) return candidate;
  let lo = 0;
  let hi = 1;
  let best = bg;
  for (let i = 0; i < 20; i++) {
    const mid = (lo + hi) / 2;
    const cur = mix(bg, candidate, mid);
    if (contrastRatio(bg, cur) <= maxRatio) {
      best = cur;
      lo = mid;
    } else {
      hi = mid;
    }
  }
  return best;
}

function luminance(color: string): number {
  const values = rgb(color).map(srgbToLinear);
  return values[0] * 0.2126 + values[1] * 0.7152 + values[2] * 0.0722;
}

export function contrastRatio(a: string, b: string): number {
  const l = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (l[0] + 0.05) / (l[1] + 0.05);
}

/** Worst-case text-to-surface contrast across canvas, sidebar, cards, inputs, and elevated overlays. */
export function minimumThemeContrast(theme: ThemeConfig): number {
  const tokens = themeTokens(theme);
  const surfaces = [
    tokens["--color-canvas"],
    tokens["--color-sidebar"].slice(0, 7),
    tokens["--color-surface"],
    tokens["--color-card"],
    tokens["--color-elevated"],
    tokens["--color-input"],
    tokens["--color-composer"],
  ];
  const texts = [
    tokens["--color-text-strong"],
    tokens["--color-text"],
    tokens["--color-text-secondary"],
    tokens["--color-text-muted"],
  ];
  let worst = Number.POSITIVE_INFINITY;
  for (const text of texts) {
    for (const surface of surfaces) {
      worst = Math.min(worst, contrastRatio(text, surface));
    }
  }
  return worst;
}

function minContrastAgainst(color: string, against: string[]): number {
  let worst = Number.POSITIVE_INFINITY;
  for (const bg of against) {
    worst = Math.min(worst, contrastRatio(color, bg));
  }
  return worst;
}

/** Guarantee minimum WCAG contrast against reference surfaces via perceptual stepping. */
function ensureContrast(
  candidate: string,
  against: string[],
  targetFg: string,
  minRatio = 4.6,
): string {
  const candidateRatio = minContrastAgainst(candidate, against);
  if (candidateRatio >= minRatio) return candidate;

  for (let step = 1; step <= 20; step++) {
    const current = mix(candidate, targetFg, step * 0.05);
    if (minContrastAgainst(current, against) >= minRatio) return current;
  }

  const fgRatio = minContrastAgainst(targetFg, against);
  const fallbackMin = Math.min(4.55, minRatio);
  if (fgRatio >= fallbackMin) return targetFg;

  const pole =
    minContrastAgainst("#ffffff", against) >=
    minContrastAgainst("#000000", against)
      ? "#ffffff"
      : "#000000";

  let best = fgRatio >= candidateRatio ? targetFg : candidate;
  let bestRatio = Math.max(fgRatio, candidateRatio);
  for (let step = 1; step <= 20; step++) {
    const boosted = mix(targetFg, pole, step * 0.05);
    const ratio = minContrastAgainst(boosted, against);
    if (ratio >= fallbackMin) return boosted;
    if (ratio > bestRatio) {
      best = boosted;
      bestRatio = ratio;
    }
  }
  return best;
}

/** Step OKLab lightness while preserving hue/chroma before falling back to targetFg mixing. */
function ensureChromaticContrast(
  candidate: string,
  against: string[],
  targetFg: string,
  minRatio = 4.6,
): string {
  const base = candidate.toLowerCase();
  if (minContrastAgainst(base, against) >= minRatio) return base;
  if (!isNeutralHex(base)) {
    const lighten =
      minContrastAgainst("#ffffff", against) >=
      minContrastAgainst("#000000", against);
    const [baseL, baseA, baseB] = hexToOklab(base);
    for (let step = 1; step <= 32; step++) {
      const t = step / 32;
      const nextL = lighten
        ? baseL + (0.985 - baseL) * t
        : baseL * (1 - t) + 0.02 * t;
      const chromaKeep = 1 - 0.45 * t ** 1.35;
      const current = oklabToHex(nextL, baseA * chromaKeep, baseB * chromaKeep);
      if (minContrastAgainst(current, against) >= minRatio) return current;
    }
  }
  return ensureContrast(base, against, targetFg, minRatio);
}

/**
 * Calibrate a semantic status color so it meets `minRatio` both directly on `baseSurfaces`
 * (e.g. `<DiffStat>` `+15 -8`) and inside its own sRGB-tinted badge/banner background.
 */
function ensureSelfTintedContrast(
  candidate: string,
  baseSurfaces: string[],
  targetFg: string,
  tintAlpha = 0.14,
  minRatio = 4.62,
): string {
  const check = (color: string): number => {
    let worst = Number.POSITIVE_INFINITY;
    for (const s of baseSurfaces) {
      worst = Math.min(
        worst,
        contrastRatio(color, s),
        contrastRatio(color, srgbComposite(s, color, tintAlpha)),
      );
    }
    return worst;
  };

  const base = candidate.toLowerCase();
  const baseRatio = check(base);
  if (baseRatio >= minRatio) return base;

  const lighten =
    minContrastAgainst("#ffffff", baseSurfaces) >=
    minContrastAgainst("#000000", baseSurfaces);
  let best = base;
  let bestRatio = baseRatio;

  if (!isNeutralHex(base)) {
    const [baseL, baseA, baseB] = hexToOklab(base);
    for (let step = 1; step <= 32; step++) {
      const t = step / 32;
      const nextL = lighten
        ? baseL + (0.985 - baseL) * t
        : baseL * (1 - t) + 0.02 * t;
      const chromaKeep = 1 - 0.45 * t ** 1.35;
      const current = oklabToHex(nextL, baseA * chromaKeep, baseB * chromaKeep);
      const ratio = check(current);
      if (ratio >= minRatio) return current;
      if (ratio > bestRatio) {
        best = current;
        bestRatio = ratio;
      }
    }
  }

  for (let step = 1; step <= 20; step++) {
    const current = mix(base, targetFg, step * 0.05);
    const ratio = check(current);
    if (ratio >= minRatio) return current;
    if (ratio > bestRatio) {
      best = current;
      bestRatio = ratio;
    }
  }

  const pole = lighten ? "#ffffff" : "#000000";
  const fallbackMin = Math.min(4.55, minRatio);
  for (let step = 1; step <= 20; step++) {
    const boosted = mix(targetFg, pole, step * 0.05);
    const ratio = check(boosted);
    if (ratio >= fallbackMin) return boosted;
    if (ratio > bestRatio) {
      best = boosted;
      bestRatio = ratio;
    }
  }
  return best;
}

function matchOfficialPreset(
  kind: ThemeKind,
  theme: ThemeConfig,
): PresetPalette | undefined {
  const accent = theme.accent.toUpperCase();
  const bg = theme.background.toUpperCase();
  const fg = theme.foreground.toUpperCase();
  return Object.values(PRESET_PALETTES[kind]).find(
    (p) => p.accent === accent && p.background === bg && p.foreground === fg,
  );
}

const DEFAULT_CUSTOM_ANSI_DARK: AnsiPalette = [
  "#8D94A2",
  "#F87171",
  "#4ADE80",
  "#FBBF24",
  "#6EA1F7",
  "#C792EA",
  "#5EEAD4",
  "#D6DAE2",
  "#A3AAB8",
  "#FCA5A5",
  "#86EFAC",
  "#FDE047",
  "#93C5FD",
  "#E0B8FF",
  "#99F6E4",
  "#F3F4F6",
];

const DEFAULT_CUSTOM_ANSI_LIGHT: AnsiPalette = [
  "#1E293B",
  "#C81E1E",
  "#15803D",
  "#92400E",
  "#1D4ED8",
  "#7E22CE",
  "#0F766E",
  "#475569",
  "#4B5563",
  "#DC2626",
  "#16A34A",
  "#B45309",
  "#2563EB",
  "#9333EA",
  "#0D9488",
  "#64748B",
];

export function themeTokens(theme: ThemeConfig): Record<string, string> {
  const bg = theme.background;
  const fg = theme.foreground;
  const accent = theme.accent;
  const dark = luminance(bg) < 0.4;
  const kind: ThemeKind = dark ? "dark" : "light";
  const scale = 0.65 + (theme.contrast / 100) * 0.7;
  const step = (n: number) => mix(bg, fg, n);
  const official = matchOfficialPreset(kind, theme);

  const [bgL] = hexToOklab(bg);
  const nearWhiteLight = !dark && bgL > 0.965;

  const shell = official
    ? modulateSurfaceForText(bg, official.shell, scale, fg)
    : dark
      ? shiftLightness(bg, -0.024 * scale, 0.96)
      : shiftLightness(bg, -0.025 * scale, 0.96);
  const sidebarBase = official
    ? modulateSurfaceForText(bg, official.sidebar, scale, fg)
    : shell;
  const surface = official
    ? modulateSurfaceForText(bg, official.surface, scale, fg)
    : dark
      ? shiftLightness(bg, 0.026 * scale, 0.72)
      : shiftLightness(bg, -0.016 * scale, 0.85);
  const card = official
    ? modulateSurfaceForText(bg, official.card, scale, fg)
    : dark
      ? shiftLightness(bg, 0.026 * scale, 0.72)
      : shiftLightness(bg, 0.032 * scale, 0.15);
  const elevated = official
    ? modulateSurfaceForText(bg, official.elevated, scale, fg)
    : dark
      ? shiftLightness(bg, 0.044 * scale, 0.72)
      : shiftLightness(bg, 0.036 * scale, 0.12);
  const input = official
    ? modulateSurfaceForText(bg, official.input, scale, fg)
    : dark
      ? shiftLightness(bg, -0.014 * scale, 0.88)
      : shiftLightness(bg, -0.018 * scale, 0.88);
  const composer = official
    ? modulateSurfaceForText(bg, official.composer, scale, fg)
    : dark
      ? shiftLightness(bg, 0.032 * scale, 0.72)
      : shiftLightness(bg, 0.034 * scale, 0.12);
  const controlBg = official
    ? modulateSurfaceForText(bg, official.controlBg, scale, fg)
    : dark
      ? fg + "0a"
      : nearWhiteLight
        ? shiftLightness(bg, -0.016 * scale, 0.85)
        : shiftLightness(bg, 0.032 * scale, 0.15);

  const surfaces = [bg, sidebarBase, surface, card, elevated, input, composer];
  const lightPoleWins =
    minContrastAgainst("#ffffff", surfaces) >=
    minContrastAgainst("#000000", surfaces);
  const fgLum = luminance(fg);
  const bgLum = luminance(bg);
  const fgIsLighter = fgLum === bgLum ? lightPoleWins : fgLum > bgLum;
  const strongPole = fgIsLighter ? "#ffffff" : "#000000";
  const textStrong = official
    ? official.textStrong.toLowerCase()
    : mix(fg, strongPole, 0.38);

  const fgMin = minContrastAgainst(fg, surfaces);
  const textSecondary = official
    ? ensureContrast(
        official.textSecondary,
        surfaces,
        fg,
        Math.min(4.75, fgMin),
      )
    : ensureContrast(step(dark ? 0.82 : 0.79), surfaces, fg, 7.2);
  const textMuted = official
    ? ensureContrast(official.textMuted, surfaces, fg, Math.min(4.52, fgMin))
    : ensureContrast(step(dark ? 0.62 : 0.6), surfaces, fg, 4.8);
  const textFaint = official
    ? ensureContrast(official.textFaint, surfaces, textStrong, 2.52)
    : ensureContrast(step(dark ? 0.38 : 0.38), surfaces, fg, 2.55);

  const borderSubtle = official
    ? modulateFromCanvas(bg, official.borderSubtle, scale)
    : dark
      ? shiftLightness(bg, 0.055 * scale, 0.72)
      : shiftLightness(bg, -0.046 * scale, 0.72);
  const border = official
    ? modulateFromCanvas(bg, official.border, scale)
    : dark
      ? shiftLightness(bg, 0.09 * scale, 0.72)
      : shiftLightness(bg, -0.076 * scale, 0.72);
  const borderStrong = official
    ? modulateFromCanvas(bg, official.borderStrong, scale)
    : dark
      ? shiftLightness(bg, 0.125 * scale, 0.72)
      : shiftLightness(bg, -0.118 * scale, 0.72);
  const focusRing = official
    ? capContrastAgainst(
        bg,
        modulateFromCanvas(bg, official.focusRing, scale),
        4.35,
      )
    : capContrastAgainst(
        bg,
        dark
          ? shiftLightness(bg, 0.21 * scale, 0.72)
          : shiftLightness(bg, -0.24 * scale, 0.72),
        4.35,
      );

  const composerFocusRing = mix(focusRing, accent, dark ? 0.36 : 0.34);
  const action = fgIsLighter ? mix(fg, bg, 0.04) : fg;
  const actionHover = fgIsLighter ? textStrong : mix(fg, bg, 0.14);
  const btnBg = dark
    ? shiftLightness(surface, 0.015 * scale, 0.75)
    : nearWhiteLight
      ? surface
      : "#ffffff";
  const btnHover = dark
    ? shiftLightness(surface, 0.042 * scale, 0.75)
    : shiftLightness(btnBg, -0.02 * scale, 0.85);
  const btnElevated = dark
    ? shiftLightness(surface, 0.032 * scale, 0.75)
    : "#ffffff";
  const btnElevatedHover = dark
    ? shiftLightness(surface, 0.06 * scale, 0.75)
    : shiftLightness("#ffffff", -0.022 * scale, 0.85);

  const brandSoftAlpha = dark ? 0x24 / 255 : 0x1c / 255;
  const brandSoftSurfaces = [bg, sidebarBase, surface, card, elevated].map(
    (s) => srgbComposite(s, accent, brandSoftAlpha),
  );
  const brandCheckSurfaces = [
    ...surfaces,
    ...brandSoftSurfaces,
    srgbComposite(elevated, accent, 0.16),
    srgbComposite(composer, fg, 0x20 / 255),
  ];
  const brandText = ensureChromaticContrast(
    accent,
    brandCheckSurfaces,
    textStrong,
    4.65,
  );

  const rawSuccess = official
    ? official.success.toLowerCase()
    : lightPoleWins
      ? "#4ade80"
      : "#177a3e";
  const rawWarning = official
    ? official.warning.toLowerCase()
    : lightPoleWins
      ? "#fbbf24"
      : "#945800";
  const rawDanger = official
    ? official.danger.toLowerCase()
    : lightPoleWins
      ? "#f87171"
      : "#c02e2e";
  const rawUnread = official
    ? official.unread.toLowerCase()
    : lightPoleWins
      ? "#60a5fa"
      : "#2563eb";

  const workspaceBg = srgbComposite(shell, bg, 0.78);
  const statusSurfaces = [...surfaces, workspaceBg];
  const success = ensureSelfTintedContrast(
    rawSuccess,
    statusSurfaces,
    textStrong,
    0.14,
    4.62,
  );
  const warning = ensureSelfTintedContrast(
    rawWarning,
    statusSurfaces,
    textStrong,
    0.14,
    4.62,
  );
  const danger = ensureSelfTintedContrast(
    rawDanger,
    statusSurfaces,
    textStrong,
    0.14,
    4.62,
  );
  const unread = ensureSelfTintedContrast(
    rawUnread,
    statusSurfaces,
    textStrong,
    0.1,
    4.6,
  );

  // Normalize diff background tints in OKLab so bright pastel dark-mode inks (e.g. Material #C3E88D)
  // do not wash dark rows up to mid-gray, and deep light-mode inks (e.g. Continue #177A3E) stay pastel.
  const normalizeDiffTint = (hex: string): string => {
    const [L, a, b] = hexToOklab(hex);
    const normL = lightPoleWins ? Math.min(L, 0.56) : Math.max(L, 0.68);
    return oklabToHex(normL, a, b);
  };
  const diffAddTint = normalizeDiffTint(rawSuccess);
  const diffDelTint = normalizeDiffTint(rawDanger);
  const diffHunkTint = normalizeDiffTint(rawUnread);

  const diffAddRowHex = dark ? "22" : "1a";
  const diffAddGutterHex = dark ? "38" : "2c";
  const diffDelRowHex = dark ? "22" : "18";
  const diffDelGutterHex = dark ? "38" : "2a";
  const diffHunkRowHex = dark ? "1f" : "14";
  const diffHunkGutterHex = dark ? "34" : "26";

  const diffAddAlpha = parseInt(diffAddRowHex, 16) / 255;
  const diffAddGutterAlpha = parseInt(diffAddGutterHex, 16) / 255;
  const diffDelAlpha = parseInt(diffDelRowHex, 16) / 255;
  const diffDelGutterAlpha = parseInt(diffDelGutterHex, 16) / 255;
  const diffHunkAlpha = parseInt(diffHunkRowHex, 16) / 255;

  const diffBaseSurfaces = [input, bg, workspaceBg, surface, card];
  const diffAddRowSurfaces = diffBaseSurfaces.map((s) =>
    srgbComposite(s, diffAddTint, diffAddAlpha),
  );
  const diffDelRowSurfaces = diffBaseSurfaces.map((s) =>
    srgbComposite(s, diffDelTint, diffDelAlpha),
  );
  const diffHunkRowSurfaces = diffBaseSurfaces.map((s) =>
    srgbComposite(s, diffHunkTint, diffHunkAlpha),
  );
  const hoverOnDiffSurfaces = diffBaseSurfaces.map((s) =>
    srgbComposite(s, fg, (dark ? 0x0c : 0x09) / 255),
  );
  const terminalPromptBg = srgbComposite(input, surface, 0.42);
  const composerCodeBg = srgbComposite(
    composer,
    fg,
    (dark ? 0x0b : 0x08) / 255,
  );

  const codeSurfaces = [
    ...diffBaseSurfaces,
    terminalPromptBg,
    composerCodeBg,
    ...diffAddRowSurfaces,
    ...diffDelRowSurfaces,
  ];
  const rawCodeKeyword = official
    ? official.codeKeyword
    : lightPoleWins
      ? "#c792ea"
      : "#7c3aed";
  const rawCodeString = official
    ? official.codeString
    : lightPoleWins
      ? "#a5d6a7"
      : "#15803d";
  const rawCodeNumber = official
    ? official.codeNumber
    : lightPoleWins
      ? "#7fdbca"
      : "#0f766e";
  const rawCodeType = official
    ? official.codeType
    : lightPoleWins
      ? "#ffcb6b"
      : "#b45309";
  const codeKeyword = ensureChromaticContrast(
    rawCodeKeyword,
    codeSurfaces,
    textStrong,
    4.65,
  );
  const codeString = ensureChromaticContrast(
    rawCodeString,
    codeSurfaces,
    textStrong,
    4.65,
  );
  const codeNumber = ensureChromaticContrast(
    rawCodeNumber,
    codeSurfaces,
    textStrong,
    4.65,
  );
  const codeType = ensureChromaticContrast(
    rawCodeType,
    codeSurfaces,
    textStrong,
    4.65,
  );
  const contextToolGutterBg = srgbComposite(input, fg, 0.025);
  const codeComment = ensureContrast(
    textMuted,
    [
      ...codeSurfaces,
      contextToolGutterBg,
      ...diffHunkRowSurfaces,
      ...hoverOnDiffSurfaces,
    ],
    textStrong,
    4.62,
  );
  const diffCodeFg = ensureContrast(
    fg,
    [...diffAddRowSurfaces, ...diffDelRowSurfaces],
    textStrong,
    4.62,
  );

  const codeInlineBg = official
    ? official.codeInlineBg.toLowerCase()
    : mix(bg, fg, dark ? 0.1 : 0.055);
  const codeInlineFg = official
    ? ensureContrast(
        official.codeInlineFg,
        [codeInlineBg, bg, card],
        textStrong,
        4.6,
      )
    : ensureContrast(
        mix(fg, textStrong, 0.35),
        [codeInlineBg, bg, card],
        textStrong,
        4.6,
      );
  const codeInlineBorder = official
    ? official.codeInlineBorder.toLowerCase()
    : borderSubtle;

  // Gutter line numbers sit on `--color-diff-*-gutter-bg` layered atop the row's `--color-diff-*-bg`.
  const diffAddGutterSurfaces = [
    ...diffAddRowSurfaces.map((rowBg) =>
      srgbComposite(rowBg, diffAddTint, diffAddGutterAlpha),
    ),
    ...diffBaseSurfaces.map((baseBg) =>
      srgbComposite(baseBg, diffAddTint, diffAddGutterAlpha),
    ),
  ];
  const diffDelGutterSurfaces = [
    ...diffDelRowSurfaces.map((rowBg) =>
      srgbComposite(rowBg, diffDelTint, diffDelGutterAlpha),
    ),
    ...diffBaseSurfaces.map((baseBg) =>
      srgbComposite(baseBg, diffDelTint, diffDelGutterAlpha),
    ),
  ];
  const diffAddGutterFg = ensureChromaticContrast(
    rawSuccess,
    diffAddGutterSurfaces,
    textStrong,
    4.68,
  );
  const diffDelGutterFg = ensureChromaticContrast(
    rawDanger,
    diffDelGutterSurfaces,
    textStrong,
    4.68,
  );
  const diffAddSign = ensureChromaticContrast(
    rawSuccess,
    [...diffBaseSurfaces, ...diffAddRowSurfaces],
    textStrong,
    4.65,
  );
  const diffDelSign = ensureChromaticContrast(
    rawDanger,
    [...diffBaseSurfaces, ...diffDelRowSurfaces],
    textStrong,
    4.65,
  );
  const dangerSurfaceAlpha = dark ? 0x33 / 255 : 0x17 / 255;
  const dangerHoverAlpha = dark ? 0x4d / 255 : 0x26 / 255;
  const dangerText = ensureChromaticContrast(
    rawDanger,
    [
      ...statusSurfaces,
      ...statusSurfaces.map((s) =>
        srgbComposite(s, rawDanger, dangerSurfaceAlpha),
      ),
      ...statusSurfaces.map((s) =>
        srgbComposite(s, rawDanger, dangerHoverAlpha),
      ),
    ],
    textStrong,
    4.58,
  );

  const baseAnsi = official
    ? official.ansi
    : lightPoleWins
      ? DEFAULT_CUSTOM_ANSI_DARK
      : DEFAULT_CUSTOM_ANSI_LIGHT;
  const ansiSurfaces = [bg, input];
  const ansiEntries = Object.fromEntries(
    baseAnsi.map((c, idx) => [
      `--color-ansi-${idx}`,
      ensureChromaticContrast(c.toLowerCase(), ansiSurfaces, textStrong, 4.58),
    ]),
  );

  return {
    "--color-shell": shell,
    "--color-canvas": bg,
    "--color-text": fg,
    "--color-text-strong": textStrong,
    "--color-sidebar": theme.translucentSidebar
      ? sidebarBase + "c7"
      : sidebarBase,
    "--color-surface": surface,
    "--color-card": card,
    "--color-elevated": elevated,
    "--color-well": fg + (dark ? "0b" : "08"),
    "--color-control-bg": controlBg,
    "--color-input": input,
    "--color-composer": composer,
    "--color-text-secondary": textSecondary,
    "--color-text-muted": textMuted,
    "--color-text-faint": textFaint,
    "--color-placeholder": textMuted,
    "--color-border-subtle": borderSubtle,
    "--color-border": border,
    "--color-border-strong": borderStrong,
    "--color-hover": fg + (dark ? "0c" : "09"),
    "--color-row-selected": fg + (dark ? "14" : "0f"),
    "--color-selected": fg + (dark ? "1b" : "14"),
    "--color-focus-background": fg + "20",
    "--color-focus-ring": focusRing,
    "--color-primary": accent,
    "--color-primary-hover": mix(accent, dark ? "#FFFFFF" : "#000000", 0.12),
    "--color-on-primary":
      contrastRatio(accent, "#FFFFFF") > contrastRatio(accent, "#121212")
        ? "#FFFFFF"
        : "#121212",
    "--color-brand": accent,
    "--color-brand-soft": accent + (dark ? "24" : "1c"),
    "--color-brand-text": brandText,
    "--color-action": action,
    "--color-action-hover": actionHover,
    "--color-on-action":
      contrastRatio(action, "#FFFFFF") > contrastRatio(action, "#141414")
        ? "#FFFFFF"
        : "#141414",
    "--color-btn-bg": btnBg,
    "--color-btn-hover": btnHover,
    "--color-btn-elevated": btnElevated,
    "--color-btn-elevated-hover": btnElevatedHover,
    "--color-btn-rim": dark ? "#ffffff12" : "#ffffffcc",
    "--color-danger-surface": rawDanger + (dark ? "33" : "17"),
    "--color-danger-surface-hover": rawDanger + (dark ? "4d" : "26"),
    "--color-danger-border": rawDanger + (dark ? "70" : "52"),
    "--color-danger-text": dangerText,
    "--color-disabled-bg": step(0.065),
    "--color-disabled-text": textMuted,
    "--color-stop": step(dark ? 0.22 : 0.12),
    "--color-stop-hover": step(dark ? 0.3 : 0.18),
    "--color-on-stop": fg,
    "--color-code-keyword": codeKeyword,
    "--color-code-string": codeString,
    "--color-code-number": codeNumber,
    "--color-code-type": codeType,
    "--color-code-comment": codeComment,
    "--color-code-inline-bg": codeInlineBg,
    "--color-code-inline-fg": codeInlineFg,
    "--color-code-inline-border": codeInlineBorder,
    "--color-success": success,
    "--color-warning": warning,
    "--color-danger": danger,
    "--color-diff-code-fg": diffCodeFg,
    "--color-diff-add-bg": diffAddTint + diffAddRowHex,
    "--color-diff-add-gutter-bg": diffAddTint + diffAddGutterHex,
    "--color-diff-add-gutter-fg": diffAddGutterFg,
    "--color-diff-add-sign": diffAddSign,
    "--color-diff-del-bg": diffDelTint + diffDelRowHex,
    "--color-diff-del-gutter-bg": diffDelTint + diffDelGutterHex,
    "--color-diff-del-gutter-fg": diffDelGutterFg,
    "--color-diff-del-sign": diffDelSign,
    "--color-diff-hunk-bg": diffHunkTint + diffHunkRowHex,
    "--color-diff-hunk-gutter-bg": diffHunkTint + diffHunkGutterHex,
    "--color-unread": unread,
    "--color-backdrop": dark ? "#0000008c" : "#00000038",
    "--color-selection": accent + (dark ? "38" : "29"),
    ...ansiEntries,
    "--shadow-island": dark
      ? `0 0 0 1px ${borderSubtle}, -8px 0 24px -8px rgba(0, 0, 0, 0.34)`
      : `0 0 0 1px ${borderSubtle}, -8px 0 24px -10px rgba(0, 0, 0, 0.07)`,
    "--shadow-well": `inset 0 0 0 1px ${border}`,
    "--shadow-card": dark
      ? `0 0 0 1px ${borderSubtle}, inset 0 1px 0 rgba(255, 255, 255, 0.03)`
      : `0 0 0 1px ${border}`,
    "--shadow-elevated": dark
      ? `0 0 0 1px ${border}, 0 4px 12px -2px rgba(0, 0, 0, 0.24)`
      : `0 0 0 1px ${border}, 0 4px 12px -4px rgba(0, 0, 0, 0.06)`,
    "--shadow-composer": dark
      ? `0 0 0 1px ${border}, inset 0 1px 0 rgba(255, 255, 255, 0.035), 0 6px 20px -6px rgba(0, 0, 0, 0.24)`
      : `0 0 0 1px ${border}, 0 6px 20px -8px rgba(0, 0, 0, 0.06)`,
    "--shadow-composer-focus": dark
      ? `0 0 0 1px ${composerFocusRing}, 0 0 0 1.5px ${accent}12, 0 0 8px 0 ${accent}14, inset 0 1px 0 rgba(255, 255, 255, 0.05), 0 10px 28px -6px rgba(0, 0, 0, 0.36)`
      : `0 0 0 1px ${composerFocusRing}, 0 0 0 1.5px ${accent}10, 0 0 8px 0 ${accent}0e, 0 10px 28px -8px rgba(0, 0, 0, 0.09)`,
    "--shadow-dialog": dark
      ? `0 20px 48px -12px rgba(0, 0, 0, 0.5), 0 0 0 1px ${border}`
      : `0 20px 48px -12px rgba(0, 0, 0, 0.14), 0 0 0 1px ${border}`,
    "--shadow-popover": dark
      ? `0 12px 32px -8px rgba(0, 0, 0, 0.42), 0 0 0 1px ${borderStrong}`
      : `0 12px 32px -8px rgba(0, 0, 0, 0.1), 0 0 0 1px ${border}`,
    "--focus-ring": `0 0 0 1px ${focusRing}`,
    "--focus-ring-inset": `inset 0 0 0 1px ${focusRing}`,
    "--font-ui": fonts[theme.uiFont],
    "--font-content":
      theme.contentFont === "inherit"
        ? fonts[theme.uiFont]
        : fonts[theme.contentFont],
    "--font-code": codeFonts[theme.codeFont],
    "--weight-ui": theme.uiWeight,
    "--weight-content": theme.contentWeight,
    "--weight-content-emphasis": theme.contentWeight === "600" ? "700" : "600",
    "--weight-code": theme.codeWeight,
  };
}

export function applyAppearance(
  settings: Appearance,
  systemDark: boolean,
): void {
  const kind = resolveTheme(settings.mode, systemDark);
  const root = document.documentElement;
  Object.entries(themeTokens(settings[kind])).forEach(([key, value]) =>
    root.style.setProperty(key, value),
  );
  root.style.colorScheme = kind;
  root.dataset.theme = kind;
  root.dataset.translucentSidebar = String(settings[kind].translucentSidebar);
  window.dispatchEvent(new Event(APPEARANCE_EVENT));
}
