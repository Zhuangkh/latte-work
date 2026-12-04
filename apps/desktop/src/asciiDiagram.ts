/**
 * Zero-dependency 2D visual-column parser & vector SVG renderer for
 * ASCII / Unicode box-drawing architecture & flow diagrams.
 *
 * Designed specifically to handle real LLM-generated CJK + Latin diagrams:
 * - Maps East Asian wide code points to 2 visual columns so mixed CJK/ASCII
 *   coordinates align with terminal box borders.
 * - Tolerates ragged right `│` / `|` borders caused by LLM CJK width drift.
 * - Distinguishes true 2D diagrams (closed boxes or flow arrows + connectors)
 *   from plain `tree` directory listings (`├──`, `└──`).
 */

const DIAGRAM_LANGUAGES = new Set([
  "",
  "text",
  "txt",
  "plain",
  "plaintext",
  "ascii",
  "diagram",
  "art",
]);

const TOP_LEFT_CORNERS = new Set(["┌", "╔", "╭", "┏", "+"]);
const TOP_RIGHT_CORNERS = new Set(["┐", "╗", "╮", "┓", "+"]);
const BOTTOM_LEFT_CORNERS = new Set(["└", "╚", "╰", "┗", "+"]);
const BOTTOM_RIGHT_CORNERS = new Set(["┘", "╝", "╯", "┛", "+"]);

const HORIZ_CHARS = new Set([
  "─",
  "━",
  "═",
  "╌",
  "┄",
  "┈",
  "-",
  "=",
  "┬",
  "┳",
  "╦",
  "┴",
  "┻",
  "╩",
  "┼",
  "╋",
  "╬",
  "╪",
  "╫",
  "+",
]);

const VERT_CHARS = new Set([
  "│",
  "┃",
  "║",
  "╎",
  "┆",
  "┊",
  "|",
  "├",
  "┣",
  "╠",
  "┤",
  "┫",
  "╣",
  "┼",
  "╋",
  "╬",
  "╪",
  "╫",
  "+",
]);

const DOUBLE_STROKE_CHARS = new Set([
  "═",
  "║",
  "╔",
  "╗",
  "╚",
  "╝",
  "╠",
  "╣",
  "╦",
  "╩",
  "╬",
  "╪",
  "╫",
]);

const DASHED_STROKE_CHARS = new Set(["╌", "┄", "┈", "╎", "┆", "┊"]);

const ARROW_DIRS: Record<string, "up" | "down" | "left" | "right"> = {
  "▲": "up",
  "▴": "up",
  "△": "up",
  "↑": "up",
  "▼": "down",
  "▾": "down",
  "▽": "down",
  "↓": "down",
  "◄": "left",
  "◂": "left",
  "◁": "left",
  "←": "left",
  "►": "right",
  "▸": "right",
  "▷": "right",
  "→": "right",
};

const UNICODE_BOX_DRAWING_RE = /[\u2500-\u257f]/;
const UNICODE_CORNER_TOP_RIGHT_RE = /[┐╗╮┓]/;
const UNICODE_CORNER_BOTTOM_RIGHT_RE = /[┘╝╯┛]/;
const FLOW_ARROW_RE = /[▼▲◄►▾▴◂▸↓↑←→]|(?:^|[\s─━═-])>|<(?:[\s─━═-]|$)/m;

const CELL_W = 9;
const CELL_H = 22;
const PAD_X = 28;
const PAD_Y = 24;
const MAX_DIAGRAM_LINES = 260;
const MAX_DIAGRAM_COLS = 260;

export function charDisplayWidth(codePoint: number): number {
  if (codePoint <= 0x1f || (codePoint >= 0x7f && codePoint <= 0x9f)) return 0;
  // Combining marks
  if (
    (codePoint >= 0x0300 && codePoint <= 0x036f) ||
    (codePoint >= 0xfe00 && codePoint <= 0xfe0f)
  ) {
    return 0;
  }
  // Box drawing, block elements, geometric shapes, arrows, math operators stay 1 col
  if (codePoint >= 0x2190 && codePoint <= 0x25ff) return 1;
  if (
    codePoint >= 0x1100 &&
    (codePoint <= 0x115f ||
      codePoint === 0x2329 ||
      codePoint === 0x232a ||
      (codePoint >= 0x2e80 && codePoint <= 0x303e) ||
      (codePoint >= 0x3040 && codePoint <= 0xa4cf && codePoint !== 0x303f) ||
      (codePoint >= 0xac00 && codePoint <= 0xd7a3) ||
      (codePoint >= 0xf900 && codePoint <= 0xfaff) ||
      (codePoint >= 0xfe10 && codePoint <= 0xfe19) ||
      (codePoint >= 0xfe30 && codePoint <= 0xfe6f) ||
      (codePoint >= 0xff01 && codePoint <= 0xff60) ||
      (codePoint >= 0xffe0 && codePoint <= 0xffe6) ||
      (codePoint >= 0x1f300 && codePoint <= 0x1faff) ||
      (codePoint >= 0x20000 && codePoint <= 0x3fffd))
  ) {
    return 2;
  }
  return 1;
}

export function visualWidth(text: string): number {
  let width = 0;
  for (const ch of text) {
    const cp = ch.codePointAt(0) ?? 0;
    width += charDisplayWidth(cp);
  }
  return width;
}

export function isEligibleAsciiDiagramLanguage(language?: string): boolean {
  const normalized = (language ?? "").trim().toLowerCase();
  return DIAGRAM_LANGUAGES.has(normalized);
}

/**
 * Returns true when `raw` looks like a 2D box-and-connector architecture or
 * flow diagram rather than ordinary prose, logs, or `tree` directory listings.
 */
