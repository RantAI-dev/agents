# Artifact closing tags and runtime selection

[PR 62](https://github.com/RantAI-dev/agents/pull/62) working tree after `fa2db568d9ca80a73dca02ee0211fa781b8b3e97`. The merge base with `origin/main` is `3dc6aa53f7d793a0cb56e5e7adc5d65e08191fbe`. The previous review also compared `f58efef`.

Both parsers pass all 166 probes, including the 15 that failed in at least one parser at `fa2db56`. The [review results](#review-results) cover the shared fixtures, live Web prose and recovery costs. The [follow-up scope](#follow-up-scope) records the seven repairs and remaining limitations.

| Responsibility | Rust under `backend/crates/agents-sandbox/src/` | Web under `frontend/apps/web/src/features/workspace/` |
| --- | --- | --- |
| Answer boundaries, metadata and runtime | `artifact_tags.rs` | `artifactTags.ts` and `artifacts.ts` |
| Runtime inference | `artifact_tags/inference.rs` | `artifactInference.ts` |
| Markdown and outer discovery | `artifact_tags/markdown.rs` and `artifact_tags/outer.rs` | `artifactMarkdown.ts` and `artifactTags.ts` |
| Scan dispatch, tokens and recovery | `artifact_tags/close.rs` | `artifactClose.ts` and `artifactProtected.ts` |
| Lookahead after line comments | `artifact_tags/lookahead.rs` | `artifactCloseLookahead.ts` |
| Words, statements and Markdown runs | `artifact_tags/close_lex.rs` | `artifactCloseLex.ts` |
| HTML and scripts | `artifact_tags/close_html.rs` | `artifactCloseHtml.ts` |
| Raw fence classification | `artifact_tags/fences.rs` | `artifacts.ts` |

## Output and invariants

1. Both implementations must produce identical output on every shared fixture. Compare ordered boundaries by slicing the original text, since Rust offsets count UTF-8 bytes and Web offsets count UTF-16 units. Compare body, kind, language, title, slug, unnamed flag, ordinal, completeness and eligibility to save. Compare the common projection for fence fixtures. Preserve the explicit empty-tag presentation exception below.
2. A genuine close never becomes part of a body. Preserve literal markers inside protected source exactly, apart from the documented newline and wrapper transformations. Leave the following prose and the next artifact outside the span.
3. A quoted or commented opener never creates an artifact or ends lookahead. Code examples, attribute values and protected strings obey this rule even when they contain a complete example artifact. Tags do not nest.
4. A single parse of an answer of length n must take O(n) time, with at most O(n) storage including stacks, protected intervals and output. This includes malformed input, lookahead, fallback and discovery of subsequent tags. Rendering every growing streaming prefix is a separate workload.

## Precedence and outer syntax

Apply the following decisions in order.

1. Find an eligible opener in the answer. Ignore balanced quoted examples, HTML comments, Markdown spans and fences, blockquote lines (zero to three spaces then `>`), and indented code (a tab or four spaces at the start or after a blank line, continuing through indented lines). A normal heading may introduce a real artifact. Fence and block recognition starts on physical lines, never just because the previous tag ended. In prose, an apostrophe in a word cannot hide an opener. Bare prose has no implicit JS or Python language.
2. Match `<rantai-artifact` ASCII case-insensitively, followed by whitespace, `/` or `>`. A longer name fails. End the header at the first `>` outside a single- or double-quoted attribute value. A quote starts a value after `=` and optional whitespace. LF releases an unmatched quote. An immediate `/>` makes a complete empty tag. An unfinished header after a recognized name gives an incomplete empty body.
3. Select one scan from the header and raw body start. The scan is fixed before runtime inference. Track any opening wrapper fence from the body start so its end retains that role in lookahead. The wrapper itself must leave its payload visible to the chosen lexer.
4. Recognize `</rantai-artifact` ASCII case-insensitively followed by zero or more spaces, tabs, LF, CR or form feeds and then `>`. No attributes or name extensions. Match at original offsets. A protected token takes precedence over delimiters inside it. At an exposed position an artifact close outranks an ordinary markup end tag, including in JSX text. Only a line-comment candidate needs the lookahead decision below.
5. A successful structured scan wins immediately. Otherwise recover from unprotected candidates, then decide completeness. Only then normalize the body, infer the output kind and runtime, and resume outer discovery at the end of the tag.

## Scan selection

Attribute names are case insensitive. The last occurrence wins. Values may be single quoted, double quoted or bare. Attribute names start with an ASCII letter, `_` or `:` and may continue with those characters, digits, `-` or `.`. Decode `&quot;`, `&#39;`, `&lt;`, `&gt;` and finally `&amp;` for metadata. Trim and lowercase names used for selection. Use `kind` if present, otherwise `type`. For the language hint use nonblank `language`, otherwise the initial fence label. The raw-body label matcher skips leading whitespace, at least three identical backticks or tildes, then whitespace and reads letters, digits, `_`, `+` or `-`. It does not require a closing fence.

Use the first matching column in order, named kind before language hint. Within each column the rows are disjoint.

| Scan | Named kind or type | Language or fence label |
| --- | --- | --- |
| js | javascript, js, typescript, ts | javascript, js, mjs, typescript, ts |
| jsx | react, jsx, tsx | jsx, tsx |
| python | python, py | python, py |
| json | json, deck, slides, presentation | json |
| html | html, svg | html, svg |
| markdown | markdown, md, document | markdown, md |
| code | only `kind=code` or `type=code` after both columns miss | — |
| heuristic | all other misses, including mermaid and no kind | — |

An unrecognized nonblank language masks a fence for scan selection. A recognized named kind wins even if a different runtime is explicitly requested. For example, `kind=py language=js` uses Python lexical rules and a JavaScript runtime. Neither late content sniffing nor a runtime guess changes the span.

## Lexical rules inside the body

A protected interval includes its delimiters. Keep all completed inner intervals even when the containing token remains open. A backslash in a language string skips the next character. Ordinary single and double quotes close at the matching unescaped quote, with unescaped LF or end of input ending the attempt as unclosed. Triple quotes match three identical quotes across lines. Mark only completed strings, templates and block comments as protected. These are lexical recognizers. They need no compiler, DOM or execution.

| Scan | What consumes input without exposing embedded tag delimiters |
| --- | --- |
| js | Single and double quotes, backtick templates, `/* … */` through the first terminator. `//` starts a line comment. `#` is ordinary source. |
| jsx | JS rules in root code and brace expressions. Tags, attribute quotes, type arguments and text use the states below. |
| python | Single, double and triple quotes, including prefixed strings. `#` starts a line comment. `//` and `//=` are operators. Backticks in comments delimit line-local examples. |
| json | Double-quoted strings only. No comment, template, single-quote or triple-quote syntax. |
| html | Markup tag interiors, quoted attributes, `<!-- … -->` and script regions. |
| markdown | HTML rules plus paired code spans and completed backtick or tilde fences in text. Treat the body start as a line start. Preserve completed examples in recovery. An unmatched wrapper permits fallback to an exposed close. |
| code | JS quotes, templates and block comments plus Python triple quotes. Test triple quotes first. Disambiguate `#` and `//` as below. No JSX state. |
| heuristic | No language lexer. Use the suffix preference in recovery. |

**JS templates.** In template text, backslash escapes the next character, a backtick closes the template and `${` opens an expression at brace depth one. Count balanced braces inside that expression, ignoring braces in JS strings, block or line comments and nested templates. Resume template text at depth zero. Store completed nested strings, block comments and templates even if the outer backtick never arrives. A line comment internal to a template expression runs to LF. It does not independently close the artifact.

**JSX and TSX.** Maintain a stack of tag, text and expression frames. In code, ignore whitespace and comments when deciding what precedes `<`. An ordinary identifier, property access, number, closing `)` or `]`, or a string/template blocks a JSX start. Any standalone keyword in `return yield await throw case else default typeof void delete in of` permits one, even without a space. A property of that name after a dot still blocks one. Spread `...` permits JSX. Operator and expression starts permit JSX.

- Recognize `<>` or a name starting with an ASCII letter, `_` or `$`, continuing with those, digits, `.`, `:` or `-`. Allow balanced TS type arguments after the name, including after spaces, tabs and block comments. Count nested angle brackets, ignore `=>` as a close and protect quoted type literals. Require `>`, `/` or whitespace followed by an attribute start, `{`, `/` or `>`. Reject `extends` followed by whitespace as a tag continuation.
- A generic call such as `useState /* ok */ <string>(…)` stays in JS, including across LF. A generic element such as `<Box <string> value="x">` enters tag state. Inside a tag, quoted attributes run to the matching quote without JS escapes. JS comments are recognized. `/>` pops the frame and `>` enters text.
- In text, apostrophes, double quotes, backticks and slashes are characters. Open child elements and fragments recursively using the stack. An ordinary closing element or fragment pops a frame. In a tag or text, `{` enters a fresh JS expression with its own brace depth and preceding-token state. Return to the parent frame at depth zero.

**HTML family.** Enter a tag at `<` followed by an ASCII letter, `/`, `!` or `?`. Protect completed single- and double-quoted values, even across lines. Comments end at the first `-->`. In text, apostrophes do not start strings. A case-insensitive `<script` followed by tag whitespace, `/` or `>` starts a script after its header unless the last non-whitespace header character is `/`. Skip JS strings, templates and block comments until a case-insensitive `</script` plus optional tag whitespace and `>`. A script end still wins inside a JS `//` comment. Protect the entire completed script region. In an unfinished script retain completed literals and scanned line comments for fallback. Outside scripts there is no JS parsing. For Markdown documents, a span or example fence in the document body shields the examples it contains.

**Generic code.** Reset the JS-line and left-operand flags on LF. Spaces and tabs preserve them. Count only exposed code. A recognized JS statement at the first token or an exposed `=>`, `===` or `!==` marks the line as JS. Operators inside strings have no effect.

- Treat `//` as floor division only on a line without that JS signal, with previous significant character in `[A-Za-z0-9_)\]]` and next character after optional spaces/tabs in `[A-Za-z0-9_(+~=-]`. This includes `//=`. Otherwise scan a line comment. A skipped string is not a left operand in this approximation.
- Treat `#` immediately after `.` as private. Otherwise require an ASCII JS identifier after `#`, skip spaces, tabs and complete block comments, then require one of `= ; ( } , ) : ? . [` or the word `in` followed by ASCII whitespace. Other hashes introduce comments. In explicit Python every unquoted hash starts a comment.

**Statement recognizer shared with inference.** Use case-sensitive whole words. An identifier starts with a letter, `_` or `$` and continues with those or digits. A separator here consists of spaces, tabs or complete block comments. The statement itself may be indented.

- `switch` followed by optional separators and `(` qualifies. `const let var function export interface` require a separator and an identifier start, `{` or `[`. `type` requires a separator, a name, optional separators and `=` or `<`. Assignments to variables named `type` or `var` fail these tests.
- `throw` takes a separator or an immediately adjacent opening bracket, brace, parenthesis or quote (including backtick). Accept an identifier, digit, opening bracket, brace, parenthesis, quote, `!`, `~` or unary sign as operand. Reject `+=` and `-=`. This preserves `throw -1` and Python assignments to `throw`.

## Resolving a candidate inside a line comment

The same line can end in source text, a literal marker or the actual tag boundary. Treat each syntactically valid close in the comment as provisional. Ask whether an eligible later close occurs before the next eligible opener. A yes keeps this candidate as source and continues the main scan. A no commits this candidate immediately. At end of input with a single ambiguous candidate this favors completion. There is no way to distinguish two byte-identical answers with different author intent.

### Required decision order

1. Carry forward the lexical facts that can already be established before the candidate. These include the enclosing body wrapper, the comment line, and delimiters that opened *before* the candidate. A backtick finishing a quoted example in that comment cannot begin a new Markdown span that crosses the function and its real close. A matching wrapper terminator returns to the tag boundary search. It cannot open a fence to end of input.
2. Starting just past the candidate, skip complete tokens according to the table below. For prose use the shared Markdown exclusions in the next section. When a same-line run was opened before the candidate and closes directly after it, consume that closing run as part of the comment. A later complete quoted example inside that comment is literal. An unmatched comment quote cannot capture unrelated source on later lines. A fresh prose run can span a soft break subject to the exclusions below.
3. At an exposed position the first genuine later close answers yes. A real next opener answers no, even on the same line, in a heading or with single-quoted attributes. Do not scan through that opener to borrow its close. Ignore openers in comments, completed strings and examples. An opener quoted as part of a whole example also shields its matching example close.
4. A subsequent line comment can itself end with the genuine close. Inspect its close candidates. Never discard the entire line solely because it is a comment. Ignore ordinary apostrophes in it. When neither boundary appears, keep the candidate provisional if a later source or comment line contains a quote immediately followed by an opener. This prevents a split inside an example during streaming (fixtures 278–279). Otherwise return no. Lookahead never publishes spans or mutates the main lexer's state. A presentational blank line after a real close must not change which source the card owns.

| Context | Skip during lookahead | Keep visible |
| --- | --- | --- |
| js and jsx | Completed JS quotes, templates including interpolations, block comments, and Markdown examples in prose | `//` comment candidates. `#` is ordinary, so `## Next` can precede a real opener. No JSX tag stack is started by this lookahead. |
| python | Completed single, double and triple strings including prefixes, and Markdown examples in prose | `#` comment candidates. Floor division never hides later quotes. Backticks have no JS template semantics. |
| code | JS tokens plus triple quotes, Python string prefixes and Markdown examples in prose | Reapply private-name, floor-division and JS-line tests. Inspect both kinds of line comment. Start the suffix without a prior operand or JS evidence and recognize line-start statements again after LF. |
| json, html, markdown, heuristic | No line-comment lookahead | Their own structured rules or heuristic apply. HTML script line comments use the separate script-end rule. |

Only **closed** language tokens shield the suffix. For an unclosed attempt advance past the introducer and reconsider later characters. This is different from the main pass, which can reach recovery after consuming an unfinished token.

**Apostrophes in lookahead.** A single quote following a letter or number is a word apostrophe, as in `Here's`, with two exceptions. In Python and code, a complete case-insensitive prefix `r b u f rb br fr rf` immediately before the quote at a word boundary permits a string. In all three modes a preceding whole identifier in the following list permits a string without a separating space. Match the full word including letters, numbers, `_` and `$` when checking the boundary.

`return typeof case in of yield await void delete throw else do instanceof new and or not if elif is`

Double quotes need no exception. In the main source pass a quote after a prefix already starts a literal. Prefix handling does not evaluate f-string expressions or decode raw strings.

### Markdown in the answer and in lookahead

Use the delimiter rules for [CommonMark fenced blocks](https://spec.commonmark.org/0.31.2/#fenced-code-blocks) and [code spans](https://spec.commonmark.org/0.31.2/#code-spans) within the following scope. This is a boundary recognizer, with no Markdown rendering or content rewriting.

- A fence begins on a physical line after zero to three ASCII spaces with at least three identical backticks or tildes. A backtick info string cannot contain another backtick. An info string is optional. End on a later line after zero to three spaces with the same character repeated at least as many times and only spaces or tabs remaining before LF, CRLF or end. Shorter runs, four-space indentation, a different marker and trailing text cannot close it. An unclosed **prose** fence shields through end of input.
- Outside a fence use maximal backtick runs. A non-fence run, including a run of three or more in mid-line, pairs with the next maximal run of exactly the same length in the same paragraph. Other lengths belong to the span. Allow soft line breaks. Stop searching at a blank line (spaces, tabs and optional CR), a block boundary or the end of the enclosing source context. An unmatched run is literal. Resume immediately after it.
- Ignore both tag directions inside prose examples, including in heading code spans, blockquotes, indented code and HTML comments. Do not discard an entire heading. An opener just beyond a protected region remains visible.
- A **body wrapper**, a **Markdown example in prose**, and a **language token** have different endpoints. A known wrapper terminator outranks a possible new prose fence. A matched delimiter from a source comment outranks a possible new prose span. A coherent program token shields its own content. In ambiguous suffixes keep real program continuations and their closing tag visible. Apply paragraph matching to prose only. The positive and negative examples below constrain this choice without prescribing a particular parser architecture.

### Comment text and prose boundaries

1. On a comment line, collect maximal backtick runs up to LF. Index the next run of each length in reverse order. Pair each available run with its next equal run and skip the enclosed runs. Leave unmatched runs literal. These spans include their delimiters and cannot cross LF. CR in CRLF does not start another line.
2. The main scan protects paired spans during recovery. A close inside one is an example. For an exposed close, `suffix_boundary` / `suffixBoundary` inspects the rest of that physical line, skipping paired spans, completed quoted strings and applicable block comments. An exposed close keeps the candidate in the body. A genuine opener commits the candidate immediately, even if the next card ends on a later line. With no boundary, continue language lookahead at LF. A sole ambiguous candidate still favors completion (143).
3. The distinction between two cards and two markers named in a comment is heuristic. If the opener is followed by horizontal whitespace and descriptive text starting with a letter or underscore, with no further `<` on the line, and the next line resumes recognizable source, retain the marker as comment text. A statement immediately after the opener keeps it eligible as a boundary. A header ending the line and an inline SVG payload both start real cards (132–135, 163–164).
4. In a **later** line comment, ignore both tag directions inside paired spans. An exposed opening name followed by tag whitespace or `>` sets one flag, even with repeated openers. A close clears a set flag and is skipped, or answers yes if clear. Discard the flag at line end. This allows a whole commented example without borrowing its close (60, 61, 138). The immediate slash form does not set the flag.
5. In prose, skip tilde fences, completed HTML comments and indented code after a blank line. Recognizable source, including an indented Python return or call, stays visible to lookahead.
6. On other lines, JS, JSX and generic code use template semantics for multi-backtick runs on recognized source lines. Evidence includes a JS statement, `return`, or an identifier followed by assignment, a call or member access. Generic code also uses its JS operator evidence. A console call mentioned inside prose does not by itself mark the line as source. Elsewhere multi-backtick runs use Markdown matching. Single backticks retain JS template rules. Python tracks the initial wrapper and accepts a matching terminator followed by horizontal whitespace or CR and then LF, end or an artifact close. Advance over the whole delimiter run.

**Outer discovery.** Pair maximal runs using the same index as for comments. In prose an odd number of preceding backslashes escapes an opening run. Backslashes inside a span are literal. Try the first remaining unpaired run against later lines, stopping at blank lines, fences, ATX headings, blockquotes and nonempty bullet or initial ordered-list items. A heading cannot open a span into the next line. Web removes a terminal CR for fence and heading classification. On a successful soft-break match search for openers only before the run and resume after its partner. Skip balanced single- and double-quoted prose examples and HTML comments across lines. Respect escapes and word apostrophes. Stop quote matching at paragraph breaks and keep real headers visible after unmatched quotes (fixtures 256–259, 266, 275–276).

## Recovery, incomplete answers and saving

1. If a language scan finds no boundary, revisit valid closes in order excluding protected intervals. In heuristic mode start here with no language intervals. Prefer the first candidate whose next character is neither single quote, double quote, backtick nor backslash. End of input qualifies. If every candidate has a suspicious suffix, take the first unprotected one. A later heuristic choice can never override a structured success.
2. Closed strings, templates, block comments, quoted attributes, HTML comments and finished scripts remain protected during recovery. Retain inner completed tokens in unfinished outer constructs. The main pass protects rejected comment candidates, paired spans and complete line strings that start with an artifact opener. Python also protects the rejected comment line. A broken quote with no protected interval can recover a genuine close. A completed literal containing the only marker stays incomplete.
3. Without a usable close consume the remaining answer, dropping the longest trailing proper case-insensitive prefix of `</rantai-artifact>` from the displayed body. Do not synthesize a closing tag. Web hides a partial opening name while live. A recognized open tag is streaming while live and incomplete when the answer ends. Closed tags are complete even if later prose is still arriving.
4. For the extracted body normalize CRLF and CR to LF, remove leading blank lines containing spaces/tabs and trim trailing whitespace. Preserve first-line source indentation. Strip one whole-body fence only if its depth first returns to zero on the final line. The wrapper helper counts the first fence and subsequent labeled fences as opens, bare fences as closes, using runs of three or more backticks or tildes. It currently counts depth without comparing marker lengths. Preserve an unclosed wrapper and a document that continues after its first code block.
5. **No incomplete tag is saveable**, even with valid source, an ID, or a complete inner fence. A closed tag with nonblank normalized body is parser-eligible. Empty and self-closing tags consume an ordinal but cannot save. Rust retains their records and Web omits their cards. Message-level truncation is a separate persistence decision. `keep_incomplete` can lift the truncated-message restriction for a complete artifact. `prism_save.rs` still rejects an incomplete artifact. Draft and other persistence checks remain separate.
6. Raw fence promotion is a different path. Web tries it when no tag consumed an ordinal and fences are enabled. Completed qualifying fences receive independent ordinals. A qualifying live fence can stream. An unfinished raw fence at the end of a finished answer stays prose. Rust's explicit-create fallback requires exactly one qualifying closed block.

## Output kind and runtime inference

- Normalize explicit kind aliases. `tsx jsx react` map to React, `md markdown document` to Markdown, `slides presentation deck` to deck, and `code py python js javascript ts typescript` to code. HTML, SVG and Mermaid retain their kinds. `json` selects a scanner but has no standalone card kind. If the kind is unknown, test SVG, HTML, a JSON object with string title and an array of object slides, a Mermaid directive, then a line beginning with `export default`. A recognized runtime hint can then select code. For this kind decision both implementations take the language attribute if present, even when blank, and otherwise the fence label. Otherwise default to Markdown. No implicit executable card follows merely from Python-looking text.
- Only code cards have a runtime. Choose the first **recognized** value from language attribute, named kind/type, initial fence label and finally inference on the unwrapped body. `py/python`, `js/javascript/mjs` and `ts/typescript` normalize to Python, JavaScript and TypeScript. Only the first three sources count as named. At save time an unnamed runtime can inherit an existing version's language. The parser still returns its own guess.
- Inference uses case-sensitive text signals on trimmed line starts or across the body as specified below. These are heuristics on source text. Never rerun boundary detection with the guessed runtime.

Apply these tests in order.

1. Identify JS module evidence. Count side-effect imports of quoted modules, named `{…}`, namespace `*`, type imports or default imports with a JS `from` clause, including compact punctuation forms. Count line-leading `export` followed by whitespace and a word-boundary `require(` anywhere. A bare Python dotted module name, alias or comma-separated module list gives no JS evidence. The prefix `import` alone is insufficient.
2. Without module evidence, prefer Python for a line-leading `import module`, `from module import`, `def name(`, `async def name(` or a word-boundary `print(` anywhere.
3. Select TypeScript for a colon plus optional whitespace and the complete word `string`, `number` or `boolean`, or a line-leading declaration with optional separated `export`, then `interface Name` or `type Name` followed by `=` or `<`. Allow the same separators and identifiers as for statements. The module test alone does not outrank a type declaration.
4. Otherwise select JavaScript for module evidence, `console.` anywhere, or a line satisfying the shared JS statement recognizer. Default to Python.

Both implementations recognize imports across line breaks after bindings, commas and `from`. Require a quoted module after `from` for JS bindings. An import list such as `import os, sys` stays Python. A complete annotation name is required even when spacing varies.

## Existing acceptance coverage

Numbers below refer to [the shared fixtures](../../tests/fixtures/artifact-tags.json). All 279 tag cases and 8 fence cases pass in Rust and Web. The first 240 tag fixtures and all fence fixtures are unchanged from `fa2db56`. On this corpus the merge base passes 177 tag cases per parser and 7 Rust / 8 Web fence cases. Revision `fa2db56` passes 254 tag cases and 8 fence cases per parser.

| Cases | Requirement or previous review finding |
| --- | --- |
| 1–11 | Prose, quoted titles, literal closes, expanding lowercase, longer names, example suppression and wrapper depth |
| 12–21 | Module and named runtime, unknown kinds, incomplete and unnamed cards, adjacency, blockquotes and indentation |
| 22–34 | String and HTML comment protection, malformed input recovery, script states, incomplete attributes, JS, Python and JSON |
| 35–42, round 6 | Generic strings, nested templates including unfinished outer templates, JSX apostrophes with trailing prose, quoted JS before JSX, private hash and compact return |
| 43–49, round 6 follow-up | Consecutive tags after comments or private fields, a later true close, private-field literals, triple quotes, spaced TSX calls and generic elements |
| 50–54, round 7 | Quoted opener in lookahead, private field with block comment, floor division, commented generic call and spaced generic component |
| 55–58, round 8 | Close in a later comment, Python division, semicolon-free declaration with contraction, multiline TSX generic call |
| 59–62, round 9 | Operators inside strings, Python `type` assignment, JSX after a line comment, later comment apostrophe |
| 63–66, round 10 | Heading before next artifact, semicolon-free throw, Python `var` assignment, JSX after spread |
| 67–76, round 11 | Floor division before quoted opener, prose apostrophe, both augmented throw assignments, unary throw, block-comment separators, Unicode names, `var` and `type` inference |
| 77–78, round 12 | Python followed by a code span, compact JS keyword before a quoted opening tag |
| 79, round 13 | Backtick-quoted close in a Python comment, real function and usage note separated by a blank line |
| 80–81, round 14 | Python followed by a fenced XML suffix or double-backtick span |
| 82–159, round 15 | 78 cases named `spec probe N`, including comment spans 17, 21, 22, 75, 91 and Python wrappers 68, 69, 71, 72, 74, 92 |
| 160–197, round 16 | Probes 11, 25, 26, 29, 32, 60, 61, 77, 90 and 103–131. The 18 failures at `f58efef` cover comment text, multi-backtick prose, outer soft breaks and wrapper termination. |
| 198–232, round 17 | Probes 132–166 in order. Multiline next cards, quoted prose, templates, CRLF, heading boundaries, escapes and paired controls. |
| 233–240, review controls | Two raw tags named in one comment, empty templates in calls and assignments, console in prose, heading and bullet boundaries. |
| 241–255 | Probes 10, 13, 16, 35–37, 40–41, 43, 50, 54–57 and 84. |
| 256–266 | Quoted examples, comments, tilde fences, incomplete and complete recovery, compact imports and annotation spacing. |
| 267–279 | Indented source, multiline imports, complete Markdown examples in unfinished answers, body-start fences, unmatched prose quotes and quoted markers in streaming source. |
| Fence 1–8 | Markdown and SVG ordinals, heading and length criteria, short scripts and output, browser globals, BOM, object-only slides, TSX whitespace and U+2028 heading boundary |

## Additional acceptance probes

Inputs are escaped JSON strings. Expected results list exact normalized bodies in ordinal order, starting at zero. `py`, `js` and `ts` mean code cards with that runtime. Other names mean that kind with null runtime. `?` means incomplete and unsaveable. All other listed cards are complete and parser-saveable. `[]` means zero cards. The scan column describes the expected scan, with `outer` for a rejected opener.

Rust and Web show working-tree results for kind, runtime, body, incomplete flag, save eligibility and ordinal. Web eligibility follows completeness and nonblank body. All 166 probes are shared fixtures. Counts overlap.

**Fixed** means a failure at `fa2db56` now passes. **PR gain** indicates a pass already present at `fa2db56` that failed on the merge base. A platform suffix limits a change to that implementation. Blank cells indicate unchanged status.

### Python prose and fence boundaries

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\r\n\r\n```xml\r\n</rantai-artifact>\r\n```\r\n"```` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 2 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n```xml title=\"suffix\"\n</rantai-artifact>\n```"```` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 3 | `````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n   ```xml\n</rantai-artifact>\n  ```` \t"````` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 4 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n```xml\n</rantai-artifact>"```` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 5 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nUse `the\n</rantai-artifact>` marker."`` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 6 | ```"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nUse ``a`</rantai-artifact>``."``` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 7 | `````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n````xml\n```\n</rantai-artifact>\n````"````` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 8 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n```xml\n```x\n</rantai-artifact>\n```"```` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 9 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n```xml\n    ```\n</rantai-artifact>\n```"```` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 10 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n~~~xml\n</rantai-artifact>\n~~~"` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 11 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n## Using `</rantai-artifact>`"`` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 12 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n> `</rantai-artifact>`"`` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 13 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n\n    </rantai-artifact>"` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 14 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nThe suffix is \"</rantai-artifact>\"."` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 15 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nType a ` here."`` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 16 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n<!-- </rantai-artifact> -->"` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |

### Python comments, real closes and adjacent cards

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 17 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>\nRun `python main.py`."`` | ``[py("# Strip `</rantai-artifact>`\nprint(1)")]`` | python | Pass | Pass |  |
| 18 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>\n \t\nRun `python main.py`."`` | ``[py("# Strip `</rantai-artifact>`\nprint(1)")]`` | python | Pass | Pass |  |
| 19 | ```"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>\nCall ``f()``."``` | ``[py("# Strip `</rantai-artifact>`\nprint(1)")]`` | python | Pass | Pass |  |
| 20 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>"`` | ``[py("# Strip `</rantai-artifact>`\nprint(1)")]`` | python | Pass | Pass |  |
| 21 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\ndef clean(s):\n    return s.removesuffix(\"</rantai-artifact>\")\n</rantai-artifact>\nCall `clean(s)`."`` | ``[py("# Strip `</rantai-artifact>`\ndef clean(s):\n    return s.removesuffix(\"</rantai-artifact>\")")]`` | python | Pass | Pass |  |
| 22 | ```"<rantai-artifact kind=python># Remove ``</rantai-artifact>``\nprint(1)</rantai-artifact>\nUse ``python main.py``."``` | ```[py("# Remove ``</rantai-artifact>``\nprint(1)")]``` | python | Pass | Pass |  |
| 23 | `"<rantai-artifact kind=python># Ignore </rantai-artifact>\nprint(1)\n</rantai-artifact>"` | `[py("# Ignore </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 24 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n```xml\n</rantai-artifact>\n```\n<rantai-artifact kind=svg><svg/></rantai-artifact>"```` | `[py("print(1) # done"), svg("<svg/>")]` | python, html | Pass | Pass | PR gain |
| 25 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nUse `example:\n<rantai-artifact kind=svg><svg/></rantai-artifact>`.\n<rantai-artifact kind=svg><svg/></rantai-artifact>"`` | `[py("print(1) # done"), svg("<svg/>")]` | python, html | Pass | Pass | PR gain |

### Prose after JS, generic code and JSX

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 26 | ```"<rantai-artifact kind=js>console.log(1) // done</rantai-artifact>\nUse ``</rantai-artifact>``."``` | `[js("console.log(1) // done")]` | js | Pass | Pass | PR gain |
| 27 | ````"<rantai-artifact kind=js>console.log(1) // done</rantai-artifact>\n```xml\n</rantai-artifact>\n```"```` | `[js("console.log(1) // done")]` | js | Pass | Pass | PR gain |
| 28 | ``"<rantai-artifact kind=js>console.log(1) // done</rantai-artifact>\nUse `</rantai-artifact>`."`` | `[js("console.log(1) // done")]` | js | Pass | Pass | PR gain |
| 29 | ```"<rantai-artifact kind=code>print(1) # done</rantai-artifact>\nUse ``</rantai-artifact>``."``` | `[py("print(1) # done")]` | code | Pass | Pass |  |
| 30 | ````"<rantai-artifact kind=code>print(1) # done</rantai-artifact>\n```xml\n</rantai-artifact>\n```"```` | `[py("print(1) # done")]` | code | Pass | Pass |  |
| 31 | ``"<rantai-artifact kind=code>print(1) # done</rantai-artifact>\nUse `</rantai-artifact>`."`` | `[py("print(1) # done")]` | code | Pass | Pass |  |
| 32 | ```"<rantai-artifact kind=react>export default () => null // done</rantai-artifact>\nUse ``</rantai-artifact>``."``` | `[react("export default () => null // done")]` | jsx | Pass | Pass | PR gain |
| 33 | ````"<rantai-artifact kind=react>export default () => null // done</rantai-artifact>\n```xml\n</rantai-artifact>\n```"```` | `[react("export default () => null // done")]` | jsx | Pass | Pass | PR gain |
| 34 | ``"<rantai-artifact kind=react>export default () => null // done</rantai-artifact>\nUse `</rantai-artifact>`."`` | `[react("export default () => null // done")]` | jsx | Pass | Pass | PR gain |

### Runtime, dispatch and metadata

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 35 | `"<rantai-artifact kind=code>import math\nprint(math.pi)</rantai-artifact>"` | `[py("import math\nprint(math.pi)")]` | code | Pass | Pass | Fixed (Rust) |
| 36 | `"<rantai-artifact kind=code>import os, sys\nprint(sys.platform)</rantai-artifact>"` | `[py("import os, sys\nprint(sys.platform)")]` | code | Pass | Pass | Fixed |
| 37 | `"<rantai-artifact kind=code>import numpy as np\nprint(np.arange(3))</rantai-artifact>"` | `[py("import numpy as np\nprint(np.arange(3))")]` | code | Pass | Pass | Fixed (Rust) |
| 38 | `"<rantai-artifact kind=code>from math import pi\nprint(pi)</rantai-artifact>"` | `[py("from math import pi\nprint(pi)")]` | code | Pass | Pass |  |
| 39 | `"<rantai-artifact kind=code>import fs from \"node:fs\"</rantai-artifact>"` | `[js("import fs from \"node:fs\"")]` | code | Pass | Pass |  |
| 40 | `"<rantai-artifact kind=code>function f(x:  number) { return x }</rantai-artifact>"` | `[ts("function f(x:  number) { return x }")]` | code | Pass | Pass | Fixed (Rust) |
| 41 | `"<rantai-artifact kind=code>const config = {value: numberOfItems}</rantai-artifact>"` | `[js("const config = {value: numberOfItems}")]` | code | Pass | Pass | Fixed (Rust) |
| 42 | `"<rantai-artifact kind=code>export type Row = { id: string }</rantai-artifact>"` | `[ts("export type Row = { id: string }")]` | code | Pass | Pass |  |
| 43 | `"<rantai-artifact kind=code>import{readFile}from \"node:fs\"</rantai-artifact>"` | `[js("import{readFile}from \"node:fs\"")]` | code | Pass | Pass | Fixed (Web) |
| 44 | `"<rantai-artifact kind=code language=py>import math</rantai-artifact>"` | `[py("import math")]` | python | Pass | Pass |  |
| 45 | `"<rantai-artifact kind=py language=js>x=10//2; s=\"</rantai-artifact>\"</rantai-artifact>"` | `[js("x=10//2; s=\"</rantai-artifact>\"")]` | python | Pass | Pass |  |
| 46 | `"<rantai-artifact type=js>alert(1)</rantai-artifact>"` | `[js("alert(1)")]` | js | Pass | Pass |  |
| 47 | `"<rantai-artifact kind=code>~~~py\nimport math\n~~~</rantai-artifact>"` | `[py("import math")]` | python | Pass | Pass |  |

### Recovery and example suppression

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 48 | `"<rantai-artifact kind=json>{\"x\":\"</rantai-artifact>\"}</RANTAI-ARTIFACT \t>"` | `[markdown("{\"x\":\"</rantai-artifact>\"}")]` | json | Pass | Pass |  |
| 49 | `"<rantai-artifact kind=notes>Use \"</rantai-artifact>\" here.</rantai-artifact>"` | `[markdown("Use \"</rantai-artifact>\" here.")]` | heuristic | Pass | Pass |  |
| 50 | `"<rantai-artifact kind=notes>İstanbul</rantai-artifact>"` | `[markdown("İstanbul")]` | heuristic | Pass | Pass | Fixed (Web) |
| 51 | `"<rantai-artifact kind=js>alert(1)</rantai-art"` | `[js?("alert(1)")]` | js | Pass | Pass |  |
| 52 | `"<rantai-artifact kind=js>let x = \"oops</rantai-artifact>"` | `[js("let x = \"oops")]` | js | Pass | Pass |  |
| 53 | `"<rantai-artifact kind=html><a title=\"</rantai-artifact>\">ok</a></rantai-artifact>"` | `[html("<a title=\"</rantai-artifact>\">ok</a>")]` | html | Pass | Pass |  |
| 54 | ``"<rantai-artifact kind=markdown>Use `</rantai-artifact>`.</rantai-artifact>"`` | ``[markdown("Use `</rantai-artifact>`.")]`` | markdown | Pass | Pass | Fixed |
| 55 | ````"<rantai-artifact kind=markdown>Example:\n```xml\n</rantai-artifact>\n```</rantai-artifact>"```` | ````[markdown("Example:\n```xml\n</rantai-artifact>\n```")]```` | markdown | Pass | Pass | Fixed |
| 56 | `"Write \"<rantai-artifact kind=svg><svg/></rantai-artifact>\" here."` | `[]` | outer | Pass | Pass | Fixed |
| 57 | `"<!-- <rantai-artifact kind=svg><svg/></rantai-artifact> -->"` | `[]` | outer | Pass | Pass | Fixed |
| 58 | ``"Use `<rantai-artifact kind=svg><svg/></rantai-artifact>` here."`` | `[]` | outer | Pass | Pass |  |
| 59 | `"<rantai-artifact kind=svg><svg/></rantai-artifact>"` | `[svg("<svg/>")]` | html | Pass | Pass |  |

### Comments, prefixes and nested tokens

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 60 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\n# Example: <rantai-artifact kind=svg><svg/></rantai-artifact>\nprint(1)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\n# Example: <rantai-artifact kind=svg><svg/></rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 61 | `"<rantai-artifact kind=js>// Literal </rantai-artifact>\n// Example: <rantai-artifact kind=svg><svg/></rantai-artifact>\nconsole.log(1)</rantai-artifact>"` | `[js("// Literal </rantai-artifact>\n// Example: <rantai-artifact kind=svg><svg/></rantai-artifact>\nconsole.log(1)")]` | js | Pass | Pass |  |
| 62 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\nx=fr'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\nx=fr'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)")]` | python | Pass | Pass |  |
| 63 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\nx=RB'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\nx=RB'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)")]` | python | Pass | Pass |  |
| 64 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\nx=u'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\nx=u'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)")]` | python | Pass | Pass |  |
| 65 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\nx=f'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\nx=f'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)")]` | python | Pass | Pass |  |
| 66 | `"<rantai-artifact kind=react>export default () => <><p title=\"</rantai-artifact>\">It's {\"</rantai-artifact>\"}</p></></rantai-artifact>"` | `[react("export default () => <><p title=\"</rantai-artifact>\">It's {\"</rantai-artifact>\"}</p></>")]` | jsx | Pass | Pass |  |
| 67 | ``"<rantai-artifact kind=js>const x = `a${{s:\"</rantai-artifact>\"}.s}`"`` | ``[js?("const x = `a${{s:\"</rantai-artifact>\"}.s}`")]`` | js | Pass | Pass |  |

### Wrapper context and round 13 variants

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 68 | ````"<rantai-artifact kind=python>\n```python\n# Strip </rantai-artifact>\nprint(1)\n```\n</rantai-artifact>"```` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 69 | `````"<rantai-artifact kind=python>\n````python\n# Strip </rantai-artifact>\nprint(1)\n````\n</rantai-artifact>"````` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 70 | `"<rantai-artifact kind=python>\n~~~python\n# Strip </rantai-artifact>\nprint(1)\n~~~\n</rantai-artifact>"` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 71 | ````"<rantai-artifact kind=code>\n```python\n# Strip </rantai-artifact>\nprint(1)\n```\n</rantai-artifact>"```` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 72 | `````"<rantai-artifact kind=code>\n````python\n# Strip </rantai-artifact>\nprint(1)\n````\n</rantai-artifact>"````` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 73 | `"<rantai-artifact kind=code>\n~~~python\n# Strip </rantai-artifact>\nprint(1)\n~~~\n</rantai-artifact>"` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 74 | ````"<rantai-artifact kind=python>\n```python\ndef clean(text):\n    # Remove the </rantai-artifact> suffix\n    return text.removesuffix(\"</rantai-artifact>\")\n```\n</rantai-artifact>"```` | `[py("def clean(text):\n    # Remove the </rantai-artifact> suffix\n    return text.removesuffix(\"</rantai-artifact>\")")]` | python | Pass | Pass |  |
| 75 | ``"<rantai-artifact kind=python># Strip the `</rantai-artifact>` marker\ndef clean(text):\n    return text.removesuffix(\"</rantai-artifact>\")\n</rantai-artifact>\nCall `clean(text)` to remove the marker."`` | ``[py("# Strip the `</rantai-artifact>` marker\ndef clean(text):\n    return text.removesuffix(\"</rantai-artifact>\")")]`` | python | Pass | Pass |  |
| 76 | ````"<rantai-artifact kind=python>\n```py\nprint(1) # done\n```\n</rantai-artifact>"```` | `[py("print(1) # done")]` | python | Pass | Pass |  |

### Other lexical and boundary controls

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 77 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\n# Example: <rantai-artifact kind=html>\nprint(1)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\n# Example: <rantai-artifact kind=html>\nprint(1)")]` | python | Pass | Pass |  |
| 78 | `"<rantai-artifact kind=js>// literal </rantai-artifact>\n/* <rantai-artifact kind=svg><svg/></rantai-artifact> */\nalert(1)</rantai-artifact>"` | `[js("// literal </rantai-artifact>\n/* <rantai-artifact kind=svg><svg/></rantai-artifact> */\nalert(1)")]` | js | Pass | Pass |  |
| 79 | `"<rantai-artifact kind=code>class A { has(x) { return #f in x } #f=\"</rantai-artifact>\" }"` | `[py?("class A { has(x) { return #f in x } #f=\"</rantai-artifact>\" }")]` | code | Pass | Pass | PR gain |
| 80 | `"<rantai-artifact kind=code>x //= 2; s=\"</rantai-artifact>\""` | `[py?("x //= 2; s=\"</rantai-artifact>\"")]` | code | Pass | Pass | PR gain |
| 81 | `"<rantai-artifact kind=python>print(1) # done"` | `[py?("print(1) # done")]` | python | Pass | Pass |  |
| 82 | `"<rantai-artifact kind=js>// done</rantai-artifact> Here's <rantai-artifact kind=svg><svg/></rantai-artifact>"` | `[js("// done"), svg("<svg/>")]` | js, html | Pass | Pass | PR gain |
| 83 | `"<rantai-artifact kind=js>// done</rantai-artifact> <rantai-artifact kind=html>Hi</rantai-artifact>"` | `[js("// done"), html("Hi")]` | js, html | Pass | Pass | PR gain |
| 84 | `"<rantai-artifact kind=js title=    \"x > y\">alert(1)</rantai-artifact>"` | `[js("alert(1)")]` | js | Pass | Pass | Fixed (Web) |
| 85 | `"<rantai-artifact kind=html><scripture>ok</scripture></rantai-artifact>"` | `[html("<scripture>ok</scripture>")]` | html | Pass | Pass |  |
| 86 | ````"<rantai-artifact kind=code>\n```js\nconst x=\"</rantai-artifact>\";\n```\n</rantai-artifact>"```` | `[js("const x=\"</rantai-artifact>\";")]` | js | Pass | Pass |  |
| 87 | `"<rantai-artifact kind=code>const a = 1 // done</rantai-artifact>\n## Next <rantai-artifact kind=svg><svg/></rantai-artifact>"` | `[js("const a = 1 // done"), svg("<svg/>")]` | code, html | Pass | Pass |  |

### Ambiguous suffixes and incomplete input

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 88 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n\n    ```\n    </rantai-artifact>\n    ```"```` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 89 | ``"<rantai-artifact kind=python># literal </rantai-artifact> `\n\nprint(1)</rantai-artifact>\nUse `print`."`` | ``[py("# literal </rantai-artifact> `\n\nprint(1)")]`` | python | Pass | Pass |  |
| 90 | `````"<rantai-artifact kind=js>alert(1) // done</rantai-artifact>\n````xml\n</rantai-artifact>\n````"````` | `[js("alert(1) // done")]` | js | Pass | Pass | PR gain |
| 91 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>\nUse `print`.\n<rantai-artifact kind=svg><svg/></rantai-artifact>"`` | ``[py("# Strip `</rantai-artifact>`\nprint(1)"), svg("<svg/>")]`` | python, html | Pass | Pass |  |
| 92 | ````"<rantai-artifact kind=python>\n```python\n# Literal </rantai-artifact>\nprint(1)\n```\n</rantai-artifact>\nDone."```` | `[py("# Literal </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 93 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nNext:\n<rantai-artifact kind=svg><svg/></rantai-artifact>"` | `[py("print(1) # done"), svg("<svg/>")]` | python, html | Pass | Pass | PR gain |
| 94 | ``"<rantai-artifact kind=js>// literal </rantai-artifact>\nconst x=`a${`<rantai-artifact kind=svg><svg/></rantai-artifact>`}`;</rantai-artifact>"`` | ``[js("// literal </rantai-artifact>\nconst x=`a${`<rantai-artifact kind=svg><svg/></rantai-artifact>`}`;")]`` | js | Pass | Pass | PR gain |
| 95 | `"<rantai-artifact kind=react>class A { #x=\"</rantai-artifact>\" }</rantai-artifact>"` | `[react("class A { #x=\"</rantai-artifact>\" }")]` | jsx | Pass | Pass |  |
| 96 | `"<rantai-artifact kind=python>x=10 // 2; s=\"</rantai-artifact>\""` | `[py?("x=10 // 2; s=\"</rantai-artifact>\"")]` | python | Pass | Pass |  |
| 97 | `"<rantai-artifact kind=deck>{\"title\":\"</rantai-artifact>\",\"slides\":[]}"` | `[deck?("{\"title\":\"</rantai-artifact>\",\"slides\":[]}")]` | json | Pass | Pass |  |
| 98 | `"<rantai-artifact kind=js>alert(1); /* unfinished</rantai-artifact>"` | `[js("alert(1); /* unfinished")]` | js | Pass | Pass |  |
| 99 | `"<rantai-artifact kind=notes>End</rantai-artifact>'"` | `[markdown("End")]` | heuristic | Pass | Pass |  |
| 100 | ````"<rantai-artifact kind=js>// done</rantai-artifact>\n```xml\n</rantai-artifact>"```` | `[js("// done")]` | js | Pass | Pass | PR gain |
| 101 | `"<rantai-artifact kind=code># literal </rantai-artifact>\nx = 8 // 2; s = \"<rantai-artifact kind=svg><svg/></rantai-artifact>\"\nprint(s)</rantai-artifact>"` | `[py("# literal </rantai-artifact>\nx = 8 // 2; s = \"<rantai-artifact kind=svg><svg/></rantai-artifact>\"\nprint(s)")]` | code | Pass | Pass | PR gain |
| 102 | `"<rantai-artifact kind=code>// literal </rantai-artifact>\nclass A { #s /* note */ = \"<rantai-artifact kind=svg><svg/></rantai-artifact>\"; }</rantai-artifact>"` | `[py("// literal </rantai-artifact>\nclass A { #s /* note */ = \"<rantai-artifact kind=svg><svg/></rantai-artifact>\"; }")]` | code | Pass | Pass | PR gain |

### Python wrapper controls

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 103 | ````"<rantai-artifact kind=python>\n```\n# Strip </rantai-artifact>\nprint(1)\n```\n</rantai-artifact>"```` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 104 | `````"<rantai-artifact kind=python>\r\n````python\r\n# Strip </rantai-artifact>\r\nprint(1)\r\n````\r\n</rantai-artifact>"````` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 105 | `````"<rantai-artifact kind=python>\n```py\n# Strip </rantai-artifact>\nprint(1)\n  ````\n</rantai-artifact>"````` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 106 | ````"<rantai-artifact kind=python>\n```py\n# Strip </rantai-artifact>\nprint(1)\n</rantai-artifact>"```` | ````[py("```py\n# Strip </rantai-artifact>\nprint(1)")]```` | python | Pass | Pass |  |
| 107 | `````"<rantai-artifact kind=python>\n````python\n# Strip </rantai-artifact>\nexample = \"\"\"\n```xml\n</rantai-artifact>\n```\n\"\"\"\nprint(example)\n````\n</rantai-artifact>"````` | ````[py("# Strip </rantai-artifact>\nexample = \"\"\"\n```xml\n</rantai-artifact>\n```\n\"\"\"\nprint(example)")]```` | python | Pass | Pass |  |
| 108 | ````"<rantai-artifact kind=python>\n```python\n# Strip </rantai-artifact>\nprint(1)\n```\n</rantai-artifact>\n```xml\n</rantai-artifact>\n```"```` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |

### Run lengths, spacing and language controls

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 109 | ```"<rantai-artifact kind=python># Strip ``a`</rantai-artifact>``\nprint(1)</rantai-artifact>\nUse ``print``."``` | ```[py("# Strip ``a`</rantai-artifact>``\nprint(1)")]``` | python | Pass | Pass |  |
| 110 | ```"<rantai-artifact kind=python># Strip ``</rantai-artifact>`\nprint(1)</rantai-artifact>\nUse `print`."``` | ```[py("# Strip ``</rantai-artifact>`\nprint(1)")]``` | python | Pass | Pass |  |
| 111 | ``"<rantai-artifact kind=python># Strip ` </rantai-artifact> `\nprint(1)</rantai-artifact>\nUse `print`."`` | ``[py("# Strip ` </rantai-artifact> `\nprint(1)")]`` | python | Pass | Pass |  |
| 112 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact> in text`\nprint(1)</rantai-artifact>\nUse `print`."`` | ``[py("# Strip `</rantai-artifact> in text`\nprint(1)")]`` | python | Pass | Pass |  |
| 113 | ```"<rantai-artifact kind=python># Strip `` </rantai-artifact> ``\nprint(1)</rantai-artifact>\nUse ``print``."``` | ```[py("# Strip `` </rantai-artifact> ``\nprint(1)")]``` | python | Pass | Pass |  |
| 114 | ``"<rantai-artifact kind=python># Strip ` </rantai-artifact> `\nprint(1)</rantai-artifact>"`` | ``[py("# Strip ` </rantai-artifact> `\nprint(1)")]`` | python | Pass | Pass |  |
| 115 | ``"<rantai-artifact kind=js>// Strip `</rantai-artifact>`\nalert(1)</rantai-artifact>\nUse `run`."`` | ``[js("// Strip `</rantai-artifact>`\nalert(1)")]`` | js | Pass | Pass |  |
| 116 | ```"<rantai-artifact kind=js>// Strip ``</rantai-artifact>``\nalert(1)</rantai-artifact>\nUse ``run``."``` | ```[js("// Strip ``</rantai-artifact>``\nalert(1)")]``` | js | Pass | Pass |  |
| 117 | ``"<rantai-artifact kind=react>// Strip `</rantai-artifact>`\nexport default () => null</rantai-artifact>\nUse `run`."`` | ``[react("// Strip `</rantai-artifact>`\nexport default () => null")]`` | jsx | Pass | Pass |  |
| 118 | ```"<rantai-artifact kind=react>// Strip ``</rantai-artifact>``\nexport default () => null</rantai-artifact>\nUse ``run``."``` | ```[react("// Strip ``</rantai-artifact>``\nexport default () => null")]``` | jsx | Pass | Pass |  |
| 119 | ``"<rantai-artifact kind=code># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>\nUse `run`."`` | ``[py("# Strip `</rantai-artifact>`\nprint(1)")]`` | code | Pass | Pass |  |
| 120 | ```"<rantai-artifact kind=code># Strip ``</rantai-artifact>``\nprint(1)</rantai-artifact>\nUse ``run``."``` | ```[py("# Strip ``</rantai-artifact>``\nprint(1)")]``` | code | Pass | Pass |  |
| 121 | ``"<rantai-artifact kind=code>// Strip `</rantai-artifact>`\nconsole.log(1)</rantai-artifact>\nUse `run`."`` | ``[js("// Strip `</rantai-artifact>`\nconsole.log(1)")]`` | code | Pass | Pass |  |
| 122 | ```"<rantai-artifact kind=code>// Strip ``</rantai-artifact>``\nconsole.log(1)</rantai-artifact>\nUse ``run``."``` | ```[js("// Strip ``</rantai-artifact>``\nconsole.log(1)")]``` | code | Pass | Pass |  |

### Bare and quoted openers in the same comment

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 123 | ``"<rantai-artifact kind=python>def clean(text):\n    # Remove `</rantai-artifact>` and <rantai-artifact> from `text`\n    return text.replace(\"<rantai-artifact>\", \"\").replace(\"</rantai-artifact>\", \"\")</rantai-artifact>"`` | ``[py("def clean(text):\n    # Remove `</rantai-artifact>` and <rantai-artifact> from `text`\n    return text.replace(\"<rantai-artifact>\", \"\").replace(\"</rantai-artifact>\", \"\")")]`` | python | Pass | Pass |  |
| 124 | ``"<rantai-artifact kind=python>def clean(text):\n    # Remove `</rantai-artifact>` and `<rantai-artifact>` from `text`\n    return text.replace(\"<rantai-artifact>\", \"\").replace(\"</rantai-artifact>\", \"\")</rantai-artifact>"`` | ``[py("def clean(text):\n    # Remove `</rantai-artifact>` and `<rantai-artifact>` from `text`\n    return text.replace(\"<rantai-artifact>\", \"\").replace(\"</rantai-artifact>\", \"\")")]`` | python | Pass | Pass |  |
| 125 | ``"<rantai-artifact kind=js>function clean(text) {\n  // Remove `</rantai-artifact>` and <rantai-artifact> from `text`\n  return text.replace(\"<rantai-artifact>\", \"\").replace(\"</rantai-artifact>\", \"\");\n}</rantai-artifact>"`` | ``[js("function clean(text) {\n  // Remove `</rantai-artifact>` and <rantai-artifact> from `text`\n  return text.replace(\"<rantai-artifact>\", \"\").replace(\"</rantai-artifact>\", \"\");\n}")]`` | js | Pass | Pass |  |
| 126 | ``"<rantai-artifact kind=js>function clean(text) {\n  // Remove `</rantai-artifact>` and `<rantai-artifact>` from `text`\n  return text.replace(\"<rantai-artifact>\", \"\").replace(\"</rantai-artifact>\", \"\");\n}</rantai-artifact>"`` | ``[js("function clean(text) {\n  // Remove `</rantai-artifact>` and `<rantai-artifact>` from `text`\n  return text.replace(\"<rantai-artifact>\", \"\").replace(\"</rantai-artifact>\", \"\");\n}")]`` | js | Pass | Pass |  |
| 127 | ``"<rantai-artifact kind=code># Pair `</rantai-artifact>` with <rantai-artifact> in `text`\nprint(text)</rantai-artifact>"`` | ``[py("# Pair `</rantai-artifact>` with <rantai-artifact> in `text`\nprint(text)")]`` | code | Pass | Pass |  |
| 128 | ``"<rantai-artifact kind=code># Pair `</rantai-artifact>` with `<rantai-artifact>` in `text`\nprint(text)</rantai-artifact>"`` | ``[py("# Pair `</rantai-artifact>` with `<rantai-artifact>` in `text`\nprint(text)")]`` | code | Pass | Pass |  |

### Wrapper terminator next to the real close

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 129 | ````"<rantai-artifact kind=python>\n```python\n# Strip </rantai-artifact>\nprint(1)\n```</rantai-artifact>"```` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 130 | `````"<rantai-artifact kind=code>\n````python\n# Strip </rantai-artifact>\nprint(1)\n```` </rantai-artifact>"````` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 131 | `````"<rantai-artifact kind=code>\n````python\n# Strip </rantai-artifact>\nprint(1)\n```` \n</rantai-artifact>"````` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |

### Prose and multiline cards after a comment

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 132 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact> Here is the icon: <rantai-artifact kind=svg>\n<svg/>\n</rantai-artifact>"` | `[py("print(1) # done"), svg("<svg/>")]` | python, html | Pass | Pass | PR gain |
| 133 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nHere is the icon: <rantai-artifact kind=svg>\n<svg/>\n</rantai-artifact>"` | `[py("print(1) # done"), svg("<svg/>")]` | python, html | Pass | Pass | PR gain |
| 134 | `"<rantai-artifact kind=js>console.log(1) // done</rantai-artifact> Here is the icon: <rantai-artifact kind=svg>\n<svg/>\n</rantai-artifact>"` | `[js("console.log(1) // done"), svg("<svg/>")]` | js, html | Pass | Pass | PR gain |
| 135 | `"<rantai-artifact kind=js>console.log(1) // done</rantai-artifact>\nHere is the icon: <rantai-artifact kind=svg>\n<svg/>\n</rantai-artifact>"` | `[js("console.log(1) // done"), svg("<svg/>")]` | js, html | Pass | Pass | PR gain |
| 136 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact> The suffix is \"</rantai-artifact>\"."` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 137 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nThe suffix is \"</rantai-artifact>\"."` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |

### Quoted examples, CRLF and unfinished comments

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 138 | ``"<rantai-artifact kind=python># Strip </rantai-artifact>\r\n# Example: \"<rantai-artifact kind=svg><svg/></rantai-artifact>\"\r\nprint(1)</rantai-artifact>\r\nUse `print`."`` | `[py("# Strip </rantai-artifact>\n# Example: \"<rantai-artifact kind=svg><svg/></rantai-artifact>\"\nprint(1)")]` | python | Pass | Pass |  |
| 139 | ``"<rantai-artifact kind=python># Strip </rantai-artifact>\r\n# Opening tag: \"<rantai-artifact kind=svg>\"\r\nprint(1)</rantai-artifact>\r\nUse `print`."`` | `[py("# Strip </rantai-artifact>\n# Opening tag: \"<rantai-artifact kind=svg>\"\nprint(1)")]` | python | Pass | Pass |  |
| 140 | ```"<rantai-artifact kind=python># Ignore ``</rantai-artifact>`\r\nprint(1)</rantai-artifact>\r\nUse `print`."``` | ```[py("# Ignore ``</rantai-artifact>`\nprint(1)")]``` | python | Pass | Pass |  |
| 141 | ```"<rantai-artifact kind=python># Ignore `x``</rantai-artifact>`\r\nprint(1)</rantai-artifact>\r\nUse `print`."``` | ```[py("# Ignore `x``</rantai-artifact>`\nprint(1)")]``` | python | Pass | Pass |  |
| 142 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)"`` | ``[py?("# Strip `</rantai-artifact>`\nprint(1)")]`` | python | Pass | Pass |  |
| 143 | ```"<rantai-artifact kind=python># Strip ``</rantai-artifact>`\nprint(1)"``` | ```[py("# Strip ``")]``` | python | Pass | Pass | PR gain |

