# Artifact closing tags and runtime selection

Review target [PR 62](https://github.com/RantAI-dev/agents/pull/62) at `e93f8d15fddb05ca21c8f3d233428f9fad19a493`, compared with `22505a0`.

This is a proposed acceptance contract. The rules describe the required result. The tables distinguish existing fixture guarantees, additional requirements and observed failures. Two regressions at this head lose Python source, even though every shared fixture passes. See probes 68–75 and 91–92.

| Responsibility | Rust under `backend/crates/agents-sandbox/src/` | Web under `frontend/apps/web/src/features/workspace/` |
| --- | --- | --- |
| Answer boundaries, metadata and runtime | `artifact_tags.rs` | `artifactTags.ts` and `artifacts.ts` |
| Scan dispatch, tokens, lookahead, recovery | `artifact_tags/close.rs` | `artifactClose.ts` |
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
| html | html, svg, markdown, md, document | html, svg, markdown, md |
| code | only `kind=code` or `type=code` after both columns miss | — |
| heuristic | all other misses, including mermaid and no kind | — |

An unrecognized nonblank language masks a fence for scan selection. A recognized named kind wins even if a different runtime is explicitly requested. For example, `kind=py language=js` uses Python lexical rules and a JavaScript runtime. Neither late content sniffing nor a runtime guess changes the span.

## Lexical rules inside the body

A protected interval includes its delimiters. Keep all completed inner intervals even when the containing token remains open. A backslash in a language string skips the next character. Ordinary single and double quotes close at the matching unescaped quote, with unescaped LF or end of input ending the attempt as unclosed. Triple quotes match three identical quotes across lines. Mark only completed strings, templates and block comments as protected. These are lexical recognizers. They need no compiler, DOM or execution.

| Scan | What consumes input without exposing embedded tag delimiters |
| --- | --- |
| js | Single and double quotes, backtick templates, `/* … */` through the first terminator. `//` starts a line comment. `#` is ordinary source. |
| jsx | JS rules in root code and brace expressions. Tags, attribute quotes, type arguments and text use the states below. |
| python | Single, double and triple quotes, including prefixed strings. `#` starts a line comment. `//` and `//=` are operators. Backticks in comments are text. |
| json | Double-quoted strings only. No comment, template, single-quote or triple-quote syntax. |
| html | Markup tag interiors, quoted attributes, `<!-- … -->` and script regions. Markdown document kinds also need Markdown example protection in text. |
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
4. A subsequent line comment can itself end with the genuine close. Inspect its close candidates. Never discard the entire line solely because it is a comment. Ignore ordinary apostrophes in it. Return no if neither boundary occurs before the end. Lookahead never publishes spans or mutates the main lexer's state. A presentational blank line after a real close must not change which source the card owns.

| Context | Skip during lookahead | Keep visible |
| --- | --- | --- |
| js and jsx | Completed JS quotes, templates including interpolations, block comments, and Markdown examples in prose | `//` comment candidates. `#` is ordinary, so `## Next` can precede a real opener. No JSX tag stack is started by this lookahead. |
| python | Completed single, double and triple strings including prefixes, and Markdown examples in prose | `#` comment candidates. Floor division never hides later quotes. Backticks have no JS template semantics. |
| code | JS tokens plus triple quotes, Python string prefixes and Markdown examples in prose | Reapply private-name, floor-division and JS-line tests. Inspect both kinds of line comment. Start the suffix without a prior operand or JS evidence and recognize line-start statements again after LF. |
| json, html, heuristic | No line-comment lookahead | Their own structured rules or heuristic apply. HTML script line comments use the separate script-end rule. |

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

**Where the head differs.** At `e93f8d1` the Python helper starts at the candidate's suffix with no knowledge of earlier run ownership. It treats any line-start backtick run of length at least three as a new fence, ignores the info-string restriction and does not recognize tilde fences. It searches across any nonblank lines for matching span runs. JS, JSX and generic code instead use JS templates for backticks, which can accidentally handle odd-length fences. A later line comment currently tests raw openers and closes to LF without examining quotes. The suffix opener predicate accepts tag whitespace or `>` after the name and misses the immediate slash form. Outer discovery handles Markdown fences, blockquotes, indented examples and **one-line** spans, without general quotation or HTML-comment tracking. The Markdown body scanner currently uses HTML rules alone.

## Recovery, incomplete answers and saving

1. If a language scan finds no boundary, revisit valid closes in order excluding protected intervals. In heuristic mode start here with no language intervals. Prefer the first candidate whose next character is neither single quote, double quote, backtick nor backslash. End of input qualifies. If every candidate has a suspicious suffix, take the first unprotected one. A later heuristic choice can never override a structured success.
2. Closed strings, templates, block comments, quoted attributes, HTML comments and finished scripts remain protected during recovery. Retain inner completed tokens in unfinished outer constructs. At this head the Python main pass also records rejected comment lines. JS and generic code leave line comments available to recovery. A broken quote with no protected interval can thus recover a genuine close. A completed literal containing the only marker stays incomplete.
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

At this head Rust `js_module` accepts whitespace after `import` on its own. Web `JS_MODULE` requires whitespace even for compact punctuation and accepts a comma after a default name without checking for a following JS import clause. Rust `pythonish` accepts looser `def` and `from` prefixes than Web. Rust `has_types` checks literal substrings with zero or one space and no right word boundary. Web uses optional whitespace and a boundary. These differences precede the backtick change.

## Existing acceptance coverage

The one-based numbers below refer to [the shared fixture file](../../tests/fixtures/artifact-tags.json) at the reviewed head. Both suites pass all 81 tag cases and 8 fence cases. Replaying the head's tag cases against the parent failed only 80 and 81 in each implementation.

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
| Fence 1–8 | Markdown and SVG ordinals, heading and length criteria, short scripts and output, browser globals, BOM, object-only slides, TSX whitespace and U+2028 heading boundary |

## Additional acceptance probes

Inputs are escaped JSON strings. Expected results list exact normalized bodies in ordinal order, starting at zero. `py`, `js` and `ts` mean code cards with that runtime. Other names mean that kind with null runtime. `?` means incomplete and unsaveable. All other listed cards are complete and parser-saveable. `[]` means zero cards. The scan column describes the expected scan, with `outer` for a rejected opener.

The Rust and Web columns compare each head result to the expected tuple of kind, runtime, body, incomplete flag, save eligibility and ordinal. Web eligibility is derived from completeness and nonblank body. These are proposed additions, outside the committed fixture count. `New` means both implementations passed on the parent and both head implementations fail. `Fixed` means the reverse. An empty change column means unchanged. The probes used archived parser sources from both revisions under `/tmp`, Bun with raw fence promotion disabled, and the Rust tag parser. All 183 head tag results were also checked against the compiled `agents-sandbox` library.

### Python prose and fence boundaries

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\r\n\r\n```xml\r\n</rantai-artifact>\r\n```\r\n"```` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 2 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n```xml title=\"suffix\"\n</rantai-artifact>\n```"```` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 3 | `````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n   ```xml\n</rantai-artifact>\n  ```` \t"````` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 4 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n```xml\n</rantai-artifact>"```` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 5 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nUse `the\n</rantai-artifact>` marker."`` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 6 | ```"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nUse ``a`</rantai-artifact>``."``` | `[py("print(1) # done")]` | python | Pass | Pass |  |
| 7 | `````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n````xml\n```\n</rantai-artifact>\n````"````` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 8 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n```xml\n```x\n</rantai-artifact>\n```"```` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 9 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n```xml\n    ```\n</rantai-artifact>\n```"```` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 10 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n~~~xml\n</rantai-artifact>\n~~~"` | `[py("print(1) # done")]` | python | Fail | Fail |  |
| 11 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n## Using `</rantai-artifact>`"`` | `[py("print(1) # done")]` | python | Fail | Fail |  |
| 12 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n> `</rantai-artifact>`"`` | `[py("print(1) # done")]` | python | Pass | Pass |  |
| 13 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n\n    </rantai-artifact>"` | `[py("print(1) # done")]` | python | Fail | Fail |  |
| 14 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nThe suffix is \"</rantai-artifact>\"."` | `[py("print(1) # done")]` | python | Pass | Pass |  |
| 15 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nType a ` here."`` | `[py("print(1) # done")]` | python | Pass | Pass |  |
| 16 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n<!-- </rantai-artifact> -->"` | `[py("print(1) # done")]` | python | Fail | Fail |  |

### Python comments, real closes and adjacent cards

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 17 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>\nRun `python main.py`."`` | ``[py("# Strip `</rantai-artifact>`\nprint(1)")]`` | python | Fail | Fail | New |
| 18 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>\n \t\nRun `python main.py`."`` | ``[py("# Strip `</rantai-artifact>`\nprint(1)")]`` | python | Pass | Pass |  |
| 19 | ```"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>\nCall ``f()``."``` | ``[py("# Strip `</rantai-artifact>`\nprint(1)")]`` | python | Pass | Pass |  |
| 20 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>"`` | ``[py("# Strip `</rantai-artifact>`\nprint(1)")]`` | python | Pass | Pass |  |
| 21 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\ndef clean(s):\n    return s.removesuffix(\"</rantai-artifact>\")\n</rantai-artifact>\nCall `clean(s)`."`` | ``[py("# Strip `</rantai-artifact>`\ndef clean(s):\n    return s.removesuffix(\"</rantai-artifact>\")")]`` | python | Fail | Fail | New |
| 22 | ```"<rantai-artifact kind=python># Remove ``</rantai-artifact>``\nprint(1)</rantai-artifact>\nUse ``python main.py``."``` | ```[py("# Remove ``</rantai-artifact>``\nprint(1)")]``` | python | Fail | Fail | New |
| 23 | `"<rantai-artifact kind=python># Ignore </rantai-artifact>\nprint(1)\n</rantai-artifact>"` | `[py("# Ignore </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 24 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n```xml\n</rantai-artifact>\n```\n<rantai-artifact kind=svg><svg/></rantai-artifact>"```` | `[py("print(1) # done"), svg("<svg/>")]` | python, html | Pass | Pass | Fixed |
| 25 | ``"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nUse `example:\n<rantai-artifact kind=svg><svg/></rantai-artifact>`.\n<rantai-artifact kind=svg><svg/></rantai-artifact>"`` | `[py("print(1) # done"), svg("<svg/>")]` | python, html | Fail | Fail |  |

### Prose after JS, generic code and JSX

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 26 | ```"<rantai-artifact kind=js>console.log(1) // done</rantai-artifact>\nUse ``</rantai-artifact>``."``` | `[js("console.log(1) // done")]` | js | Fail | Fail |  |
| 27 | ````"<rantai-artifact kind=js>console.log(1) // done</rantai-artifact>\n```xml\n</rantai-artifact>\n```"```` | `[js("console.log(1) // done")]` | js | Pass | Pass |  |
| 28 | ``"<rantai-artifact kind=js>console.log(1) // done</rantai-artifact>\nUse `</rantai-artifact>`."`` | `[js("console.log(1) // done")]` | js | Pass | Pass |  |
| 29 | ```"<rantai-artifact kind=code>print(1) # done</rantai-artifact>\nUse ``</rantai-artifact>``."``` | `[py("print(1) # done")]` | code | Fail | Fail |  |
| 30 | ````"<rantai-artifact kind=code>print(1) # done</rantai-artifact>\n```xml\n</rantai-artifact>\n```"```` | `[py("print(1) # done")]` | code | Pass | Pass |  |
| 31 | ``"<rantai-artifact kind=code>print(1) # done</rantai-artifact>\nUse `</rantai-artifact>`."`` | `[py("print(1) # done")]` | code | Pass | Pass |  |
| 32 | ```"<rantai-artifact kind=react>export default () => null // done</rantai-artifact>\nUse ``</rantai-artifact>``."``` | `[react("export default () => null // done")]` | jsx | Fail | Fail |  |
| 33 | ````"<rantai-artifact kind=react>export default () => null // done</rantai-artifact>\n```xml\n</rantai-artifact>\n```"```` | `[react("export default () => null // done")]` | jsx | Pass | Pass |  |
| 34 | ``"<rantai-artifact kind=react>export default () => null // done</rantai-artifact>\nUse `</rantai-artifact>`."`` | `[react("export default () => null // done")]` | jsx | Pass | Pass |  |

### Runtime, dispatch and metadata

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 35 | `"<rantai-artifact kind=code>import math\nprint(math.pi)</rantai-artifact>"` | `[py("import math\nprint(math.pi)")]` | code | Fail | Pass |  |
| 36 | `"<rantai-artifact kind=code>import os, sys\nprint(sys.platform)</rantai-artifact>"` | `[py("import os, sys\nprint(sys.platform)")]` | code | Fail | Fail |  |
| 37 | `"<rantai-artifact kind=code>import numpy as np\nprint(np.arange(3))</rantai-artifact>"` | `[py("import numpy as np\nprint(np.arange(3))")]` | code | Fail | Pass |  |
| 38 | `"<rantai-artifact kind=code>from math import pi\nprint(pi)</rantai-artifact>"` | `[py("from math import pi\nprint(pi)")]` | code | Pass | Pass |  |
| 39 | `"<rantai-artifact kind=code>import fs from \"node:fs\"</rantai-artifact>"` | `[js("import fs from \"node:fs\"")]` | code | Pass | Pass |  |
| 40 | `"<rantai-artifact kind=code>function f(x:  number) { return x }</rantai-artifact>"` | `[ts("function f(x:  number) { return x }")]` | code | Fail | Pass |  |
| 41 | `"<rantai-artifact kind=code>const config = {value: numberOfItems}</rantai-artifact>"` | `[js("const config = {value: numberOfItems}")]` | code | Fail | Pass |  |
| 42 | `"<rantai-artifact kind=code>export type Row = { id: string }</rantai-artifact>"` | `[ts("export type Row = { id: string }")]` | code | Pass | Pass |  |
| 43 | `"<rantai-artifact kind=code>import{readFile}from \"node:fs\"</rantai-artifact>"` | `[js("import{readFile}from \"node:fs\"")]` | code | Pass | Fail |  |
| 44 | `"<rantai-artifact kind=code language=py>import math</rantai-artifact>"` | `[py("import math")]` | python | Pass | Pass |  |
| 45 | `"<rantai-artifact kind=py language=js>x=10//2; s=\"</rantai-artifact>\"</rantai-artifact>"` | `[js("x=10//2; s=\"</rantai-artifact>\"")]` | python | Pass | Pass |  |
| 46 | `"<rantai-artifact type=js>alert(1)</rantai-artifact>"` | `[js("alert(1)")]` | js | Pass | Pass |  |
| 47 | `"<rantai-artifact kind=code>~~~py\nimport math\n~~~</rantai-artifact>"` | `[py("import math")]` | python | Pass | Pass |  |

### Recovery and example suppression

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 48 | `"<rantai-artifact kind=json>{\"x\":\"</rantai-artifact>\"}</RANTAI-ARTIFACT \t>"` | `[markdown("{\"x\":\"</rantai-artifact>\"}")]` | json | Pass | Pass |  |
| 49 | `"<rantai-artifact kind=notes>Use \"</rantai-artifact>\" here.</rantai-artifact>"` | `[markdown("Use \"</rantai-artifact>\" here.")]` | heuristic | Pass | Pass |  |
| 50 | `"<rantai-artifact kind=notes>İstanbul</rantai-artifact>"` | `[markdown("İstanbul")]` | heuristic | Pass | Fail |  |
| 51 | `"<rantai-artifact kind=js>alert(1)</rantai-art"` | `[js?("alert(1)")]` | js | Pass | Pass |  |
| 52 | `"<rantai-artifact kind=js>let x = \"oops</rantai-artifact>"` | `[js("let x = \"oops")]` | js | Pass | Pass |  |
| 53 | `"<rantai-artifact kind=html><a title=\"</rantai-artifact>\">ok</a></rantai-artifact>"` | `[html("<a title=\"</rantai-artifact>\">ok</a>")]` | html | Pass | Pass |  |
| 54 | ``"<rantai-artifact kind=markdown>Use `</rantai-artifact>`.</rantai-artifact>"`` | ``[markdown("Use `</rantai-artifact>`.")]`` | html | Fail | Fail |  |
| 55 | ````"<rantai-artifact kind=markdown>Example:\n```xml\n</rantai-artifact>\n```</rantai-artifact>"```` | ````[markdown("Example:\n```xml\n</rantai-artifact>\n```")]```` | html | Fail | Fail |  |
| 56 | `"Write \"<rantai-artifact kind=svg><svg/></rantai-artifact>\" here."` | `[]` | outer | Fail | Fail |  |
| 57 | `"<!-- <rantai-artifact kind=svg><svg/></rantai-artifact> -->"` | `[]` | outer | Fail | Fail |  |
| 58 | ``"Use `<rantai-artifact kind=svg><svg/></rantai-artifact>` here."`` | `[]` | outer | Pass | Pass |  |
| 59 | `"<rantai-artifact kind=svg><svg/></rantai-artifact>"` | `[svg("<svg/>")]` | html | Pass | Pass |  |

### Comments, prefixes and nested tokens

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 60 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\n# Example: <rantai-artifact kind=svg><svg/></rantai-artifact>\nprint(1)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\n# Example: <rantai-artifact kind=svg><svg/></rantai-artifact>\nprint(1)")]` | python | Fail | Fail |  |
| 61 | `"<rantai-artifact kind=js>// Literal </rantai-artifact>\n// Example: <rantai-artifact kind=svg><svg/></rantai-artifact>\nconsole.log(1)</rantai-artifact>"` | `[js("// Literal </rantai-artifact>\n// Example: <rantai-artifact kind=svg><svg/></rantai-artifact>\nconsole.log(1)")]` | js | Fail | Fail |  |
| 62 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\nx=fr'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\nx=fr'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)")]` | python | Pass | Pass |  |
| 63 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\nx=RB'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\nx=RB'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)")]` | python | Pass | Pass |  |
| 64 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\nx=u'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\nx=u'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)")]` | python | Pass | Pass |  |
| 65 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\nx=f'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\nx=f'<rantai-artifact kind=svg><svg/></rantai-artifact>'\nprint(x)")]` | python | Pass | Pass |  |
| 66 | `"<rantai-artifact kind=react>export default () => <><p title=\"</rantai-artifact>\">It's {\"</rantai-artifact>\"}</p></></rantai-artifact>"` | `[react("export default () => <><p title=\"</rantai-artifact>\">It's {\"</rantai-artifact>\"}</p></>")]` | jsx | Pass | Pass |  |
| 67 | ``"<rantai-artifact kind=js>const x = `a${{s:\"</rantai-artifact>\"}.s}`"`` | ``[js?("const x = `a${{s:\"</rantai-artifact>\"}.s}`")]`` | js | Pass | Pass |  |

