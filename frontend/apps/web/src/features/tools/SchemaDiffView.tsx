import { Badge } from "@rantai/ui";

export interface SchemaFieldChange {
  field: string;
  kind: "added" | "removed" | "changed";
  before?: string;
  after?: string;
}

interface JsonSchemaObject {
  properties?: Record<string, Record<string, unknown>>;
  required?: string[];
  additionalProperties?: boolean;
}

function asSchemaObject(raw: unknown): JsonSchemaObject {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) return {};
  return raw as JsonSchemaObject;
}

function summarizeProp(prop: Record<string, unknown> | undefined, required: boolean): string {
  if (!prop) return "—";
  const type = typeof prop.type === "string" ? prop.type : "any";
  const enums = Array.isArray(prop.enum) ? ` [${prop.enum.map(String).join(" | ")}]` : "";
  const req = required ? " (required)" : "";
  const desc =
    typeof prop.description === "string" && prop.description.trim()
      ? ` — ${prop.description.trim()}`
      : "";
  return `${type}${enums}${req}${desc}`;
}

/** Computes a human-readable field-level diff between approved and observed JSON Schemas. */
export function diffJsonSchemas(approvedRaw: unknown, observedRaw: unknown): SchemaFieldChange[] {
  const a = asSchemaObject(approvedRaw);
  const b = asSchemaObject(observedRaw);
  const aProps = a.properties ?? {};
  const bProps = b.properties ?? {};
  const aReq = new Set(Array.isArray(a.required) ? a.required : []);
  const bReq = new Set(Array.isArray(b.required) ? b.required : []);
  const keys = [...new Set([...Object.keys(aProps), ...Object.keys(bProps)])].sort();
  const changes: SchemaFieldChange[] = [];

  for (const field of keys) {
    const inA = Object.prototype.hasOwnProperty.call(aProps, field);
    const inB = Object.prototype.hasOwnProperty.call(bProps, field);
    const before = summarizeProp(aProps[field], aReq.has(field));
    const after = summarizeProp(bProps[field], bReq.has(field));
    if (!inA && inB) {
      changes.push({ field, kind: "added", after });
    } else if (inA && !inB) {
      changes.push({ field, kind: "removed", before });
    } else if (
      JSON.stringify(aProps[field]) !== JSON.stringify(bProps[field]) ||
      aReq.has(field) !== bReq.has(field)
    ) {
      changes.push({ field, kind: "changed", before, after });
    }
  }

  if (a.additionalProperties !== b.additionalProperties) {
    changes.push({
      field: "additionalProperties",
      kind: "changed",
      before: String(a.additionalProperties ?? true),
      after: String(b.additionalProperties ?? true),
    });
  }
  return changes;
}

/** Field-by-field visual schema diff for human drift review (replaces raw SHA-256 hex guessing). */
export function SchemaDiffView({
  approvedSchema,
  observedSchema,
}: {
  approvedSchema: unknown;
  observedSchema: unknown;
}) {
  const changes = diffJsonSchemas(approvedSchema, observedSchema);
  if (changes.length === 0) {
    return (
      <p className="tl-note">
        Schema fingerprint changed upstream (metadata or formatting update); no parameter fields
        were added or removed.
      </p>
    );
  }
  return (
    <ul className="tl-diff" aria-label="Schema changes">
      {changes.map((c) => (
        <li key={c.field} className={`tl-diff__row tl-diff__row--${c.kind}`}>
          <div className="tl-diff__head">
            <span className="rai-mono tl-diff__field">{c.field}</span>
            <Badge
              tone={c.kind === "added" ? "success" : c.kind === "removed" ? "danger" : "warning"}
            >
              {c.kind === "added" ? "Added" : c.kind === "removed" ? "Removed" : "Modified"}
            </Badge>
          </div>
          {c.before ? <div className="tl-diff__line tl-diff__line--old">- {c.before}</div> : null}
          {c.after ? <div className="tl-diff__line tl-diff__line--new">+ {c.after}</div> : null}
        </li>
      ))}
    </ul>
  );
}
