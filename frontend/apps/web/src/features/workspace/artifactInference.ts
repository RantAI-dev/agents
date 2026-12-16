// Runtime inference for code artifacts that name no language. Mirrors `artifact_tags/inference.rs`.

import type { CodeLanguage } from "@rantai/api-client";
import { startsJsLine, startsTsDecl } from "./artifactCloseLex";

const IDENT_START = /^[\p{L}$_]$/u;
const IDENT_CONT = /^[\p{L}\p{N}$_]$/u;
const MODULE_CHAR = /^[\p{L}\p{N}_.]$/u;
const WORD_CHAR = /^[\p{L}\p{N}_]$/u;
const ASCII_WORD = /^[A-Za-z0-9_]$/;
const WS = /^\s$/;

function charAt(text: string, at: number): string {
  const cp = text.codePointAt(at);
  return cp === undefined ? "" : String.fromCodePoint(cp);
}

function charBefore(text: string, at: number): string {
  if (at <= 0) return "";
  const unit = text.charCodeAt(at - 1);
  if (unit >= 0xdc00 && unit <= 0xdfff && at >= 2) {
    const high = text.charCodeAt(at - 2);
    if (high >= 0xd800 && high <= 0xdbff) return text.slice(at - 2, at);
  }
  return text[at - 1] ?? "";
}

function readIdent(text: string, from: number): number {
  let k = from;
  while (k < text.length) {
    const ch = charAt(text, k);
    if (!IDENT_CONT.test(ch)) break;
    k += ch.length;
  }
  return k;
}

function requireFromClause(text: string): boolean {
  const rest = text.trimStart();
  if (!rest.startsWith("from")) return false;
  const afterWord = charAt(rest, 4);
  if (afterWord !== "" && IDENT_CONT.test(afterWord)) return false;
  const quote = rest.slice(4).trimStart()[0];
  return quote === '"' || quote === "'";
}

function parseNamedImport(text: string): boolean {
  if (!text.startsWith("{")) return false;
  const close = text.slice(1).search(/[{};]/) + 1;
  if (close === 0 || text[close] !== "}") return false;
  return requireFromClause(text.slice(close + 1));
}

function parseNamespaceImport(text: string): boolean {
  if (!text.startsWith("*")) return false;
  let rest = text.slice(1).trimStart();
  if (!rest.startsWith("as")) return false;
  const afterAs = charAt(rest, 2);
  if (afterAs !== "" && IDENT_CONT.test(afterAs)) return false;
  rest = rest.slice(2).trimStart();
  if (!IDENT_START.test(charAt(rest, 0))) return false;
  const end = readIdent(rest, 0);
  return requireFromClause(rest.slice(end));
}

function parseDefaultImport(text: string): boolean {
  if (!IDENT_START.test(charAt(text, 0))) return false;
  const end = readIdent(text, 0);
  let tail = text.slice(end).trimStart();
  if (tail.startsWith(",")) {
    tail = tail.slice(1).trimStart();
    if (tail.startsWith("{")) return parseNamedImport(tail);
    if (tail.startsWith("*")) return parseNamespaceImport(tail);
    return false;
  }
  return requireFromClause(tail);
}

function isJsImportLine(line: string): boolean {
  if (!line.startsWith("import")) return false;
  let rest = line.slice(6);
  const first = charAt(rest, 0);
  if (first === "") return false;
  if (!(WS.test(first) || first === "{" || first === "*" || first === '"' || first === "'")) {
    return false;
  }
  rest = rest.trimStart();
  if (rest === "") return false;
  if (rest.startsWith('"') || rest.startsWith("'")) return true;
  let strippedType = false;
  const afterTypeChar = charAt(rest, 4);
  if (
    rest.startsWith("type") &&
    (WS.test(afterTypeChar) || afterTypeChar === "{" || afterTypeChar === "*")
  ) {
    const afterType = WS.test(afterTypeChar) ? rest.slice(4).trimStart() : rest.slice(4);
    if (afterType !== "") {
      rest = afterType;
      strippedType = true;
    }
  }
  if (strippedType && requireFromClause(rest)) return true;
  if (rest.startsWith("{")) return parseNamedImport(rest);
  if (rest.startsWith("*")) return parseNamespaceImport(rest);
  if (IDENT_START.test(charAt(rest, 0))) return parseDefaultImport(rest);
  return false;
}