### Wrapper context and round 13 variants

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 68 | ````"<rantai-artifact kind=python>\n```python\n# Strip </rantai-artifact>\nprint(1)\n```\n</rantai-artifact>"```` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Fail | Fail | New |
| 69 | `````"<rantai-artifact kind=python>\n````python\n# Strip </rantai-artifact>\nprint(1)\n````\n</rantai-artifact>"````` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Fail | Fail | New |
| 70 | `"<rantai-artifact kind=python>\n~~~python\n# Strip </rantai-artifact>\nprint(1)\n~~~\n</rantai-artifact>"` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 71 | ````"<rantai-artifact kind=code>\n```python\n# Strip </rantai-artifact>\nprint(1)\n```\n</rantai-artifact>"```` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Fail | Fail | New |
| 72 | `````"<rantai-artifact kind=code>\n````python\n# Strip </rantai-artifact>\nprint(1)\n````\n</rantai-artifact>"````` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Fail | Fail | New |
| 73 | `"<rantai-artifact kind=code>\n~~~python\n# Strip </rantai-artifact>\nprint(1)\n~~~\n</rantai-artifact>"` | `[py("# Strip </rantai-artifact>\nprint(1)")]` | python | Pass | Pass |  |
| 74 | ````"<rantai-artifact kind=python>\n```python\ndef clean(text):\n    # Remove the </rantai-artifact> suffix\n    return text.removesuffix(\"</rantai-artifact>\")\n```\n</rantai-artifact>"```` | `[py("def clean(text):\n    # Remove the </rantai-artifact> suffix\n    return text.removesuffix(\"</rantai-artifact>\")")]` | python | Fail | Fail | New |
| 75 | ``"<rantai-artifact kind=python># Strip the `</rantai-artifact>` marker\ndef clean(text):\n    return text.removesuffix(\"</rantai-artifact>\")\n</rantai-artifact>\nCall `clean(text)` to remove the marker."`` | ``[py("# Strip the `</rantai-artifact>` marker\ndef clean(text):\n    return text.removesuffix(\"</rantai-artifact>\")")]`` | python | Fail | Fail | New |
| 76 | ````"<rantai-artifact kind=python>\n```py\nprint(1) # done\n```\n</rantai-artifact>"```` | `[py("print(1) # done")]` | python | Pass | Pass |  |

