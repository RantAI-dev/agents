import { Icon, cx } from "@rantai/ui";
import { type ReactNode, useEffect, useState } from "react";

/*
 * Zero-dependency Markdown for assistant output. Everything renders as React
 * elements, so model text can never become live HTML; links are kept only for
 * http(s) targets.
 */

export type RenderText = (text: string) => ReactNode;

export interface MarkdownBodyProps {
  source: string;
  /** Renders each plain-text run, e.g. to turn `[1]` into citation pills. */
  renderText?: RenderText | undefined;
  className?: string | undefined;
}

type Align = "left" | "center" | "right" | undefined;

type Block =
  | { kind: "heading"; level: 1 | 2 | 3 | 4; text: string }
  | { kind: "paragraph"; lines: string[] }
  | { kind: "code"; lang: string; code: string }
  | { kind: "quote"; blocks: Block[] }
  | { kind: "list"; ordered: boolean; start: number; items: Block[][] }
  | { kind: "table"; align: Align[]; head: string[]; rows: string[][] }
  | { kind: "rule" };

const HEADING = /^(#{1,6})\s+(.*?)\s*#*\s*$/;
const FENCE = /^\s*(```+|~~~+)\s*([^\s`]*)/;
const QUOTE = /^\s*>\s?/;
const LIST_ITEM = /^(\s*)([-*+]|\d{1,9}[.)])\s+(.*)$/;
const RULE = /^\s*([-*_])(\s*\1){2,}\s*$/;
const TABLE_SEP = /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/;
const SAFE_LANG = /^[\w+#.-]{1,32}$/;

/** Line `i`, or "" past the end; keeps index access total under noUncheckedIndexedAccess. */
function at(lines: string[], i: number): string {
  return lines[i] ?? "";
}

function isTableStart(lines: string[], i: number): boolean {
  const next = lines[i + 1];
  return (
    at(lines, i).includes("|") && next !== undefined && TABLE_SEP.test(next) && next.includes("-")
  );
}

function startsBlock(lines: string[], i: number): boolean {
  const line = at(lines, i);
  return (
    HEADING.test(line) ||
    FENCE.test(line) ||
    QUOTE.test(line) ||
    LIST_ITEM.test(line) ||
    RULE.test(line) ||
    isTableStart(lines, i)
  );
}

/** Splits a table row on unescaped pipes, dropping the outer ones. */
function splitRow(line: string): string[] {
  const cells: string[] = [];
  let cell = "";
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (ch === "\\" && line[i + 1] === "|") {
      cell += "|";
      i++;
    } else if (ch === "|") {
      cells.push(cell);
      cell = "";
    } else {
      cell += ch;
    }
  }
  cells.push(cell);
  const trimmed = line.trim();
  if (trimmed.startsWith("|")) cells.shift();
  if (trimmed.endsWith("|") && !trimmed.endsWith("\\|")) cells.pop();
  return cells.map((c) => c.trim());
}

function alignOf(cell: string): Align {
  const left = cell.startsWith(":");
  const right = cell.endsWith(":");
  if (left && right) return "center";
  if (right) return "right";
  if (left) return "left";
  return undefined;
}

export function parseBlocks(source: string): Block[] {
  const lines = source.replace(/\r\n?/g, "\n").split("\n");
  const blocks: Block[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = at(lines, i);
    if (line.trim() === "") {
      i++;
      continue;
    }
    const fence = FENCE.exec(line);
    if (fence) {
      const marker = fence[1] ?? "";
      const body: string[] = [];
      i++;
      // An unclosed fence runs to the end, so a streaming answer renders as code early.
      while (i < lines.length && !at(lines, i).trim().startsWith(marker)) body.push(at(lines, i++));
      i++;
      blocks.push({
        kind: "code",
        lang: SAFE_LANG.test(fence[2] ?? "") ? (fence[2] ?? "") : "",
        code: body.join("\n"),
      });
      continue;
    }
    const heading = HEADING.exec(line);
    if (heading) {
      const level = Math.min((heading[1] ?? "").length, 4) as 1 | 2 | 3 | 4;
      blocks.push({ kind: "heading", level, text: heading[2] ?? "" });
      i++;
      continue;
    }
    if (RULE.test(line)) {
      blocks.push({ kind: "rule" });
      i++;
      continue;
    }
    if (QUOTE.test(line)) {
      const body: string[] = [];
      while (i < lines.length && QUOTE.test(at(lines, i)))
        body.push(at(lines, i++).replace(QUOTE, ""));
      blocks.push({ kind: "quote", blocks: parseBlocks(body.join("\n")) });
      continue;
    }
    if (isTableStart(lines, i)) {
      const head = splitRow(line);
      const align = splitRow(at(lines, i + 1)).map(alignOf);
      const rows: string[][] = [];
      i += 2;
      while (i < lines.length && at(lines, i).includes("|") && at(lines, i).trim() !== "") {
        rows.push(splitRow(at(lines, i++)));
      }
      blocks.push({ kind: "table", align, head, rows });
      continue;
    }
    const item = LIST_ITEM.exec(line);
    if (item) {
      i = parseList(lines, i, item, blocks);
      continue;
    }
    const para: string[] = [];
    while (
      i < lines.length &&
      at(lines, i).trim() !== "" &&
      (para.length === 0 || !startsBlock(lines, i))
    ) {
      para.push(at(lines, i++).trim());
    }
    blocks.push({ kind: "paragraph", lines: para });
  }
  return blocks;
}

