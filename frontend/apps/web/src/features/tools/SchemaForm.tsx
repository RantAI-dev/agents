import { Button, SelectMenu, Switch } from "@rantai/ui";
import { useMemo, useState } from "react";
import { parseArgs } from "./tools";

interface SchemaProperty {
  type?: string;
  description?: string;
  enum?: unknown[];
  default?: unknown;
}

interface ParsedSchema {
  fields: Array<{
    name: string;
    required: boolean;
    prop: SchemaProperty;
  }>;
}

export function extractSchemaFields(schema: unknown): ParsedSchema {
  if (typeof schema !== "object" || schema === null || Array.isArray(schema)) {
    return { fields: [] };
  }
  const obj = schema as { properties?: Record<string, SchemaProperty>; required?: string[] };
  const props = obj.properties;
  if (!props || typeof props !== "object") return { fields: [] };
  const req = new Set(Array.isArray(obj.required) ? obj.required : []);
  const fields = Object.entries(props).map(([name, prop]) => ({
    name,
    required: req.has(name),
    prop: prop ?? {},
  }));
  return { fields };
}

/** Schema-driven typed argument editor with optional raw JSON mode (eliminates raw-JSON guesswork). */
export function SchemaForm({
  schema,
  valueText,
  onChangeText,
  label = "Arguments",
  readOnly = false,
}: {
  schema: unknown;
  valueText: string;
  onChangeText: (nextJson: string) => void;
  label?: string;
  readOnly?: boolean;
}) {
  const { fields } = useMemo(() => extractSchemaFields(schema), [schema]);
  const [rawMode, setRawMode] = useState(fields.length === 0);
  const parsed = useMemo(() => parseArgs(valueText), [valueText]);
  const currentObj =
    parsed.ok &&
    typeof parsed.value === "object" &&
    parsed.value !== null &&
    !Array.isArray(parsed.value)
      ? (parsed.value as Record<string, unknown>)
      : {};

  const setField = (name: string, val: unknown) => {
    const next = { ...currentObj };
    if (val === undefined || val === "") {
      delete next[name];
    } else {
      next[name] = val;
    }
    onChangeText(JSON.stringify(next, null, 2));
  };

  return (
    <div className="tl-sform">
      <div className="tl-sform__head">
        <span className="tl-sform__label">{label}</span>
        {fields.length > 0 ? (
          <Button size="sm" variant="ghost" onClick={() => setRawMode((m) => !m)}>
            {rawMode ? "Form view" : "JSON view"}
          </Button>
        ) : null}
      </div>

      {!rawMode && fields.length > 0 ? (
        <div className="tl-sform__fields">
          {fields.map(({ name, required, prop }) => {
            const val = currentObj[name];
            const id = `sf-${name}`;
            if (Array.isArray(prop.enum) && prop.enum.length > 0) {
              const options = [
                ...(required ? [] : [{ value: "", label: "— Select —" }]),
                ...prop.enum.map((e) => ({ value: String(e), label: String(e) })),
              ];
              return (
                <div key={name} className="cmodal__field">
                  <span>
                    {name}
                    {required ? " *" : ""}
                  </span>
                  <SelectMenu
                    ariaLabel={name}
                    value={val !== undefined ? String(val) : ""}
                    options={options}
                    onChange={(v) => setField(name, v || undefined)}
                  />
                  {prop.description ? (
                    <small className="tl-field-hint">{prop.description}</small>
                  ) : null}
                </div>
              );
            }
            if (prop.type === "boolean") {
              return (
                <div key={name} className="tl-sform__bool">
                  <div>
                    <span className="tl-sform__fname">
                      {name}
                      {required ? " *" : ""}
                    </span>
                    {prop.description ? (
                      <small className="tl-field-hint">{prop.description}</small>
                    ) : null}
                  </div>
                  <Switch
                    checked={Boolean(val)}
                    disabled={readOnly}
                    label={name}
                    onCheckedChange={(checked) => setField(name, checked)}
                  />
                </div>
              );
            }
            if (prop.type === "number" || prop.type === "integer") {
              return (
                <label key={name} htmlFor={id} className="cmodal__field">
                  <span>
                    {name}
                    {required ? " *" : ""}
                  </span>
                  <input
                    id={id}
                    name={name}
                    type="number"
                    step={prop.type === "integer" ? 1 : "any"}
                    readOnly={readOnly}
                    className="cmodal__input"
                    placeholder={prop.description ?? `Enter ${name}…`}
                    value={typeof val === "number" ? String(val) : ""}
                    onChange={(e) => {
                      const raw = e.target.value;
                      setField(name, raw === "" ? undefined : Number(raw));
                    }}
                  />
                  {prop.description ? (
                    <small className="tl-field-hint">{prop.description}</small>
                  ) : null}
                </label>
              );
            }
            return (
              <label key={name} htmlFor={id} className="cmodal__field">
                <span>
                  {name}
                  {required ? " *" : ""}
                </span>
                <input
                  id={id}
                  name={name}
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  readOnly={readOnly}
                  className="cmodal__input"
                  placeholder={prop.description ?? `Enter ${name}…`}
                  value={
                    typeof val === "string" ? val : val !== undefined ? JSON.stringify(val) : ""
                  }
                  onChange={(e) => setField(name, e.target.value)}
                />
                {prop.description ? (
                  <small className="tl-field-hint">{prop.description}</small>
                ) : null}
              </label>
            );
          })}
        </div>
      ) : (
        <textarea
          className="cmodal__input rai-mono tl-json-area"
          rows={4}
          aria-label={`${label} JSON`}
          spellCheck={false}
          readOnly={readOnly}
          value={valueText}
          onChange={(e) => onChangeText(e.target.value)}
        />
      )}
      {!parsed.ok ? (
        <p className="tl-error" role="alert">
          Must be valid JSON.
        </p>
      ) : null}
    </div>
  );
}