### Other lexical and boundary controls

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 77 | `"<rantai-artifact kind=python># Literal </rantai-artifact>\n# Example: <rantai-artifact kind=html>\nprint(1)</rantai-artifact>"` | `[py("# Literal </rantai-artifact>\n# Example: <rantai-artifact kind=html>\nprint(1)")]` | python | Fail | Fail |  |
| 78 | `"<rantai-artifact kind=js>// literal </rantai-artifact>\n/* <rantai-artifact kind=svg><svg/></rantai-artifact> */\nalert(1)</rantai-artifact>"` | `[js("// literal </rantai-artifact>\n/* <rantai-artifact kind=svg><svg/></rantai-artifact> */\nalert(1)")]` | js | Pass | Pass |  |
| 79 | `"<rantai-artifact kind=code>class A { has(x) { return #f in x } #f=\"</rantai-artifact>\" }"` | `[py?("class A { has(x) { return #f in x } #f=\"</rantai-artifact>\" }")]` | code | Pass | Pass |  |
| 80 | `"<rantai-artifact kind=code>x //= 2; s=\"</rantai-artifact>\""` | `[py?("x //= 2; s=\"</rantai-artifact>\"")]` | code | Pass | Pass |  |
| 81 | `"<rantai-artifact kind=python>print(1) # done"` | `[py?("print(1) # done")]` | python | Pass | Pass |  |
| 82 | `"<rantai-artifact kind=js>// done</rantai-artifact> Here's <rantai-artifact kind=svg><svg/></rantai-artifact>"` | `[js("// done"), svg("<svg/>")]` | js, html | Pass | Pass |  |
| 83 | `"<rantai-artifact kind=js>// done</rantai-artifact> <rantai-artifact kind=html>Hi</rantai-artifact>"` | `[js("// done"), html("Hi")]` | js, html | Pass | Pass |  |
| 84 | `"<rantai-artifact kind=js title=    \"x > y\">alert(1)</rantai-artifact>"` | `[js("alert(1)")]` | js | Pass | Fail |  |
| 85 | `"<rantai-artifact kind=html><scripture>ok</scripture></rantai-artifact>"` | `[html("<scripture>ok</scripture>")]` | html | Pass | Pass |  |
| 86 | ````"<rantai-artifact kind=code>\n```js\nconst x=\"</rantai-artifact>\";\n```\n</rantai-artifact>"```` | `[js("const x=\"</rantai-artifact>\";")]` | js | Pass | Pass |  |
| 87 | `"<rantai-artifact kind=code>const a = 1 // done</rantai-artifact>\n## Next <rantai-artifact kind=svg><svg/></rantai-artifact>"` | `[js("const a = 1 // done"), svg("<svg/>")]` | code, html | Pass | Pass |  |