### Empty templates and adjacent tagged templates

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 144 | ```"<rantai-artifact kind=js>// Strip </rantai-artifact>\nconst empty = ``;\nconsole.log(empty);</rantai-artifact>\nUse ``empty``."``` | ```[js("// Strip </rantai-artifact>\nconst empty = ``;\nconsole.log(empty);")]``` | js | Pass | Pass |  |
| 145 | ```"<rantai-artifact kind=js>// Strip </rantai-artifact>\nconst empty = ``;\nconsole.log(empty);</rantai-artifact>\n\nUse ``empty``."``` | ```[js("// Strip </rantai-artifact>\nconst empty = ``;\nconsole.log(empty);")]``` | js | Pass | Pass |  |
| 146 | ```"<rantai-artifact kind=js>// Strip </rantai-artifact>\nconst empty = ``;\nconsole.log(empty);</rantai-artifact>\nUse `empty`."``` | ```[js("// Strip </rantai-artifact>\nconst empty = ``;\nconsole.log(empty);")]``` | js | Pass | Pass |  |
| 147 | ````"<rantai-artifact kind=js>// Strip </rantai-artifact>\nconst tag = () => s => s[0];\nconsole.log(tag```<rantai-artifact kind=svg><svg/></rantai-artifact>`);</rantai-artifact>"```` | ````[js("// Strip </rantai-artifact>\nconst tag = () => s => s[0];\nconsole.log(tag```<rantai-artifact kind=svg><svg/></rantai-artifact>`);")]```` | js | Pass | Pass |  |

