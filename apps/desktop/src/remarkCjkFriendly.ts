import remarkGfm from "remark-gfm";

/**
 * Shared `[remarkGfm, { singleTilde: false }]` tuple so range expressions like
 * `` `FC-045`~`FC-066` `` or `10~20ms` never turn into accidental `<del>` spans,
 * while preserving explicit `~~strikethrough~~` syntax.
 */
export const REMARK_GFM_PLUGIN: [typeof remarkGfm, { singleTilde: false }] = [
  remarkGfm,
  { singleTilde: false },
];

const UNICODE_WHITESPACE_RE = /\s/;
const UNICODE_PUNCTUATION_OR_SYMBOL_RE = /\p{P}|\p{S}/u;

type Code = number | null;

interface Point {
  line: number;
  column: number;
  offset: number;
  _index: number;
  _bufferIndex: number;
}

interface Token {
  type: string;
  start: Point;
  end: Point;
  _open?: boolean;
  _close?: boolean;
}

type MicromarkEvent = ["enter" | "exit", Token, TokenizeContext];

type State = (code: Code) => State | void;

interface Effects {
  enter: (type: string) => Token;
  exit: (type: string) => Token;
  consume: (code: Code) => void;
}

interface ResolverConstruct {
  resolveAll?: (
    events: MicromarkEvent[],
    context: TokenizeContext,
  ) => MicromarkEvent[];
}

interface TokenizeContext {
  previous: Code;
  sliceSerialize: (token: Token) => string;
  parser: {
    constructs: {
      attentionMarkers: { null: number[] };
      insideSpan: { null: ResolverConstruct[] };
    };
  };
}

function classifyCharacter(code: Code): 1 | 2 | undefined {
  if (
    code === null ||
    code < 0 ||
    code === 32 ||
    (code >= 0 && UNICODE_WHITESPACE_RE.test(String.fromCharCode(code)))
  ) {
    return 1;
  }
  if (
    code >= 0 &&
    UNICODE_PUNCTUATION_OR_SYMBOL_RE.test(String.fromCharCode(code))
  ) {
    return 2;
  }
  return undefined;
}

/**
 * CJK ideographs, Kana, Hangul, Bopomofo, and CJK punctuation/fullwidth forms
 * (excluding U+3000 ideographic space, which `classifyCharacter` classifies as
 * whitespace `1`).
 */
function isCjkCode(code: Code): boolean {
  if (code === null || code < 0x2e80) return false;
  return (
    (code >= 0x2e80 && code <= 0x2fff) ||
    (code >= 0x3001 && code <= 0x30ff) ||
    (code >= 0x3100 && code <= 0x31ff) ||
    (code >= 0x3400 && code <= 0x4dbf) ||
    (code >= 0x4e00 && code <= 0x9fff) ||
    (code >= 0xac00 && code <= 0xd7af) ||
    (code >= 0xf900 && code <= 0xfaff) ||
    (code >= 0xfe30 && code <= 0xfe4f) ||
    (code >= 0xff01 && code <= 0xff60) ||
    (code >= 0xff61 && code <= 0xffdc)
  );
}

/**
 * Unambiguous CJK fullwidth / ideographic punctuation plus typographic quotes,
 * dashes, and ellipses commonly emitted by Chinese IMEs and LLMs.
 */
function isCjkPunctuationCode(code: Code): boolean {
  if (code === null || code < 0x2014) return false;
  return (
    code === 0x2014 ||
    (code >= 0x2018 && code <= 0x201d) ||
    code === 0x2026 ||
    (code >= 0x3001 && code <= 0x303f) ||
    (code >= 0xfe30 && code <= 0xfe4f) ||
    (code >= 0xff01 && code <= 0xff0f) ||
    (code >= 0xff1a && code <= 0xff20) ||
    (code >= 0xff3b && code <= 0xff40) ||
    (code >= 0xff5b && code <= 0xff65)
  );
}

function spliceEvents(
  list: MicromarkEvent[],
  start: number,
  remove: number,
  items: MicromarkEvent[],
): void {
  const chunkSize = 16_384;
  if (items.length <= chunkSize) {
    list.splice(start, remove, ...items);
    return;
  }
  if (remove > 0) {
    list.splice(start, remove);
  }
  for (let offset = 0; offset < items.length; offset += chunkSize) {
    list.splice(start + offset, 0, ...items.slice(offset, offset + chunkSize));
  }
}

function runResolvers(
  constructs: readonly ResolverConstruct[],
  events: MicromarkEvent[],
  context: TokenizeContext,
): MicromarkEvent[] {
  const called: Array<NonNullable<ResolverConstruct["resolveAll"]>> = [];
  let current = events;
  for (const construct of constructs) {
    const resolve = construct.resolveAll;
    if (resolve && !called.includes(resolve)) {
      current = resolve(current, context);
      called.push(resolve);
    }
  }
  return current;
}

function movePoint(point: Point, offset: number): void {
  point.column += offset;
  point.offset += offset;
  point._bufferIndex += offset;
}