### Ambiguous suffixes and incomplete input

| ID | Escaped input | Expected artifacts | Scan | Rust | Web | Change |
| --- | --- | --- | --- | --- | --- | --- |
| 88 | ````"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n\n    ```\n    </rantai-artifact>\n    ```"```` | `[py("print(1) # done")]` | python | Pass | Pass | Fixed |
| 89 | ``"<rantai-artifact kind=python># literal </rantai-artifact> `\n\nprint(1)</rantai-artifact>\nUse `print`."`` | ``[py("# literal </rantai-artifact> `\n\nprint(1)")]`` | python | Pass | Pass |  |
| 90 | `````"<rantai-artifact kind=js>alert(1) // done</rantai-artifact>\n````xml\n</rantai-artifact>\n````"````` | `[js("alert(1) // done")]` | js | Fail | Fail |  |
| 91 | ``"<rantai-artifact kind=python># Strip `</rantai-artifact>`\nprint(1)</rantai-artifact>\nUse `print`.\n<rantai-artifact kind=svg><svg/></rantai-artifact>"`` | ``[py("# Strip `</rantai-artifact>`\nprint(1)"), svg("<svg/>")]`` | python, html | Fail | Fail | New |
| 92 | ````"<rantai-artifact kind=python>\n```python\n# Literal </rantai-artifact>\nprint(1)\n```\n</rantai-artifact>\nDone."```` | `[py("# Literal </rantai-artifact>\nprint(1)")]` | python | Fail | Fail | New |
| 93 | `"<rantai-artifact kind=python>print(1) # done</rantai-artifact>\nNext:\n<rantai-artifact kind=svg><svg/></rantai-artifact>"` | `[py("print(1) # done"), svg("<svg/>")]` | python, html | Pass | Pass |  |
| 94 | ``"<rantai-artifact kind=js>// literal </rantai-artifact>\nconst x=`a${`<rantai-artifact kind=svg><svg/></rantai-artifact>`}`;</rantai-artifact>"`` | ``[js("// literal </rantai-artifact>\nconst x=`a${`<rantai-artifact kind=svg><svg/></rantai-artifact>`}`;")]`` | js | Pass | Pass |  |
| 95 | `"<rantai-artifact kind=react>class A { #x=\"</rantai-artifact>\" }</rantai-artifact>"` | `[react("class A { #x=\"</rantai-artifact>\" }")]` | jsx | Pass | Pass |  |
| 96 | `"<rantai-artifact kind=python>x=10 // 2; s=\"</rantai-artifact>\""` | `[py?("x=10 // 2; s=\"</rantai-artifact>\"")]` | python | Pass | Pass |  |
| 97 | `"<rantai-artifact kind=deck>{\"title\":\"</rantai-artifact>\",\"slides\":[]}"` | `[deck?("{\"title\":\"</rantai-artifact>\",\"slides\":[]}")]` | json | Pass | Pass |  |
| 98 | `"<rantai-artifact kind=js>alert(1); /* unfinished</rantai-artifact>"` | `[js("alert(1); /* unfinished")]` | js | Pass | Pass |  |
| 99 | `"<rantai-artifact kind=notes>End</rantai-artifact>'"` | `[markdown("End")]` | heuristic | Pass | Pass |  |
| 100 | ````"<rantai-artifact kind=js>// done</rantai-artifact>\n```xml\n</rantai-artifact>"```` | `[js("// done")]` | js | Pass | Pass |  |
| 101 | `"<rantai-artifact kind=code># literal </rantai-artifact>\nx = 8 // 2; s = \"<rantai-artifact kind=svg><svg/></rantai-artifact>\"\nprint(s)</rantai-artifact>"` | `[py("# literal </rantai-artifact>\nx = 8 // 2; s = \"<rantai-artifact kind=svg><svg/></rantai-artifact>\"\nprint(s)")]` | code | Pass | Pass |  |
| 102 | `"<rantai-artifact kind=code>// literal </rantai-artifact>\nclass A { #s /* note */ = \"<rantai-artifact kind=svg><svg/></rantai-artifact>\"; }</rantai-artifact>"` | `[py("// literal </rantai-artifact>\nclass A { #s /* note */ = \"<rantai-artifact kind=svg><svg/></rantai-artifact>\"; }")]` | code | Pass | Pass |  |