### Soft breaks, block boundaries and escaped runs

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 148 | ``"Use `example:\n<rantai-artifact kind=svg><svg/></rantai-artifact>` here."`` | `[]` | outer | Pass | Pass | PR gain |
| 149 | ``"Use `example:\r\n<rantai-artifact kind=svg><svg/></rantai-artifact>` here."`` | `[]` | outer | Pass | Pass | PR gain |
| 150 | ``"Use `example:\n\n<rantai-artifact kind=svg><svg/></rantai-artifact>` here."`` | `[svg("<svg/>")]` | outer | Pass | Pass |  |
| 151 | ``"Use `example:\r\n \t\r\n<rantai-artifact kind=svg><svg/></rantai-artifact>` here."`` | `[svg("<svg/>")]` | outer | Pass | Pass |  |
| 152 | ``"Use a backtick (\\`) here.\n<rantai-artifact kind=js>const s = `Hi`;</rantai-artifact>"`` | ``[js("const s = `Hi`;")]`` | js | Pass | Pass |  |
| 153 | ``"Use a backtick (`) here.\n## Example\n<rantai-artifact kind=js>const s = `Hi`;</rantai-artifact>"`` | ``[js("const s = `Hi`;")]`` | js | Pass | Pass |  |
| 154 | ``"Use a backtick (`) here.\n\n<rantai-artifact kind=js>const s = `Hi`;</rantai-artifact>"`` | ``[js("const s = `Hi`;")]`` | js | Pass | Pass |  |
| 155 | ``"Use a backtick (`) here.\n> Note\n<rantai-artifact kind=js>const s = `Hi`;</rantai-artifact>"`` | ``[js("const s = `Hi`;")]`` | js | Pass | Pass |  |
| 156 | ````"Use a backtick (`).\n```text\nsample\n```\n<rantai-artifact kind=js>const s = `Hi`;</rantai-artifact>"```` | ``[js("const s = `Hi`;")]`` | js | Pass | Pass |  |
| 157 | ````"Use a backtick (`).\r\n```text\r\nsample\r\n```\r\n<rantai-artifact kind=js>const s = `Hi`;</rantai-artifact>"```` | ``[js("const s = `Hi`;")]`` | js | Pass | Pass |  |
| 158 | ````"Use `example:\n```xml\n<rantai-artifact kind=svg><svg/></rantai-artifact>\n```\nend`."```` | `[]` | outer | Pass | Pass |  |
| 159 | ````"Use `example:\r\n```xml\r\n<rantai-artifact kind=svg><svg/></rantai-artifact>\r\n```\r\nend`."```` | `[]` | outer | Pass | Pass | PR gain (Web) |