function resolveAllAttention(
  events: MicromarkEvent[],
  context: TokenizeContext,
): MicromarkEvent[] {
  let index = -1;
  while (++index < events.length) {
    if (
      events[index][0] === "enter" &&
      events[index][1].type === "attentionSequence" &&
      events[index][1]._close
    ) {
      let open = index;
      while (open--) {
        if (
          events[open][0] === "exit" &&
          events[open][1].type === "attentionSequence" &&
          events[open][1]._open &&
          context.sliceSerialize(events[open][1]).charCodeAt(0) ===
            context.sliceSerialize(events[index][1]).charCodeAt(0)
        ) {
          const openLen =
            events[open][1].end.offset - events[open][1].start.offset;
          const closeLen =
            events[index][1].end.offset - events[index][1].start.offset;
          if (
            (events[open][1]._close || events[index][1]._open) &&
            closeLen % 3 !== 0 &&
            (openLen + closeLen) % 3 === 0
          ) {
            continue;
          }

          const use = openLen > 1 && closeLen > 1 ? 2 : 1;
          const start: Point = { ...events[open][1].end };
          const end: Point = { ...events[index][1].start };
          movePoint(start, -use);
          movePoint(end, use);

          const openingSequence: Token = {
            type: use > 1 ? "strongSequence" : "emphasisSequence",
            start,
            end: { ...events[open][1].end },
          };
          const closingSequence: Token = {
            type: use > 1 ? "strongSequence" : "emphasisSequence",
            start: { ...events[index][1].start },
            end,
          };
          const text: Token = {
            type: use > 1 ? "strongText" : "emphasisText",
            start: { ...events[open][1].end },
            end: { ...events[index][1].start },
          };
          const group: Token = {
            type: use > 1 ? "strong" : "emphasis",
            start: { ...openingSequence.start },
            end: { ...closingSequence.end },
          };

          events[open][1].end = { ...openingSequence.start };
          events[index][1].start = { ...closingSequence.end };

          const nextEvents: MicromarkEvent[] = [];
          if (events[open][1].end.offset - events[open][1].start.offset > 0) {
            nextEvents.push(
              ["enter", events[open][1], context],
              ["exit", events[open][1], context],
            );
          }

          nextEvents.push(
            ["enter", group, context],
            ["enter", openingSequence, context],
            ["exit", openingSequence, context],
            ["enter", text, context],
          );

          const inner = runResolvers(
            context.parser.constructs.insideSpan.null,
            events.slice(open + 1, index),
            context,
          );
          spliceEvents(nextEvents, nextEvents.length, 0, inner);

          nextEvents.push(
            ["exit", text, context],
            ["enter", closingSequence, context],
            ["exit", closingSequence, context],
            ["exit", group, context],
          );

          let trailingOffset = 0;
          if (events[index][1].end.offset - events[index][1].start.offset > 0) {
            trailingOffset = 2;
            nextEvents.push(
              ["enter", events[index][1], context],
              ["exit", events[index][1], context],
            );
          }

          spliceEvents(events, open - 1, index - open + 3, nextEvents);
          index = open + nextEvents.length - trailingOffset - 2;
          break;
        }
      }
    }
  }

  for (let i = 0; i < events.length; i++) {
    if (events[i][1].type === "attentionSequence") {
      events[i][1].type = "data";
    }
  }
  return events;
}

const cjkAttentionConstruct = {
  name: "cjkAttention",
  resolveAll: resolveAllAttention,
  tokenize(this: TokenizeContext, effects: Effects, ok: State): State {
    const attentionMarkers = this.parser.constructs.attentionMarkers.null;
    const previous = this.previous;
    const before = classifyCharacter(previous);
    let marker: number;
    return start;

    function start(code: Code): State | void {
      marker = code as number;
      effects.enter("attentionSequence");
      return inside(code);
    }

    function inside(code: Code): State | void {
      if (code === marker) {
        effects.consume(code);
        return inside;
      }
      const token = effects.exit("attentionSequence");
      const after = classifyCharacter(code);

      // CommonMark CJK-friendly flanking relaxation for `*` / `**`:
      // allow punctuation-adjacent delimiters when the opposite side is CJK
      // (`**故障：**全作业`, `**25%**的提升`, `见**(注)**`) or when the
      // punctuation itself is CJK fullwidth/typographic (`**故障：**Chat`).
      const cjkOpen =
        marker === 42 &&
        after === 2 &&
        (isCjkCode(previous) || isCjkPunctuationCode(code));
      const cjkClose =
        marker === 42 &&
        before === 2 &&
        (isCjkCode(code) || isCjkPunctuationCode(previous));

      const open =
        !after ||
        (after === 2 && Boolean(before)) ||
        (code !== null && attentionMarkers.includes(code)) ||
        cjkOpen;
      const close =
        !before ||
        (before === 2 && Boolean(after)) ||
        (previous !== null && attentionMarkers.includes(previous)) ||
        cjkClose;

      token._open = Boolean(marker === 42 ? open : open && (before || !close));
      token._close = Boolean(marker === 42 ? close : close && (after || !open));
      return ok(code);
    }
  },
};

/**
 * Remark syntax plugin replacing CommonMark's strict ASCII-biased `attention`
 * flanking check with CJK-friendly `*` / `**` flanking rules while preserving
 * underscore intraword safety and zero-character-mutation DOM `textContent`.
 */
export function remarkCjkFriendlyAttention(this: {
  data: () => unknown;
}): undefined {
  const data = this.data() as { micromarkExtensions?: unknown[] };
  const extensions =
    data.micromarkExtensions ?? (data.micromarkExtensions = []);
  extensions.push({
    disable: { null: ["attention"] },
    text: { 42: cjkAttentionConstruct, 95: cjkAttentionConstruct },
    insideSpan: { null: [cjkAttentionConstruct] },
  });
}
