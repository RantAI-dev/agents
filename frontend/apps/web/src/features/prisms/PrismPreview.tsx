import type { PrismKind } from "@rantai/api-client";
import type { ReactNode } from "react";
import { parseDeck } from "./prismModel";

/**
 * Read-only render of one version. HTML and SVG go into a script-less sandboxed iframe; every
 * other kind is shown as text through React, which escapes it.
 */
export function PrismPreview({
  kind,
  title,
  body,
}: {
  kind: PrismKind;
  title: string;
  body: string;
}) {
  if (kind === "html" || kind === "svg") {
    return <iframe className="pz-frame" sandbox="" title={`${title} preview`} srcDoc={body} />;
  }
  if (kind === "markdown") return <MarkdownView body={body} />;
  if (kind === "deck") return <DeckView body={body} />;
  return (
    <figure className="pz-code">
      <figcaption className="pz-code__cap">
        {kind === "mermaid" ? "Mermaid source" : kind === "react" ? "React component" : "Code"}
      </figcaption>
      <pre>
        <code>{body}</code>
      </pre>
    </figure>
  );
}

function DeckView({ body }: { body: string }) {
  const deck = parseDeck(body);
  if (!deck) {
    return <p className="pz-note">This deck isn't valid JSON yet. Fix it in Source.</p>;
  }
  return (
    <ol className="pz-deck" aria-label={`${deck.title} slides`}>
      {deck.slides.map((s) => (
        <li key={s.slideNumber} className="pz-slide">
          <span className="pz-slide__num">{s.slideNumber}</span>
          <h3>{s.heading}</h3>
          {s.bullets.length > 0 ? (
            <ul>
              {s.bullets.map((b) => (
                <li key={b}>{b}</li>
              ))}
            </ul>
          ) : null}
        </li>
      ))}
    </ol>
  );
}

/** A deliberately small Markdown subset: headings, lists, fenced code, paragraphs. */
export function MarkdownView({ body }: { body: string }) {
  const blocks: ReactNode[] = [];
  const lines = body.split("\n");
  let i = 0;
  let key = 0;
  while (i < lines.length) {
    const line = lines[i] ?? "";
    if (line.startsWith("```")) {
      const code: string[] = [];
      i++;
      while (i < lines.length && !(lines[i] ?? "").startsWith("```")) code.push(lines[i++] ?? "");
      i++;
      blocks.push(
        <pre key={key++} className="pz-md__code">
          <code>{code.join("\n")}</code>
        </pre>,
      );
      continue;
    }
    const heading = /^(#{1,3})\s+(.*)$/.exec(line);
    if (heading) {
      const text = heading[2] ?? "";
      const level = heading[1]?.length ?? 1;
      blocks.push(
        level === 1 ? (
          <h1 key={key++}>{text}</h1>
        ) : level === 2 ? (
          <h2 key={key++}>{text}</h2>
        ) : (
          <h3 key={key++}>{text}</h3>
        ),
      );
      i++;
      continue;
    }
    if (/^\s*[-*]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*[-*]\s+/.test(lines[i] ?? "")) {
        items.push((lines[i] ?? "").replace(/^\s*[-*]\s+/, ""));
        i++;
      }
      blocks.push(
        <ul key={key++}>
          {items.map((it) => (
            <li key={it}>{it}</li>
          ))}
        </ul>,
      );
      continue;
    }
    if (!line.trim()) {
      i++;
      continue;
    }
    // The first line is always consumed so a stray "#tag" can never stall the loop.
    const para: string[] = [line];
    i++;
    while (
      i < lines.length &&
      (lines[i] ?? "").trim() &&
      !/^(#|```|\s*[-*]\s)/.test(lines[i] ?? "")
    ) {
      para.push(lines[i++] ?? "");
    }
    blocks.push(<p key={key++}>{para.join(" ")}</p>);
  }
  return <article className="pz-md">{blocks}</article>;
}