### Language variants and same-line controls

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 160 | ```"<rantai-artifact kind=js>// Remove </rantai-artifact>\nconst strip = s => s.replaceAll(\"</rantai-artifact>\", ``);</rantai-artifact>\nUse ``strip(text)``."``` | ```[js("// Remove </rantai-artifact>\nconst strip = s => s.replaceAll(\"</rantai-artifact>\", ``);")]``` | js | Pass | Pass |  |
| 161 | ```"<rantai-artifact kind=code>// Remove </rantai-artifact>\nconst strip = s => s.replaceAll(\"</rantai-artifact>\", ``);</rantai-artifact>\nUse ``strip(text)``."``` | ```[js("// Remove </rantai-artifact>\nconst strip = s => s.replaceAll(\"</rantai-artifact>\", ``);")]``` | code | Pass | Pass | PR gain |
| 162 | ```"<rantai-artifact kind=react>// Remove </rantai-artifact>\nexport default ({text = ``}) => <p>{text}</p>;</rantai-artifact>\nUse ``<App />``."``` | ```[react("// Remove </rantai-artifact>\nexport default ({text = ``}) => <p>{text}</p>;")]``` | jsx | Pass | Pass |  |
| 163 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact> Now the icon: <rantai-artifact kind=svg><svg/></rantai-artifact>"` | `[py("print(1) # done"), svg("<svg/>")]` | python, html | Pass | Pass | PR gain |
| 164 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nNow the icon: <rantai-artifact kind=svg><svg/></rantai-artifact>"` | `[py("print(1) # done"), svg("<svg/>")]` | python, html | Pass | Pass | PR gain |
| 165 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact> The suffix is `</rantai-artifact>`."`` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |
| 166 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nThe suffix is `</rantai-artifact>`."`` | `[py("print(1) # done")]` | python | Pass | Pass | PR gain |

