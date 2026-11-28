import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { MarkdownBody, copyText, parseBlocks, safeHref } from "./MarkdownBody";

const html = (source: string, renderText?: (t: string) => React.ReactNode) =>
  renderToStaticMarkup(<MarkdownBody source={source} renderText={renderText} />);

describe("MarkdownBody", () => {
  test("headings # to ####, deeper clamped to h4", () => {
    const out = html("# One\n## Two\n### Three\n#### Four\n###### Six");
    expect(out).toContain("<h1><span>One</span></h1>");
    expect(out).toContain("<h2><span>Two</span></h2>");
    expect(out).toContain("<h3><span>Three</span></h3>");
    expect(out).toContain("<h4><span>Four</span></h4>");
    expect(out).toContain("<h4><span>Six</span></h4>");
  });

  test("paragraphs split on blank lines; single newlines become <br>", () => {
    const out = html("line one\nline two\n\nnext para");
    expect(out).toContain("<p><span>line one</span><br/><span>line two</span></p>");
    expect(out).toContain("<p><span>next para</span></p>");
  });

  test("bold, italic, strikethrough and inline code", () => {
    const out = html("a **bold** b *it* c _it2_ d ~~gone~~ e `x < y`");
    expect(out).toContain("<strong><span>bold</span></strong>");
    expect(out).toContain("<em><span>it</span></em>");
    expect(out).toContain("<em><span>it2</span></em>");
    expect(out).toContain("<del><span>gone</span></del>");
    expect(out).toContain('<code class="rai-md__code-inline">x &lt; y</code>');
  });

  test("snake_case and lone asterisks stay literal", () => {
    const out = html("call my_var_name with 2 * 3");
    expect(out).not.toContain("<em>");
    expect(out).toContain("my_var_name");
  });

  test("fenced code block has a language header and copy button", () => {
    const out = html("```ts\nconst a = 1;\n<b>no</b>\n```\nafter");
    expect(out).toContain('<span class="rai-md__lang">ts</span>');
    expect(out).toContain('<code data-lang="ts">const a = 1;\n&lt;b&gt;no&lt;/b&gt;</code>');
    expect(out).toContain(">Copy</button>");
    expect(out).toContain("<p><span>after</span></p>");
    // Unknown or hostile language tags fall back to "text".
    expect(html('```"><img>\nx\n```')).toContain('<span class="rai-md__lang">text</span>');
  });

  test("an unclosed fence (mid-stream) still renders as code", () => {
    const blocks = parseBlocks("intro\n```py\nprint(1)");
    expect(blocks.at(-1)).toEqual({ kind: "code", lang: "py", code: "print(1)" });
  });

  test("bullet and ordered lists, with nesting and start number", () => {
    const out = html("- one\n* two\n  - nested\n\n3. c\n4. d");
    expect(out).toContain(
      "<ul><li><span>one</span></li><li><span>two</span><ul><li><span>nested</span></li></ul></li></ul>",
    );
    expect(out).toContain('<ol start="3"><li><span>c</span></li><li><span>d</span></li></ol>');
  });

  test("blockquotes parse their body as Markdown", () => {
    const out = html("> quoted **x**\n> more");
    expect(out).toContain(
      "<blockquote><p><span>quoted </span><strong><span>x</span></strong><br/><span>more</span></p></blockquote>",
    );
  });

  test("pipe tables with alignment and escaped pipes", () => {
    const out = html("| Name | Qty |\n|:--|--:|\n| a \\| b | 2 |\n| c |");
    expect(out).toContain('<th style="text-align:left"><span>Name</span></th>');
    expect(out).toContain('<th style="text-align:right"><span>Qty</span></th>');
    expect(out).toContain('<td style="text-align:left"><span>a | b</span></td>');
    expect(out).toContain('<td style="text-align:right"><span>2</span></td>');
    // Short rows are padded so every row has the header's width.
    expect(out).toContain(
      '<td style="text-align:left"><span>c</span></td><td style="text-align:right"></td>',
    );
  });

  test("http(s) links render as safe anchors", () => {
    const out = html("see [docs](https://rantai.dev/x?a=1)");
    expect(out).toContain(
      '<a href="https://rantai.dev/x?a=1" target="_blank" rel="noopener noreferrer nofollow"><span>docs</span></a>',
    );
  });

  test("javascript:, data: and relative links render as plain text", () => {
    for (const url of [
      "javascript:alert(1)",
      "JaVaScRiPt:alert(1)",
      "data:text/html,x",
      "/relative",
    ]) {
      const out = html(`[click](${url})`);
      expect(out).not.toContain("<a");
      expect(out).not.toContain("href");
      expect(out).toContain("click");
    }
    expect(safeHref("javascript:alert(1)")).toBeNull();
    expect(safeHref("http://example.com")).toBe("http://example.com/");
  });

  test("raw HTML in the source is escaped, never rendered", () => {
    const out = html('<img src=x onerror="alert(1)"> <script>alert(1)</script>');
    expect(out).not.toContain("<img");
    expect(out).not.toContain("<script");
    expect(out).toContain("&lt;script&gt;");
  });

  test("renderText receives plain runs inside paragraphs, lists, bold and tables", () => {
    const seen: string[] = [];
    const pills = (text: string) => {
      seen.push(text);
      return text.split(/(\[\d+\])/).map((part) =>
        /^\[\d+\]$/.test(part) ? (
          <button key={part} type="button" className="pill">
            {part.slice(1, -1)}
          </button>
        ) : (
          part
        ),
      );
    };
    const out = html(
      "Fact [1].\n\n- item [2]\n- **bold [3]**\n\n| h |\n|---|\n| cell [4] |",
      pills,
    );
    for (const n of [1, 2, 3, 4])
      expect(out).toContain(`<button type="button" class="pill">${n}</button>`);
    expect(seen).toContain("item [2]");
    // Code is never handed to renderText: citations there are literal.
    expect(html("`[9]`", pills)).not.toContain("pill");
  });
});

describe("copyText", () => {
  test("writes to the clipboard and reports success", async () => {
    const written: string[] = [];
    expect(await copyText("abc", { writeText: async (t) => void written.push(t) })).toBe(true);
    expect(written).toEqual(["abc"]);
  });

  test("reports false when the clipboard is missing or refuses", async () => {
    expect(await copyText("abc", undefined)).toBe(false);
    const refuse = async () => {
      throw new Error("denied");
    };
    expect(await copyText("abc", { writeText: refuse })).toBe(false);
  });
});