## Current violations and release decision

**BLOCK.** Both new P2 failures select an earlier literal as a complete, saveable boundary. Either is sufficient to block. At this head 70/102 additional cases pass in Rust and 71/102 on Web. The parent passes 71 and 72 respectively. Ten cases improve and eleven regress on both sides. These counts describe this targeted set only.

| Severity | Probes with full input above | Observed result and cause |
| --- | --- | --- |
| P2 new | 17, 21, 22, 75, 91 | Removing one blank line from fixture 79 is enough. The trailing backtick of the comment example pairs with the first one in the usage note. The real close is skipped. Probe 75 marks only `# Strip the ` followed by one backtick as saveable. Double runs fail the same way. See `close_lex.rs` lines 221–244 and `artifactCloseLex.ts` lines 164–176. |
| P2 new | 68, 69, 71, 72, 74, 92 | The end of a Python wrapper is treated as the start of an unclosed prose fence. Probe 68 keeps only three backticks followed by `python\n# Strip`. The rest of the script leaks into prose. Both explicit Python and a Python-labeled generic tag fail. See `close_lex.rs` lines 190–219 and `artifactCloseLex.ts` lines 157–162. |
| P2 existing | 10, 11, 13, 16 | Python ending in a comment absorbs its real close and following prose up to an example in a tilde fence, heading, indented block or HTML comment. |
| P2 existing | 26, 29, 32, 90 | JS, generic code and JSX lookahead pair backticks as JS templates. An even-length example delimiter exposes its literal close and absorbs the answer text. |
| P2 existing | 25, 56, 57 | A code span across lines, quoted example or HTML comment creates an extra SVG card. Outer discovery lacks the corresponding exclusion. |
| P2 existing | 60, 61, 77 | A raw opener in a later line comment stops lookahead, splitting one program into two cards. Probe 77 assigns `print(1)` to a spurious HTML card. |
| P2 existing | 54, 55 | A Markdown document about the protocol ends inside inline or fenced code. The HTML scanner sees an exposed close. |
| P2 existing | 35–37 | Rust calls a plain or aliased Python import JavaScript, even with `print`. Web correctly infers Python for 35 and 37. Both incorrectly select JavaScript for `import os, sys`. |
| P2 existing | 40, 41, 43 | Rust misses an annotation with two spaces and mistakes `numberOfItems` for the type `number`. Web infers Python for the compact JS import. |
| P2 existing | 50 | Lowercasing the entire answer expands `İ` on Web. The shifted close offset makes a real closed document incomplete. Rust returns the complete document. |
| P3 existing | 84 | Four spaces between `=` and a quoted title exceed Web's four-character lookbehind including `=`. Web ends the header inside the value and prepends ` y">` to the body. Rust reads the full header. |