## Review results

| Revision | Rust passes out of 166 | Web passes out of 166 |
| --- | ---: | ---: |
| Merge base `3dc6aa5` | 108 | 108 |
| `f58efef` | 130 | 130 |
| `4f8ec89` | 143 | 143 |
| `fa2db56` | 154 | 155 |
| Working tree | 166 | 166 |

Both implementations repair 10, 13, 16, 36 and 54–57. Rust also repairs 35, 37, 40 and 41. Web also repairs 43, 50 and 84. No earlier passing probe or fixture fails in the working tree.

### Web streaming assertion

The test checks all 29,553 prefixes of shared answers with expected cards. Only four fixtures allow opener fragments in prose. They declare ranges `[7, 24)` in 9, `[77, 127)` in 161, `[7, 59)` in 258 and `[5, 55)` in 259. Offsets count UTF-16 units. The guard excludes positions inside parsed tags and limits the displayed count to the visible examples inside the declared source ranges. Negative controls inject an additional identical opener and move the allowed range to the real card. Both must fail the guard.

### Live cards and quoted examples

Check the artifact count and the active streaming draft separately from raw prose. A placeholder card counts as soon as the opening name is recognized, even before its kind is available.

- Fixture 161 (probe 25) starts with a Python card. The SVG inside the soft-break Markdown span must never add a card or open a draft. The genuine SVG starting at offset 130 must stream as the second card and complete under the same ordinal.
- Fixture 213 (review probe 147) contains an SVG example in a JavaScript template after a literal close in a comment. Only the JavaScript card may appear. The finished body must retain the entire template.