/** Collects one list; deeper-indented lines belong to the current item and parse recursively. */
function parseList(lines: string[], start: number, first: RegExpExecArray, out: Block[]): number {
  const indent = (first[1] ?? "").length;
  const ordered = /\d/.test(first[2] ?? "");
  const items: Block[][] = [];
  let i = start;
  while (i < lines.length) {
    const m = LIST_ITEM.exec(at(lines, i));
    if (!m || (m[1] ?? "").length !== indent || /\d/.test(m[2] ?? "") !== ordered) break;
    const body = [m[3] ?? ""];
    i++;
    while (i < lines.length) {
      const next = at(lines, i);
      const nextIndent = next.length - next.trimStart().length;
      if (next.trim() === "") {
        const after = lines[i + 1];
        if (after === undefined || after.length - after.trimStart().length <= indent) break;
        body.push("");
      } else if (nextIndent > indent) {
        body.push(next.slice(Math.min(nextIndent, indent + (m[2] ?? "").length + 1)));
      } else {
        break;
      }
      i++;
    }
    items.push(parseBlocks(body.join("\n")));
    if (i < lines.length && at(lines, i).trim() === "") i++;
  }
  out.push({
    kind: "list",
    ordered,
    start: ordered ? Number.parseInt(first[2] ?? "", 10) : 1,
    items,
  });
  return i;
}

/** True only for absolute http(s) URLs; `javascript:`, `data:` and relative targets are refused. */
export function safeHref(url: string): string | null {
  try {
    const parsed = new URL(url);
    return parsed.protocol === "http:" || parsed.protocol === "https:" ? parsed.href : null;
  } catch {
    return null;
  }
}