### Complexity evidence

Single-process parser times below are medians of five parses in milliseconds, excluding transport and serialization, using optimized Rust and Bun. The generated inputs are synthetic P3 workload probes. Ratios illustrate the issue. The repeated work in the algorithms establishes the complexity violation.

| Input construction, with `n` repetitions | Revision and implementation | 2,000 | 4,000 | 8,000 | 16,000 |
| --- | --- | ---: | ---: | ---: | ---: |
| A | Parent Rust | 0.15 | 0.35 | 0.72 | 1.40 |
| A | Head Rust | 3.56 | 13.58 | 53.33 | 214.46 |
| A | Head Web | 3.99 | 6.93 | 9.01 | 22.07 |
| B | Head Rust | 1.75 | 7.36 | 27.87 | 108.75 |
| B | Head Web | 42.41 | 114.53 | 438.62 | 1710.14 |

- **A, new P3.** Append n copies of the four characters backtick, `x`, backtick, space on one line after `<rantai-artifact kind=python>print(1) # done</rantai-artifact>\n`. Expect one complete Python card containing `print(1) # done`. Rust `skip_md_backticks` searches backward to LF for every run, including runs too short to start fences. This sums to quadratic work. Web also calls `lastIndexOf` on the prefix each time. The Web measurements alone do not establish a quadratic trend for A.
- **B, existing P3.** Append n copies of `s="</rantai-artifact>";\n` to `<rantai-artifact kind=js>` with no outer close. Expect one incomplete, unsaveable JavaScript card containing all assignments. Both fallback implementations linearly search the protected interval list for each candidate. The parent at 16,000 took 106.67 ms in Rust and 871.75 ms on Web.

For a durable gate, count inspected characters and interval visits on n and 2n, including unmatched runs, repeated comments, long lines and unfinished tokens. Bound the work by a constant times total input length. Cache line starts, pair runs within the correct scope, and use monotone protected-interval traversal or an equivalent linear strategy. Avoid repeated whole-suffix lookahead. Wall-clock timings alone are too machine-dependent for a gate.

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

Run both normal suites against the same fixture file. Add the failing probes with paired controls before changing the lexers. In particular, hold the function constant while varying blank lines, single and double runs, wrapping, an immediately following real artifact, and whether the candidate is in source or in prose. A fix must preserve 77–81 and pass both new regression families. Verify raw spans and residual prose as well as the normalized cards. Keep a separate work-count check for complexity.

At the reviewed head, `~/.bun/bin/bun test src/features/workspace` in `frontend/apps/web` passed 340 tests and `cargo test -q -p agents-sandbox --lib` in `backend` passed 87. The scratch comparisons checked parser results only. No DB integration, persistence or actual script execution was exercised.