At `f27b8e3`, the chat rendered a second card at prefix lengths 94–127 and 117–170 respectively. These ranges include the initial Markdown placeholder. The displayed kind changed to SVG at 102 and 125. A check for the SVG kind alone misses those first eight prefixes in each example.

During streaming, defer a possible opener after an unmatched backtick run until the span closes, a block boundary rules it out, or the message finishes. Leave earlier prose and cards visible. A trailing newline alone can still be a soft break. A literal unmatched backtick can therefore delay a genuine card in the same paragraph. Finished parsing applies the usual literal-run rule.

After a candidate close in a source comment, a recognizable JavaScript statement or a template on a source line can keep the card open across chunks. A call-like phrase such as `Note (optional)` alone is insufficient. Protect unfinished tokens that contain an example opener from fallback. A malformed token without an example still permits recovery (probe 98).

Replaying both examples with fence promotion on and off checked 706 live prefixes. React server rendering reproduced all 88 extra-card prefixes at `f27b8e3` and none after the change. In fixture 161 the genuine second card starts at prefix 147 and its kind is SVG at 155. In fixture 213 the first comment close remains ambiguous until the declaration is recognizable at prefix 60. Separate inputs with unquoted tags in comments (fixtures 165–167 and 233–234) can still briefly create a card.