const INLINE =
  /`([^`\n]+)`|\[([^\]\n]+)\]\(([^()\s]+)\)|\*\*(.+?)\*\*|~~(.+?)~~|\*([^*\s](?:[^*\n]*[^*\s])?)\*|(?<![\w])_([^_\n]+)_(?![\w])/g;

const plain: RenderText = (text) => text;

export function renderInline(text: string, renderText: RenderText, prefix = "i"): ReactNode[] {
  const out: ReactNode[] = [];
  const re = new RegExp(INLINE.source, "g");
  let last = 0;
  let n = 0;
  const pushText = (s: string) => {
    if (s) out.push(<span key={`${prefix}t${n++}`}>{renderText(s)}</span>);
  };
  for (let m = re.exec(text); m !== null; m = re.exec(text)) {
    pushText(text.slice(last, m.index));
    last = m.index + m[0].length;
    const key = `${prefix}${n++}`;
    if (m[1] !== undefined) {
      out.push(
        <code key={key} className="rai-md__code-inline">
          {m[1]}
        </code>,
      );
    } else if (m[2] !== undefined) {
      const href = safeHref(m[3] ?? "");
      if (href) {
        out.push(
          <a key={key} href={href} target="_blank" rel="noopener noreferrer nofollow">
            {renderInline(m[2], renderText, `${key}-`)}
          </a>,
        );
      } else {
        pushText(m[0]);
      }
    } else if (m[4] !== undefined) {
      out.push(<strong key={key}>{renderInline(m[4], renderText, `${key}-`)}</strong>);
    } else if (m[5] !== undefined) {
      out.push(<del key={key}>{renderInline(m[5], renderText, `${key}-`)}</del>);
    } else {
      const inner = m[6] ?? m[7] ?? "";
      out.push(<em key={key}>{renderInline(inner, renderText, `${key}-`)}</em>);
    }
  }
  pushText(text.slice(last));
  return out;
}

/** Writes to the clipboard, resolving false when it is unavailable or refused. */
export async function copyText(
  text: string,
  clipboard: Pick<Clipboard, "writeText"> | undefined = globalThis.navigator?.clipboard,
): Promise<boolean> {
  if (!clipboard) return false;
  try {
    await clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

export function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1600);
    return () => clearTimeout(t);
  }, [copied]);
  return (
    <figure className="rai-md__pre">
      <figcaption className="rai-md__pre-head">
        <span className="rai-md__lang">{lang || "text"}</span>
        <button
          type="button"
          className="rai-md__copy"
          aria-label={copied ? "Copied" : "Copy code"}
          onClick={() => void copyText(code).then(setCopied)}
        >
          <Icon name={copied ? "check" : "copy"} size={13} />
          {copied ? "Copied" : "Copy"}
        </button>
      </figcaption>
      <pre>
        <code data-lang={lang || undefined}>{code}</code>
      </pre>
    </figure>
  );
}

/** Paragraph lines joined by <br>: chat text treats a single newline as a break. */
function renderLines(lines: string[], renderText: RenderText, key: string): ReactNode[] {
  const parts: ReactNode[] = [];
  for (const [l, line] of lines.entries()) {
    if (l > 0) parts.push(<br key={`${key}br${l}`} />);
    parts.push(...renderInline(line, renderText, `${key}-${l}-`));
  }
  return parts;
}

function renderBlocks(blocks: Block[], renderText: RenderText, prefix: string): ReactNode[] {
  const out: ReactNode[] = [];
  for (const [b, block] of blocks.entries()) {
    const key = `${prefix}${b}`;
    switch (block.kind) {
      case "heading": {
        const Tag = `h${block.level}` as const;
        out.push(<Tag key={key}>{renderInline(block.text, renderText, `${key}-`)}</Tag>);
        break;
      }
      case "paragraph":
        out.push(<p key={key}>{renderLines(block.lines, renderText, key)}</p>);
        break;
      case "code":
        out.push(<CodeBlock key={key} lang={block.lang} code={block.code} />);
        break;
      case "quote":
        out.push(
          <blockquote key={key}>{renderBlocks(block.blocks, renderText, `${key}-`)}</blockquote>,
        );
        break;
      case "rule":
        out.push(<hr key={key} />);
        break;
      case "list": {
        const items: ReactNode[] = [];
        for (const [it, body] of block.items.entries()) {
          const [lead, ...rest] = body;
          // The lead paragraph renders tight, without a <p>, like a typical chat bullet.
          const content =
            lead?.kind === "paragraph"
              ? [
                  ...renderLines(lead.lines, renderText, `${key}-${it}`),
                  ...renderBlocks(rest, renderText, `${key}-${it}-r`),
                ]
              : renderBlocks(body, renderText, `${key}-${it}-`);
          items.push(<li key={`${key}-${it}`}>{content}</li>);
        }
        out.push(
          block.ordered ? (
            <ol key={key} start={block.start === 1 ? undefined : block.start}>
              {items}
            </ol>
          ) : (
            <ul key={key}>{items}</ul>
          ),
        );
        break;
      }
      case "table": {
        const { align, head: headRow, rows: bodyRows } = block;
        const cell = (text: string, c: number, k: string, Tag: "th" | "td") => (
          <Tag key={k} style={align[c] ? { textAlign: align[c] } : undefined}>
            {renderInline(text, renderText, `${k}-`)}
          </Tag>
        );
        const head: ReactNode[] = [];
        for (const [c, text] of headRow.entries()) {
          head.push(cell(text, c, `${key}h${c}`, "th"));
        }
        const rows: ReactNode[] = [];
        for (const [r, row] of bodyRows.entries()) {
          const cells: ReactNode[] = [];
          for (let c = 0; c < headRow.length; c++) {
            cells.push(cell(row[c] ?? "", c, `${key}r${r}c${c}`, "td"));
          }
          rows.push(<tr key={`${key}r${r}`}>{cells}</tr>);
        }
        out.push(
          <div key={key} className="rai-md__table">
            <table>
              <thead>
                <tr>{head}</tr>
              </thead>
              <tbody>{rows}</tbody>
            </table>
          </div>,
        );
        break;
      }
    }
  }
  return out;
}

export function MarkdownBody({ source, renderText = plain, className }: MarkdownBodyProps) {
  return (
    <div className={cx("rai-md", className)}>
      {renderBlocks(parseBlocks(source), renderText, "b")}
    </div>
  );
}