function hasWordBoundaryCall(body: string, needle: string): boolean {
  for (let from = 0; ; ) {
    const index = body.indexOf(needle, from);
    if (index < 0) return false;
    const prev = charBefore(body, index);
    if (prev === "" || !WORD_CHAR.test(prev)) return true;
    from = index + 1;
  }
}

function jsModule(body: string): boolean {
  // Imports may continue across line breaks after a binding, comma or from.
  let offset = 0;
  for (const line of body.split("\n")) {
    const t = line.trimStart();
    if (t.startsWith("import") && isJsImportLine(body.slice(offset + line.length - t.length)))
      return true;
    offset += line.length + 1;
    const afterExport = t.startsWith("export") ? charAt(t, 6) : "";
    if (afterExport !== "" && WS.test(afterExport)) return true;
  }
  return hasWordBoundaryCall(body, "require(");
}

function startsIdentifier(text: string, at: number, start: RegExp, cont: RegExp): number {
  const ch = charAt(text, at);
  if (ch === "" || !start.test(ch)) return at;
  let k = at + ch.length;
  while (k < text.length) {
    const c = charAt(text, k);
    if (!cont.test(c)) break;
    k += c.length;
  }
  return k;
}

function hasDefCall(rest: string): boolean {
  if (rest === "" || !WS.test(charAt(rest, 0))) return false;
  const body = rest.trimStart();
  const end = startsIdentifier(body, 0, /^[\p{L}_]$/u, /^[\p{L}\p{N}_]$/u);
  return end > 0 && body[end] === "(";
}

function hasDef(t: string): boolean {
  if (t.startsWith("def") && hasDefCall(t.slice(3))) return true;
  if (!t.startsWith("async")) return false;
  const rest = t.slice(5);
  if (rest === "" || !WS.test(charAt(rest, 0))) return false;
  const afterAsync = rest.trimStart();
  return afterAsync.startsWith("def") && hasDefCall(afterAsync.slice(3));
}

function pythonish(body: string): boolean {
  for (const line of body.split(/\r?\n/)) {
    const t = line.trimStart();
    if (t.startsWith("import")) {
      const rest = t.slice(6);
      if (rest !== "" && WS.test(charAt(rest, 0))) {
        const module = rest.trimStart();
        if (MODULE_CHAR.test(charAt(module, 0) || "")) return true;
      }
    }
    if (t.startsWith("from")) {
      const rest = t.slice(4);
      if (rest !== "" && WS.test(charAt(rest, 0))) {
        let module = rest.trimStart();
        let consumed = 0;
        while (consumed < module.length) {
          const ch = charAt(module, consumed);
          if (!MODULE_CHAR.test(ch)) break;
          consumed += ch.length;
        }
        if (consumed > 0) {
          module = module.slice(consumed);
          if (module !== "" && WS.test(charAt(module, 0))) {
            const imp = module.trimStart();
            if (imp.startsWith("import")) {
              const after = charAt(imp, 6);
              if (after === "" || !ASCII_WORD.test(after)) return true;
            }
          }
        }
      }
    }
    if (hasDef(t)) return true;
  }
  return hasWordBoundaryCall(body, "print(");
}

const TYPES_ANNOT = /:\s*(?:string|number|boolean)\b/;

function hasTypes(body: string): boolean {
  if (TYPES_ANNOT.test(body)) return true;
  return body.split(/\r?\n/).some((line) => startsTsDecl(line.trimStart(), 0));
}

/** The runtime of a script that names none. Only for old sources: new ones carry their language. */
export function inferLanguage(body: string): CodeLanguage {
  const module = jsModule(body);
  if (!module && pythonish(body)) return "python";
  if (hasTypes(body)) return "typescript";
  const jsy =
    body.includes("console.") ||
    body.split(/\r?\n/).some((line) => startsJsLine(line.trimStart(), 0));
  if (module || jsy) return "javascript";
  return "python";
}