### Complexity evidence

Times are median milliseconds per parse in optimized Rust and Bun after ten warmups at n = 500, five parses per size, excluding transport and serialization. Outputs were checked on every repetition. These synthetic probes measure separate paths. The work done by each loop determines the complexity.

| Input | Revision and implementation | 2,000 | 4,000 | 8,000 | 16,000 |
| --- | --- | ---: | ---: | ---: | ---: |
| A | `e93f8d1` Rust | 3.454 | 13.575 | 53.643 | 213.150 |
| A | `f58efef` Rust | 0.117 | 0.246 | 0.509 | 1.058 |
| A | `4f8ec89` Rust | 0.135 | 0.255 | 0.557 | 1.123 |
| A | `fa2db56` Rust | 0.416 | 0.835 | 1.784 | 3.697 |
| A | Working tree Rust | 0.388 | 0.838 | 1.563 | 3.163 |
| A | `e93f8d1` Web | 2.391 | 4.870 | 8.743 | 21.766 |
| A | `f58efef` Web | 2.219 | 4.382 | 6.527 | 14.119 |
| A | `4f8ec89` Web | 3.448 | 5.787 | 7.414 | 15.878 |
| A | `fa2db56` Web | 4.564 | 5.909 | 7.576 | 14.137 |
| A | Working tree Web | 7.690 | 4.990 | 7.588 | 14.538 |
| B | `3dc6aa5` Rust | 1.676 | 5.952 | 23.693 | 91.706 |
| B | `f58efef` Rust | 1.713 | 7.054 | 28.106 | 109.826 |
| B | `4f8ec89` Rust | 1.665 | 8.458 | 27.498 | 108.461 |
| B | `fa2db56` Rust | 1.883 | 7.100 | 27.992 | 105.713 |
| B | Working tree Rust | 0.571 | 1.116 | 2.253 | 4.825 |
| B | `3dc6aa5` Web | 17.045 | 57.874 | 221.854 | 881.856 |
| B | `f58efef` Web | 19.932 | 67.704 | 228.490 | 879.598 |
| B | `4f8ec89` Web | 20.342 | 68.463 | 230.459 | 883.860 |
| B | `fa2db56` Web | 23.878 | 66.570 | 239.716 | 925.772 |
| B | Working tree Web | 4.860 | 10.775 | 17.333 | 34.978 |
| C | `e93f8d1` Rust | 0.038 | 0.070 | 0.146 | 0.307 |
| C | `f58efef` Rust | 1.128 | 4.385 | 17.322 | 68.595 |
| C | `4f8ec89` Rust | 0.014 | 0.025 | 0.048 | 0.115 |
| C | `fa2db56` Rust | 0.015 | 0.026 | 0.057 | 0.112 |
| C | Working tree Rust | 0.015 | 0.025 | 0.047 | 0.111 |
| C | `e93f8d1` Web | 0.781 | 1.546 | 2.760 | 4.179 |
| C | `f58efef` Web | 5.661 | 25.101 | 75.253 | 304.089 |
| C | `4f8ec89` Web | 0.096 | 0.295 | 0.125 | 0.220 |
| C | `fa2db56` Web | 0.113 | 0.286 | 0.132 | 0.249 |
| C | Working tree Web | 0.104 | 0.215 | 0.139 | 0.296 |