export function isAsciiDiagram(raw: string, language?: string): boolean {
  if (!isEligibleAsciiDiagramLanguage(language)) return false;
  const trimmed = raw.replace(/\r\n/g, "\n").trimEnd();
  if (!trimmed) return false;
  const lines = trimmed.split("\n");
  if (lines.length < 3 || lines.length > MAX_DIAGRAM_LINES) return false;

  // Exclude Markdown tables (`| col | col |` with `| --- |`)
  const pipeRows = lines.filter((line) => /^\s*\|.*\|\s*$/.test(line)).length;
  if (
    pipeRows >= 2 &&
    lines.some((line) => /^\s*\|[\s:-]+\|[\s|:-]*$/.test(line))
  ) {
    return false;
  }

  const hasUnicodeBox = UNICODE_BOX_DRAWING_RE.test(trimmed);
  const hasClosedUnicodeCorners =
    UNICODE_CORNER_TOP_RIGHT_RE.test(trimmed) &&
    UNICODE_CORNER_BOTTOM_RIGHT_RE.test(trimmed);
  const asciiBoxMatches = trimmed.match(/\+[-=]{2,}\+/g)?.length ?? 0;
  const hasClosedAsciiBoxes = asciiBoxMatches >= 2;
  const hasArrows = FLOW_ARROW_RE.test(trimmed);

  if (hasClosedUnicodeCorners || hasClosedAsciiBoxes) {
    return true;
  }

  // Connector lines + explicit flow arrows across multiple lines (e.g. partial/bus diagrams)
  if (hasUnicodeBox && hasArrows) {
    const boxLineCount = lines.filter((line) =>
      UNICODE_BOX_DRAWING_RE.test(line),
    ).length;
    return boxLineCount >= 2;
  }

  return false;
}

interface GridCell {
  ch: string;
  width: 1 | 2;
  startCol: number;
  continuation: boolean;
  consumed: boolean;
}

interface ParsedBox {
  topRow: number;
  bottomRow: number;
  leftCol: number;
  rightCol: number;
  doubleBorder: boolean;
  isContainer: boolean;
  containerTitle?: string;
  sections: string[][];
}

interface ParsedChip {
  row: number;
  startCol: number;
  endCol: number;
  label: string;
}

interface ParsedLabel {
  row: number;
  startCol: number;
  endCol: number;
  text: string;
}

interface LineSegment {
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  style: "solid" | "double" | "dashed";
}

interface ArrowHead {
  x: number;
  y: number;
  dir: "up" | "down" | "left" | "right";
}

export interface AsciiDiagramRenderResult {
  svg: string;
  width: number;
  height: number;
  boxCount: number;
}