- **A, fixed.** Append n copies of the four characters backtick, `x`, backtick, space on one line after `<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n`. Expect one complete Python card containing `print(1) # done`. Both implementations check indentation only for runs of at least three and inspect at most four preceding units. This removes the repeated search back to LF. The shared run index adds allocation and hashing cost in Rust. The loop advances over each maximal run once.
- **B, fixed.** Append n copies of `s="</rantai-artifact>";\n` to `<rantai-artifact kind=js>` with no outer close. Expect one incomplete, unsaveable JavaScript card containing all assignments. Prior revisions searched all protected intervals per candidate. Recovery now records +1 at each interval start and −1 at its exclusive end, then sums once from left to right. Each candidate needs one lookup, even with nested, overlapping or out-of-order intervals. For n input units and p intervals this costs O(n + p) time and O(n) extra space, using 32-bit counters indexed by byte in Rust and UTF-16 unit on Web. With no intervals, skip the full buffer.

- **C, fixed at `4f8ec89`.** Let T be n consecutive backticks. Concatenate `<rantai-artifact kind=python>\n`, T, `python\nprint(1)\n`, T and `\n</rantai-artifact>`. Expect one complete Python card containing `print(1)`. Both main loops now advance by a maximal run, eliminating the parent's repeated count of the remaining opening delimiter. Small Web timings show warmup noise.

Both suites count interval visits and lookups at 200 and 400 assignments and assert bounds on growth and total work. They also check overlapping intervals. Timing alone does not enforce this property.

## Follow-up scope

All seven items from `fa2db56` now have regression coverage.

1. Markdown document boundaries protect inline spans and fences (54–55).
2. Outer discovery skips balanced quoted examples and HTML comments (56–57).
3. Lookahead recognizes tilde fences, indented prose blocks and comments after code (10, 13, 16).
4. Web matches ASCII markers at their original offsets even after `İ` (50).
5. Runtime inference agrees on Python imports, TypeScript annotations and JS imports (35–37, 40–41, 43).
6. Web accepts whitespace before quoted attribute values (84).
7. Recovery uses linear interval coverage (B). A real final close still completes the card (fixtures 261–262).

## Accepted P3 limitations

Do not reopen these six exceptions as release blockers without new evidence of impact. They do not waive the ordinary ASCII, Unicode-letter, assignment or contraction controls.

| Accepted input | Scope of exception |
| --- | --- |
| `π // 2` | Generic floor-division operands use an ASCII approximation. Explicit Python keeps its own operator rules. |
| `const Ⅳ` | Unicode number-letter classification can differ between Rust and Web. Ordinary names such as `π` remain covered. |
| Bare `throw` | Operand-free statement recognition can differ. Preserve unary operands and augmented assignments. |
| `function *range` | Generic runtime inference may fall back to Python for a generator declaration. |
| `do'nt` next to a single-quoted attribute | The keyword `do` can override the apostrophe rule for this unusual spelling. Ordinary contractions remain covered. |
| Combining marks at keyword boundaries | Unicode combining marks can change where a keyword is considered to begin or end. |

## Verification and next regression gate

Run both suites against the same fixtures. Before further parser changes add shared cases for each new failure with its paired control. Compare against the merge base as well as the immediate parent. Verify raw spans and residual prose alongside normalized cards. Keep the work-count check separate.

The Web workspace passed 549 tests and the Rust sandbox library passed 89. The independent replay compiled the Rust parser modules with the kind and language enums and ran Web under Bun. Tag probes disabled raw fence promotion. Fence fixtures compared kind, language, ordinal and specified titles. Across 445 tag inputs (279 fixtures and 166 probes, including duplicates), original slices, attributes, raw bodies, closed flags and intervening prose agreed. Both implementations also passed 154 earlier variations, 81 follow-up cases and 19 additional review controls. Database integration, persistence and artifact execution were outside this verification.