function escapeXml(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function buildGrid(lines: string[]): {
  grid: GridCell[][];
  rows: number;
  cols: number;
} {
  let maxCols = 0;
  const expanded = lines.map((rawLine) => {
    let col = 0;
    const rowCells: GridCell[] = [];
    for (const ch of rawLine) {
      if (ch === "\t") {
        const spaces = 4 - (col % 4);
        for (let s = 0; s < spaces && col < MAX_DIAGRAM_COLS; s++) {
          rowCells.push({
            ch: " ",
            width: 1,
            startCol: col,
            continuation: false,
            consumed: false,
          });
          col++;
        }
        continue;
      }
      const cp = ch.codePointAt(0) ?? 32;
      const w = charDisplayWidth(cp);
      if (w === 0) continue;
      if (col + w > MAX_DIAGRAM_COLS) break;
      const width = (w === 2 ? 2 : 1) as 1 | 2;
      rowCells.push({
        ch,
        width,
        startCol: col,
        continuation: false,
        consumed: false,
      });
      if (width === 2) {
        rowCells.push({
          ch: "",
          width: 2,
          startCol: col,
          continuation: true,
          consumed: false,
        });
      }
      col += width;
    }
    if (col > maxCols) maxCols = col;
    return rowCells;
  });

  const cols = Math.max(maxCols, 1);
  for (const rowCells of expanded) {
    while (rowCells.length < cols) {
      rowCells.push({
        ch: " ",
        width: 1,
        startCol: rowCells.length,
        continuation: false,
        consumed: false,
      });
    }
  }
  return { grid: expanded, rows: expanded.length, cols };
}

function sliceGridText(
  rowCells: GridCell[],
  startCol: number,
  endColExclusive: number,
): string {
  let out = "";
  const limit = Math.min(rowCells.length, endColExclusive);
  for (let c = Math.max(0, startCol); c < limit; c++) {
    const cell = rowCells[c];
    if (!cell || cell.continuation) continue;
    out += cell.ch;
  }
  return out;
}

function isHorizBorderRun(
  rowCells: GridCell[],
  c1: number,
  c2: number,
): boolean {
  if (c2 - c1 < 3) return false;
  for (let c = c1 + 1; c < c2; c++) {
    const ch = rowCells[c]?.ch ?? " ";
    if (!HORIZ_CHARS.has(ch)) return false;
  }
  return true;
}

function extractBoxes(grid: GridCell[][]): ParsedBox[] {
  const rows = grid.length;
  const cols = grid[0]?.length ?? 0;
  interface CandidateBox {
    topRow: number;
    bottomRow: number;
    leftCol: number;
    rightCol: number;
    rowBounds: Array<{ left: number; right: number }>;
    doubleBorder: boolean;
  }

  const candidates: CandidateBox[] = [];

  for (let r1 = 0; r1 < rows - 1; r1++) {
    for (let c1 = 0; c1 < cols - 3; c1++) {
      const tl = grid[r1][c1].ch;
      if (!TOP_LEFT_CORNERS.has(tl)) continue;

      // Scan contiguous horizontal border characters on top row
      for (let c2 = c1 + 3; c2 < cols; c2++) {
        const ch = grid[r1][c2].ch;
        if (TOP_RIGHT_CORNERS.has(ch) && isHorizBorderRun(grid[r1], c1, c2)) {
          if (tl === "+" && ch !== "+") continue;
          if (tl !== "+" && ch === "+") continue;

          // Search downward for matching bottom border
          for (let r2 = r1 + 2; r2 < rows; r2++) {
            // Allow +-1 col drift on left corner and +-8 cols on right corner for CJK drift
            let matchedBottom: { bLeft: number; bRight: number } | null = null;
            for (const bLeft of [c1, c1 - 1, c1 + 1]) {
              if (bLeft < 0 || bLeft >= cols) continue;
              const bl = grid[r2][bLeft].ch;
              if (!BOTTOM_LEFT_CORNERS.has(bl)) continue;
              if ((tl === "+") !== (bl === "+")) continue;

              const minRight = Math.max(bLeft + 3, c2 - 8);
              const maxRight = Math.min(cols - 1, c2 + 8);
              for (let bRight = minRight; bRight <= maxRight; bRight++) {
                const br = grid[r2][bRight].ch;
                if (!BOTTOM_RIGHT_CORNERS.has(br)) continue;
                if ((tl === "+") !== (br === "+")) continue;
                if (isHorizBorderRun(grid[r2], bLeft, bRight)) {
                  matchedBottom = { bLeft, bRight };
                  break;
                }
              }
              if (matchedBottom) break;
            }
            if (!matchedBottom) continue;

            // Bound right-wall tolerance before any neighboring box on top/bottom rows
            let neighborLeft = cols;
            for (let scan = c2 + 1; scan < cols; scan++) {
              if (
                TOP_LEFT_CORNERS.has(grid[r1][scan].ch) ||
                BOTTOM_LEFT_CORNERS.has(grid[r2][scan].ch)
              ) {
                neighborLeft = scan;
                break;
              }
            }

            // Validate every intermediate row has left & right vertical walls
            const targetRight = Math.round((c2 + matchedBottom.bRight) / 2);
            const minSearchRight = Math.max(
              c1 + 3,
              Math.min(c2, matchedBottom.bRight) - 16,
            );
            const maxSearchRight = Math.min(
              neighborLeft - 1,
              cols - 1,
              Math.max(c2, matchedBottom.bRight) + 28,
            );
            const rowBounds: Array<{ left: number; right: number }> = [];
            let wallsValid = true;
            for (let r = r1 + 1; r < r2; r++) {
              let foundLeft = -1;
              for (const candLeft of [
                c1,
                matchedBottom.bLeft,
                c1 - 1,
                c1 + 1,
              ]) {
                if (
                  candLeft >= 0 &&
                  candLeft < cols &&
                  VERT_CHARS.has(grid[r][candLeft].ch)
                ) {
                  foundLeft = candLeft;
                  break;
                }
              }
              if (foundLeft < 0) {
                wallsValid = false;
                break;
              }

              // Search nearest to expected right border first (`delta = 0, -1, +1, ...`)
              let foundRight = -1;
              const lowerBound = Math.max(foundLeft + 3, minSearchRight);
              for (let delta = 0; delta <= 28; delta++) {
                const candidatesRight =
                  delta === 0
                    ? [c2, matchedBottom.bRight, targetRight]
                    : [targetRight - delta, targetRight + delta];
                for (const candRight of candidatesRight) {
                  if (
                    candRight >= lowerBound &&
                    candRight <= maxSearchRight &&
                    VERT_CHARS.has(grid[r][candRight].ch)
                  ) {
                    foundRight = candRight;
                    break;
                  }
                }
                if (foundRight >= 0) break;
              }
              if (foundRight < 0) {
                wallsValid = false;
                break;
              }
              rowBounds.push({ left: foundLeft, right: foundRight });
            }

            if (wallsValid) {
              const doubleBorder =
                DOUBLE_STROKE_CHARS.has(tl) ||
                DOUBLE_STROKE_CHARS.has(grid[r1][c1 + 1]?.ch ?? "");
              candidates.push({
                topRow: r1,
                bottomRow: r2,
                leftCol: Math.min(c1, matchedBottom.bLeft),
                rightCol: Math.max(
                  c2,
                  matchedBottom.bRight,
                  ...rowBounds.map((b) => b.right),
                ),
                rowBounds,
                doubleBorder,
              });
              break;
            }
          }
        }
        if (!HORIZ_CHARS.has(ch)) break;
      }
    }
  }

  // Sort smallest-area first so inner boxes are claimed before enclosing containers
  candidates.sort(
    (a, b) =>
      (a.bottomRow - a.topRow) * (a.rightCol - a.leftCol) -
      (b.bottomRow - b.topRow) * (b.rightCol - b.leftCol),
  );

  const accepted: Array<CandidateBox & { parsed: ParsedBox }> = [];

  for (const cand of candidates) {
    // Reject overlapping partial matches that share border cells with an accepted box
    const overlapsBorder = accepted.some((other) => {
      const strictlyContains =
        cand.topRow < other.topRow &&
        cand.bottomRow > other.bottomRow &&
        cand.leftCol < other.leftCol &&
        cand.rightCol > other.rightCol;
      if (strictlyContains) return false;
      const rowOverlap =
        cand.topRow <= other.bottomRow && cand.bottomRow >= other.topRow;
      const colOverlap =
        cand.leftCol <= other.rightCol && cand.rightCol >= other.leftCol;
      return rowOverlap && colOverlap;
    });
    if (overlapsBorder) continue;

    const hasInnerBox = accepted.some(
      (other) =>
        cand.topRow < other.topRow &&
        cand.bottomRow > other.bottomRow &&
        cand.leftCol < other.leftCol &&
        cand.rightCol > other.rightCol,
    );

    if (hasInnerBox) {
      // Container box: consume only its perimeter walls and optional first title line
      for (let c = cand.leftCol; c <= cand.rightCol; c++) {
        if (grid[cand.topRow][c]) grid[cand.topRow][c].consumed = true;
        if (grid[cand.bottomRow][c]) grid[cand.bottomRow][c].consumed = true;
      }
      cand.rowBounds.forEach((bound, idx) => {
        const r = cand.topRow + 1 + idx;
        if (grid[r][bound.left]) grid[r][bound.left].consumed = true;
        if (grid[r][bound.right]) grid[r][bound.right].consumed = true;
      });

      let containerTitle: string | undefined;
      if (cand.rowBounds.length > 0) {
        const firstRow = cand.topRow + 1;
        const bound = cand.rowBounds[0];
        const hasUnconsumedBoxOrLine = grid[firstRow]
          .slice(bound.left + 1, bound.right)
          .some(
            (cell) =>
              cell.consumed ||
              UNICODE_BOX_DRAWING_RE.test(cell.ch) ||
              ARROW_DIRS[cell.ch] !== undefined,
          );
        if (!hasUnconsumedBoxOrLine) {
          const title = sliceGridText(
            grid[firstRow],
            bound.left + 1,
            bound.right,
          ).trim();
          if (title) {
            containerTitle = title;
            for (let c = bound.left + 1; c < bound.right; c++) {
              grid[firstRow][c].consumed = true;
            }
          }
        }
      }

      accepted.push({
        ...cand,
        parsed: {
          topRow: cand.topRow,
          bottomRow: cand.bottomRow,
          leftCol: cand.leftCol,
          rightCol: cand.rightCol,
          doubleBorder: cand.doubleBorder,
          isContainer: true,
          containerTitle,
          sections: [],
        },
      });
    } else {
      // Leaf box: extract text sections (splitting on full-width internal dividers) and consume all interior cells
      const sections: string[][] = [[]];
      cand.rowBounds.forEach((bound, idx) => {
        const r = cand.topRow + 1 + idx;
        if (isHorizBorderRun(grid[r], bound.left, bound.right)) {
          if (sections[sections.length - 1].length > 0) {
            sections.push([]);
          }
        } else {
          const rawInterior = sliceGridText(
            grid[r],
            bound.left + 1,
            bound.right,
          );
          sections[sections.length - 1].push(rawInterior);
        }
      });

      // Normalize common leading indentation inside each section while preserving bullet relative indent
      const cleanedSections = sections
        .map((secLines) => {
          const nonEmpty = secLines.filter((l) => l.trim().length > 0);
          if (nonEmpty.length === 0) return [];
          const minLead = Math.min(
            ...nonEmpty.map((l) => /^(\s*)/.exec(l)?.[1].length ?? 0),
          );
          return secLines.map((l) => l.slice(minLead).trimEnd());
        })
        .filter((sec) => sec.length > 0);

      for (let r = cand.topRow; r <= cand.bottomRow; r++) {
        const rowRight =
          r > cand.topRow && r < cand.bottomRow
            ? Math.max(
                cand.rightCol,
                cand.rowBounds[r - cand.topRow - 1]?.right ?? cand.rightCol,
              )
            : cand.rightCol;
        for (let c = cand.leftCol; c <= rowRight && c < cols; c++) {
          grid[r][c].consumed = true;
        }
      }

      accepted.push({
        ...cand,
        parsed: {
          topRow: cand.topRow,
          bottomRow: cand.bottomRow,
          leftCol: cand.leftCol,
          rightCol: cand.rightCol,
          doubleBorder: cand.doubleBorder,
          isContainer: false,
          sections: cleanedSections,
        },
      });
    }
  }

  // Render containers first (underneath), then leaf cards on top
  return accepted
    .sort((a, b) => Number(b.parsed.isContainer) - Number(a.parsed.isContainer))
    .map((item) => item.parsed);
}

interface ArmMask {
  up: boolean;
  down: boolean;
  left: boolean;
  right: boolean;
  style: "solid" | "double" | "dashed";
}

function explicitGlyphArms(ch: string): Omit<ArmMask, "style"> | null {
  switch (ch) {
    case "─":
    case "━":
    case "═":
    case "╌":
    case "┄":
    case "┈":
      return { up: false, down: false, left: true, right: true };
    case "│":
    case "┃":
    case "║":
    case "╎":
    case "┆":
    case "┊":
      return { up: true, down: true, left: false, right: false };
    case "┌":
    case "╔":
    case "╭":
    case "┏":
      return { up: false, down: true, left: false, right: true };
    case "┐":
    case "╗":
    case "╮":
    case "┓":
      return { up: false, down: true, left: true, right: false };
    case "└":
    case "╚":
    case "╰":
    case "┗":
      return { up: true, down: false, left: false, right: true };
    case "┘":
    case "╝":
    case "╯":
    case "┛":
      return { up: true, down: false, left: true, right: false };
    case "├":
    case "┣":
    case "╠":
      return { up: true, down: true, left: false, right: true };
    case "┤":
    case "┫":
    case "╣":
      return { up: true, down: true, left: true, right: false };
    case "┬":
    case "┳":
    case "╦":
      return { up: false, down: true, left: true, right: true };
    case "┴":
    case "┻":
    case "╩":
      return { up: true, down: false, left: true, right: true };
    case "┼":
    case "╋":
    case "╬":
    case "╪":
    case "╫":
      return { up: true, down: true, left: true, right: true };
    default:
      return null;
  }
}

function isBoxAt(boxes: ParsedBox[], r: number, c: number): ParsedBox | null {
  for (let i = boxes.length - 1; i >= 0; i--) {
    const b = boxes[i];
    if (b.isContainer) continue;
    if (
      r >= b.topRow &&
      r <= b.bottomRow &&
      c >= b.leftCol &&
      c <= b.rightCol
    ) {
      return b;
    }
  }
  return null;
}

function extractConnectorsAndLabels(
  grid: GridCell[][],
  boxes: ParsedBox[],
): {
  segments: LineSegment[];
  arrows: ArrowHead[];
  chips: ParsedChip[];
  labels: ParsedLabel[];
} {
  const rows = grid.length;
  const cols = grid[0]?.length ?? 0;
  const segments: LineSegment[] = [];
  const arrows: ArrowHead[] = [];
  const chips: ParsedChip[] = [];
  const labels: ParsedLabel[] = [];

  const isAsciiWire = (r: number, c: number): boolean => {
    if (r < 0 || r >= rows || c < 0 || c >= cols) return false;
    const cell = grid[r][c];
    if (cell.consumed || cell.continuation) return false;
    const ch = cell.ch;
    if (explicitGlyphArms(ch) !== null || ARROW_DIRS[ch] !== undefined) {
      return true;
    }
    if (ch === "-" || ch === "=") {
      const left = c > 0 ? grid[r][c - 1].ch : "";
      const right = c + 1 < cols ? grid[r][c + 1].ch : "";
      return (
        HORIZ_CHARS.has(left) ||
        HORIZ_CHARS.has(right) ||
        left === "+" ||
        right === "+" ||
        left === "<" ||
        right === ">" ||
        ARROW_DIRS[left] !== undefined ||
        ARROW_DIRS[right] !== undefined ||
        isBoxAt(boxes, r, c - 1) !== null ||
        isBoxAt(boxes, r, c + 1) !== null
      );
    }
    if (ch === "|") {
      const up = r > 0 ? grid[r - 1][c].ch : "";
      const down = r + 1 < rows ? grid[r + 1][c].ch : "";
      return (
        VERT_CHARS.has(up) ||
        VERT_CHARS.has(down) ||
        ARROW_DIRS[up] !== undefined ||
        ARROW_DIRS[down] !== undefined ||
        isBoxAt(boxes, r - 1, c) !== null ||
        isBoxAt(boxes, r + 1, c) !== null
      );
    }
    if (ch === "+") {
      return (
        isAsciiWire(r - 1, c) ||
        isAsciiWire(r + 1, c) ||
        isAsciiWire(r, c - 1) ||
        isAsciiWire(r, c + 1)
      );
    }
    if (ch === ">" && c > 0) {
      const left = grid[r][c - 1].ch;
      return left === "-" || left === "=" || left === "─" || left === "═";
    }
    if (ch === "<" && c + 1 < cols) {
      const right = grid[r][c + 1].ch;
      return right === "-" || right === "=" || right === "─" || right === "═";
    }
    return false;
  };

  const cx = (col: number) => PAD_X + col * CELL_W + CELL_W / 2;
  const cy = (row: number) => PAD_Y + row * CELL_H + CELL_H / 2;
  const boxTopY = (b: ParsedBox) => PAD_Y + b.topRow * CELL_H + 3;
  const boxBottomY = (b: ParsedBox) => PAD_Y + (b.bottomRow + 1) * CELL_H - 3;
  const boxLeftX = (b: ParsedBox) => PAD_X + b.leftCol * CELL_W + 2;
  const boxRightX = (b: ParsedBox) => PAD_X + (b.rightCol + 1) * CELL_W - 2;

  for (let r = 0; r < rows; r++) {
    for (let c = 0; c < cols; c++) {
      const cell = grid[r][c];
      if (cell.consumed || cell.continuation) continue;
      if (!isAsciiWire(r, c)) continue;

      const ch = cell.ch;
      cell.consumed = true;

      const arrowDir =
        ARROW_DIRS[ch] ?? (ch === ">" ? "right" : ch === "<" ? "left" : null);
      if (arrowDir) {
        const x = cx(c);
        const y = cy(r);
        arrows.push({ x, y, dir: arrowDir });
        // Connect arrow base to incoming wire or adjacent box edge
        if (arrowDir === "down") {
          const upBox = isBoxAt(boxes, r - 1, c);
          if (upBox) {
            segments.push({
              x1: x,
              y1: boxBottomY(upBox),
              x2: x,
              y2: y - 3,
              style: "solid",
            });
          } else if (r > 0 && grid[r - 1][c]) {
            segments.push({
              x1: x,
              y1: PAD_Y + r * CELL_H,
              x2: x,
              y2: y - 3,
              style: "solid",
            });
          }
        } else if (arrowDir === "up") {
          const downBox = isBoxAt(boxes, r + 1, c);
          if (downBox) {
            segments.push({
              x1: x,
              y1: boxTopY(downBox),
              x2: x,
              y2: y + 3,
              style: "solid",
            });
          } else if (r + 1 < rows) {
            segments.push({
              x1: x,
              y1: PAD_Y + (r + 1) * CELL_H,
              x2: x,
              y2: y + 3,
              style: "solid",
            });
          }
        } else if (arrowDir === "right") {
          const leftBox = isBoxAt(boxes, r, c - 1);
          segments.push({
            x1: leftBox ? boxRightX(leftBox) : PAD_X + c * CELL_W,
            y1: y,
            x2: x - 3,
            y2: y,
            style: "solid",
          });
        } else if (arrowDir === "left") {
          const rightBox = isBoxAt(boxes, r, c + 1);
          segments.push({
            x1: rightBox ? boxLeftX(rightBox) : PAD_X + (c + 1) * CELL_W,
            y1: y,
            x2: x + 3,
            y2: y,
            style: "solid",
          });
        }
        continue;
      }

      const style: "solid" | "double" | "dashed" =
        DOUBLE_STROKE_CHARS.has(ch) || ch === "="
          ? "double"
          : DASHED_STROKE_CHARS.has(ch)
            ? "dashed"
            : "solid";

      const explicit = explicitGlyphArms(ch);
      const arms = explicit ?? {
        up:
          ch === "|" ||
          (ch === "+" &&
            (VERT_CHARS.has(grid[r - 1]?.[c]?.ch ?? "") ||
              isBoxAt(boxes, r - 1, c) !== null)),
        down:
          ch === "|" ||
          (ch === "+" &&
            (VERT_CHARS.has(grid[r + 1]?.[c]?.ch ?? "") ||
              ARROW_DIRS[grid[r + 1]?.[c]?.ch ?? ""] !== undefined ||
              isBoxAt(boxes, r + 1, c) !== null)),
        left:
          ch === "-" ||
          ch === "=" ||
          (ch === "+" &&
            (HORIZ_CHARS.has(grid[r]?.[c - 1]?.ch ?? "") ||
              isBoxAt(boxes, r, c - 1) !== null)),
        right:
          ch === "-" ||
          ch === "=" ||
          (ch === "+" &&
            (HORIZ_CHARS.has(grid[r]?.[c + 1]?.ch ?? "") ||
              grid[r]?.[c + 1]?.ch === ">" ||
              isBoxAt(boxes, r, c + 1) !== null)),
      };

      const x = cx(c);
      const y = cy(r);
      if (arms.up) {
        const upBox = isBoxAt(boxes, r - 1, c);
        segments.push({
          x1: x,
          y1: upBox ? boxBottomY(upBox) : PAD_Y + r * CELL_H,
          x2: x,
          y2: y,
          style: style === "double" && ch === "╪" ? "solid" : style,
        });
      }
      if (arms.down) {
        const downBox = isBoxAt(boxes, r + 1, c);
        segments.push({
          x1: x,
          y1: y,
          x2: x,
          y2: downBox ? boxTopY(downBox) : PAD_Y + (r + 1) * CELL_H,
          style: style === "double" && ch === "╪" ? "solid" : style,
        });
      }
      if (arms.left) {
        const leftBox = isBoxAt(boxes, r, c - 1);
        segments.push({
          x1: leftBox ? boxRightX(leftBox) : PAD_X + c * CELL_W,
          y1: y,
          x2: x,
          y2: y,
          style: style === "double" && ch === "╫" ? "solid" : style,
        });
      }
      if (arms.right) {
        const rightBox = isBoxAt(boxes, r, c + 1);
        segments.push({
          x1: x,
          y1: y,
          x2: rightBox ? boxLeftX(rightBox) : PAD_X + (c + 1) * CELL_W,
          y2: y,
          style: style === "double" && ch === "╫" ? "solid" : style,
        });
      }
    }
  }

  // Extract standalone `[Node]` chips and free text labels on unconsumed cells
  for (let r = 0; r < rows; r++) {
    let c = 0;
    while (c < cols) {
      const cell = grid[r][c];
      if (cell.consumed || cell.continuation || cell.ch === " ") {
        c++;
        continue;
      }

      // Check for `[Node Label]` chip
      if (
        cell.ch === "[" &&
        (c === 0 || grid[r][c - 1].ch === " " || grid[r][c - 1].consumed)
      ) {
        let closeCol = -1;
        for (let k = c + 1; k < Math.min(cols, c + 40); k++) {
          if (grid[r][k].consumed) break;
          if (grid[r][k].ch === "[") break;
          if (grid[r][k].ch === "]") {
            closeCol = k;
            break;
          }
        }
        if (
          closeCol > c + 2 &&
          (closeCol + 1 >= cols ||
            grid[r][closeCol + 1].ch === " " ||
            grid[r][closeCol + 1].consumed)
        ) {
          const inner = sliceGridText(grid[r], c + 1, closeCol).trim();
          if (inner.length > 0) {
            for (let k = c; k <= closeCol; k++) grid[r][k].consumed = true;
            chips.push({
              row: r,
              startCol: c,
              endCol: closeCol + 1,
              label: inner,
            });
            c = closeCol + 1;
            continue;
          }
        }
      }

      // Collect contiguous text run until `>= 2` consecutive spaces or a consumed cell
      const startCol = c;
      let endCol = c;
      while (c < cols && !grid[r][c].consumed) {
        if (grid[r][c].continuation) {
          endCol = c + 1;
          c++;
          continue;
        }
        if (grid[r][c].ch === " ") {
          if (
            c + 1 >= cols ||
            grid[r][c + 1].consumed ||
            grid[r][c + 1].ch === " "
          ) {
            break;
          }
          // Stop before a new `[Chip]` token separated by single space
          if (grid[r][c + 1].ch === "[") {
            break;
          }
        }
        endCol = c + 1;
        c++;
      }

      const text = sliceGridText(grid[r], startCol, endCol).trim();
      for (let k = startCol; k < endCol; k++) grid[r][k].consumed = true;
      if (text) {
        labels.push({ row: r, startCol, endCol, text });
      }
    }
  }

  return { segments, arrows, chips, labels };
}

function mergeCollinearSegments(segments: LineSegment[]): LineSegment[] {
  const horiz = segments
    .filter((s) => Math.abs(s.y1 - s.y2) < 0.01 && Math.abs(s.x2 - s.x1) > 0.01)
    .map((s) => ({
      ...s,
      x1: Math.min(s.x1, s.x2),
      x2: Math.max(s.x1, s.x2),
    }))
    .sort((a, b) => a.y1 - b.y1 || a.x1 - b.x1);

  const vert = segments
    .filter((s) => Math.abs(s.x1 - s.x2) < 0.01 && Math.abs(s.y2 - s.y1) > 0.01)
    .map((s) => ({
      ...s,
      y1: Math.min(s.y1, s.y2),
      y2: Math.max(s.y1, s.y2),
    }))
    .sort((a, b) => a.x1 - b.x1 || a.y1 - b.y1);

  const merged: LineSegment[] = [];
  for (const seg of horiz) {
    const prev = merged.at(-1);
    if (
      prev &&
      Math.abs(prev.y1 - seg.y1) < 0.01 &&
      prev.style === seg.style &&
      seg.x1 <= prev.x2 + 0.5
    ) {
      prev.x2 = Math.max(prev.x2, seg.x2);
    } else {
      merged.push({ ...seg });
    }
  }
  const horizCount = merged.length;
  for (const seg of vert) {
    const prev = merged.length > horizCount ? merged.at(-1) : undefined;
    if (
      prev &&
      Math.abs(prev.x1 - seg.x1) < 0.01 &&
      prev.style === seg.style &&
      seg.y1 <= prev.y2 + 0.5
    ) {
      prev.y2 = Math.max(prev.y2, seg.y2);
    } else {
      merged.push({ ...seg });
    }
  }
  return merged;
}

export function renderAsciiDiagramSvg(raw: string): AsciiDiagramRenderResult {
  const normalized = raw.replace(/\r\n/g, "\n").replace(/\n+$/, "");
  const lines = normalized.split("\n").slice(0, MAX_DIAGRAM_LINES);
  const { grid, rows, cols } = buildGrid(lines);
  const boxes = extractBoxes(grid);
  const { segments, arrows, chips, labels } = extractConnectorsAndLabels(
    grid,
    boxes,
  );
  const mergedSegments = mergeCollinearSegments(segments);

  const width = Math.ceil(PAD_X * 2 + cols * CELL_W);
  const height = Math.ceil(PAD_Y * 2 + rows * CELL_H);

  const svgParts: string[] = [];
  svgParts.push(
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}" role="img" aria-label="架构画板视图">`,
  );
  svgParts.push(`<style>
    .dg-container {
      fill: color-mix(in srgb, var(--color-primary, #7ca6f2) 5%, var(--color-surface, #181818));
      stroke: var(--color-border-strong, #303030);
      stroke-width: 1.25;
      stroke-dasharray: 5 4;
    }
    .dg-container-title {
      fill: var(--color-text-secondary, #b5b5b5);
      font: 600 12px/1.4 var(--font-ui, sans-serif);
    }
    .dg-card {
      fill: var(--color-card, #181818);
      stroke: color-mix(in srgb, var(--color-primary, #7ca6f2) 34%, var(--color-border-strong, #303030));
      stroke-width: 1.35;
    }
    .dg-card--double {
      stroke: color-mix(in srgb, var(--color-primary, #7ca6f2) 62%, var(--color-border-strong, #303030));
      stroke-width: 1.8;
    }
    .dg-card-header-band {
      fill: color-mix(in srgb, var(--color-primary, #7ca6f2) 9%, transparent);
    }
    .dg-divider {
      stroke: var(--color-border, #272727);
      stroke-width: 1;
    }
    .dg-title {
      fill: var(--color-text, #f2f2f2);
      font: 600 12.5px/1.45 var(--font-code, monospace);
    }
    .dg-body {
      fill: var(--color-text-secondary, #b5b5b5);
      font: 400 12px/1.45 var(--font-code, monospace);
    }
    .dg-wire {
      stroke: color-mix(in srgb, var(--color-primary, #7ca6f2) 55%, var(--color-text-muted, #878787));
      stroke-width: 1.5;
      stroke-linecap: round;
    }
    .dg-wire--dashed {
      stroke-dasharray: 4 3;
    }
    .dg-arrow {
      fill: color-mix(in srgb, var(--color-primary, #7ca6f2) 70%, var(--color-text-secondary, #b5b5b5));
    }
    .dg-chip {
      fill: color-mix(in srgb, var(--color-primary, #7ca6f2) 11%, var(--color-surface, #181818));
      stroke: color-mix(in srgb, var(--color-primary, #7ca6f2) 38%, var(--color-border, #272727));
      stroke-width: 1.15;
    }
    .dg-chip-text {
      fill: var(--color-text, #f2f2f2);
      font: 500 11.5px/1 var(--font-code, monospace);
    }
    .dg-label {
      fill: var(--color-text-secondary, #b5b5b5);
      font: 400 12px/1.4 var(--font-code, monospace);
    }
  </style>`);

  // 1. Containers & Leaf Cards
  for (const box of boxes) {
    const x = PAD_X + box.leftCol * CELL_W + 2;
    const y = PAD_Y + box.topRow * CELL_H + 3;
    const naturalW = (box.rightCol - box.leftCol + 1) * CELL_W - 4;
    const h = (box.bottomRow - box.topRow + 1) * CELL_H - 6;

    if (box.isContainer) {
      svgParts.push(
        `<rect class="dg-container" x="${x}" y="${y}" width="${naturalW}" height="${h}" rx="10" />`,
      );
      if (box.containerTitle) {
        svgParts.push(
          `<text class="dg-container-title" x="${x + 14}" y="${y + 20}">${escapeXml(box.containerTitle)}</text>`,
        );
      }
      continue;
    }

    const allLines = box.sections.flat();
    const w = naturalW;
    const cardClass = box.doubleBorder ? "dg-card dg-card--double" : "dg-card";
    svgParts.push(
      `<rect class="${cardClass}" x="${x}" y="${y}" width="${w}" height="${h}" rx="8" />`,
    );

    const isMultiLineCard = allLines.length >= 2;
    const firstLine = allLines[0]?.trim() ?? "";
    const hasTitleRow =
      isMultiLineCard && firstLine.length > 0 && !/^[-*•·\d]/.test(firstLine);

    if (hasTitleRow && box.sections.length === 1) {
      svgParts.push(
        `<path class="dg-card-header-band" d="M${x + 8},${y} h${w - 16} a8,8 0 0 1 8,8 v22 h-${w} v-22 a8,8 0 0 1 8,-8 z" />`,
      );
    }

    // Vertically distribute lines cleanly inside card height
    const totalRows =
      allLines.length + Math.max(0, box.sections.length - 1) * 0.6;
    const lineStep =
      totalRows > 0
        ? Math.min(21, Math.max(15, (h - 14) / Math.max(totalRows, 1)))
        : 18;
    const blockHeight = totalRows * lineStep;
    let cursorY = y + Math.max(18, (h - blockHeight) / 2 + lineStep * 0.74);

    box.sections.forEach((sec, secIdx) => {
      if (secIdx > 0) {
        const divY = cursorY - lineStep * 0.52;
        svgParts.push(
          `<line class="dg-divider" x1="${x + 1}" y1="${divY}" x2="${x + w - 1}" y2="${divY}" />`,
        );
        cursorY += lineStep * 0.6;
      }
      sec.forEach((line, lineIdx) => {
        const trimmed = line.trim();
        if (trimmed) {
          const isHeader =
            secIdx === 0 &&
            lineIdx === 0 &&
            (hasTitleRow || allLines.length === 1);
          const singleCentered =
            allLines.length === 1 ||
            (isHeader &&
              !sec.slice(1).some((l) => /^[-*•]/.test(l.trim())) &&
              sec.length === 1);
          if (singleCentered) {
            svgParts.push(
              `<text class="${isHeader ? "dg-title" : "dg-body"}" x="${x + w / 2}" y="${cursorY}" text-anchor="middle">${escapeXml(trimmed)}</text>`,
            );
          } else if (isHeader) {
            svgParts.push(
              `<text class="dg-title" x="${x + w / 2}" y="${cursorY}" text-anchor="middle">${escapeXml(trimmed)}</text>`,
            );
          } else {
            svgParts.push(
              `<text class="dg-body" x="${x + 14}" y="${cursorY}" xml:space="preserve">${escapeXml(line)}</text>`,
            );
          }
        }
        cursorY += lineStep;
      });
    });
  }

  // 2. Connectors & Double-Line Buses
  for (const seg of mergedSegments) {
    if (seg.style === "double") {
      const isHoriz = Math.abs(seg.y1 - seg.y2) < 0.01;
      const dx = isHoriz ? 0 : 2;
      const dy = isHoriz ? 2 : 0;
      svgParts.push(
        `<line class="dg-wire" x1="${seg.x1 - dx}" y1="${seg.y1 - dy}" x2="${seg.x2 - dx}" y2="${seg.y2 - dy}" />`,
      );
      svgParts.push(
        `<line class="dg-wire" x1="${seg.x1 + dx}" y1="${seg.y1 + dy}" x2="${seg.x2 + dx}" y2="${seg.y2 + dy}" />`,
      );
    } else {
      const cls =
        seg.style === "dashed" ? "dg-wire dg-wire--dashed" : "dg-wire";
      svgParts.push(
        `<line class="${cls}" x1="${seg.x1}" y1="${seg.y1}" x2="${seg.x2}" y2="${seg.y2}" />`,
      );
    }
  }

  // 3. Arrowheads
  for (const arrow of arrows) {
    const { x, y, dir } = arrow;
    let points = "";
    if (dir === "down") {
      points = `${x},${y + 4.5} ${x - 4.5},${y - 4} ${x + 4.5},${y - 4}`;
    } else if (dir === "up") {
      points = `${x},${y - 4.5} ${x - 4.5},${y + 4} ${x + 4.5},${y + 4}`;
    } else if (dir === "right") {
      points = `${x + 4.5},${y} ${x - 4},${y - 4.5} ${x - 4},${y + 4.5}`;
    } else {
      points = `${x - 4.5},${y} ${x + 4},${y - 4.5} ${x + 4},${y + 4.5}`;
    }
    svgParts.push(`<polygon class="dg-arrow" points="${points}" />`);
  }

  // 4. Bracketed Node Chips (`[Storage Node 1]`)
  for (const chip of chips) {
    const x = PAD_X + chip.startCol * CELL_W + 1;
    const y = PAD_Y + chip.row * CELL_H + 2;
    const w = Math.max(
      (chip.endCol - chip.startCol) * CELL_W - 2,
      visualWidth(chip.label) * CELL_W + 14,
    );
    const h = CELL_H - 4;
    svgParts.push(
      `<rect class="dg-chip" x="${x}" y="${y}" width="${w}" height="${h}" rx="5" />`,
    );
    svgParts.push(
      `<text class="dg-chip-text" x="${x + w / 2}" y="${y + h / 2 + 4}" text-anchor="middle">${escapeXml(chip.label)}</text>`,
    );
  }

  // 5. Free Labels & Annotations
  for (const lbl of labels) {
    const x = PAD_X + lbl.startCol * CELL_W;
    const y = PAD_Y + lbl.row * CELL_H + CELL_H * 0.72;
    svgParts.push(
      `<text class="dg-label" x="${x}" y="${y}" xml:space="preserve">${escapeXml(lbl.text)}</text>`,
    );
  }

  svgParts.push(`</svg>`);

  return {
    svg: svgParts.join(""),
    width,
    height,
    boxCount: boxes.length,
  };
}
