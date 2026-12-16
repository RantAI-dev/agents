import { Button, Icon, Segmented, SelectMenu } from "@rantai/ui";
import { useEffect, useId, useState } from "react";
import "./motionRevise.css";
import type { EditProblem, MotionEditor } from "./editStore";
import {
  EASE_LABELS,
  type EditGroup,
  FONTS,
  KEY_LABELS,
  WEIGHTS,
  isPreset,
  opKey,
  opLabel,
} from "./inspectModel";
import {
  type Ease,
  type MotionKey,
  type MotionLayer,
  type MotionScene,
  TRANSFORM_PROPERTIES,
  type TextLayer,
} from "./scene";
import type { MotionReview } from "./useMotionReview";

const GROUP_LABELS: Record<EditGroup, string> = {
  text: "Text",
  style: "Style",
  motion: "Motion",
  shot: "Shot",
};

const NONE = "";

/** Direct edits on the latest version: pick a layer, change allowlisted fields, save a version. */
export function MotionInspector({ review }: { review: MotionReview }) {
  const { editor } = review;
  const scene = editor.scene ?? review.sceneFor(editor.base);
  const at = editor.selected;
  const busy = editor.saving;

  if (!editor.onLatest && editor.ops.length === 0) {
    return (
      <section className="mr-revise" aria-label="Edit">
        <div className="mr-revise__body">
          <h3 className="mr-revise__title">Editing starts from the latest version</h3>
          <p className="mr-revise__lede">{`You're viewing v${review.version}. Edits save on top of v${review.latest}.`}</p>
          <div>
            <Button variant="secondary" onClick={() => review.selectVersion(review.latest)}>
              {`Go to v${review.latest}`}
            </Button>
          </div>
        </div>
      </section>
    );
  }

  return (
    <section className="mr-revise" aria-label="Edit">
      <div className="mr-revise__body">
        <header>
          <h3 className="mr-revise__title">Edit</h3>
          <p className="mr-revise__lede">
            {`Changes preview on the film and save as v${review.latest + 1}.`}
          </p>
        </header>

        <div className="mi-field">
          <span>Layer</span>
          <SelectMenu
            ariaLabel="Layer"
            value={at?.layer.id ?? NONE}
            disabled={busy || !scene}
            options={[
              ...(at ? [] : [{ value: NONE, label: "Choose a layer, or click it on the film" }]),
              ...layerOptions(scene),
            ]}
            onChange={(id) => editor.select(id || null)}
          />
        </div>

        {at ? (
          <>
            {editor.groups.length > 1 ? (
              <Segmented
                label="Property group"
                value={editor.group}
                options={editor.groups.map((g) => ({ value: g, label: GROUP_LABELS[g] }))}
                onChange={(g) => editor.setGroup(g as EditGroup)}
              />
            ) : null}
            <fieldset className="mi-group" disabled={busy}>
              <legend className="sr-only">{GROUP_LABELS[editor.group]}</legend>
              {editor.group === "text" && at.layer.type === "text" ? (
                <TextFields layer={at.layer} editor={editor} />
              ) : editor.group === "style" ? (
                <StyleFields layer={at.layer} editor={editor} />
              ) : editor.group === "motion" ? (
                <MotionFields layer={at.layer} editor={editor} />
              ) : (
                <ShotFields
                  frames={at.shot.durationFrames}
                  fps={scene?.fps ?? 30}
                  editor={editor}
                />
              )}
            </fieldset>
          </>
        ) : (
          <p className="mr-revise__lede">Select a layer to change its text, style or timing.</p>
        )}

        {editor.ops.length > 0 && scene ? <Pending editor={editor} scene={scene} /> : null}
        {editor.draftProblem ? (
          <p className="mr-problem" role="alert">
            <span>
              <b>These edits don't play.</b>{" "}
              {`The film would be invalid at ${editor.draftProblem.path || "the root"}. Undo the last change.`}
            </span>
          </p>
        ) : null}
        <EditProblemNote problem={editor.problem} editor={editor} />
      </div>
      <div className="mr-actions">
        <Button variant="ghost" disabled={busy || editor.ops.length === 0} onClick={editor.discard}>
          Discard
        </Button>
        <Button
          variant="primary"
          disabled={
            busy ||
            editor.ops.length === 0 ||
            editor.draftProblem !== null ||
            editor.problem?.kind === "newer" ||
            editor.needsApproval.some((n) => !editor.approvals.has(n))
          }
          onClick={() => void editor.save()}
        >
          {busy ? "Saving…" : "Save version"}
        </Button>
      </div>
    </section>
  );
}

function layerOptions(scene: MotionScene | null) {
  return (scene?.scenes ?? []).flatMap((shot) =>
    [...shot.layers]
      .filter((l) => l.selectable !== false)
      .sort((a, b) => b.z - a.z)
      .map((l) => ({ value: l.id, label: `${l.name.trim() || l.id} · ${shot.name}` })),
  );
}

function TextFields({ layer, editor }: { layer: TextLayer; editor: MotionEditor }) {
  return (
    <label className="mi-field">
      <span>Text</span>
      <textarea
        className="mi-input"
        value={layer.text}
        maxLength={500}
        onChange={(e) => editor.setText(e.currentTarget.value)}
      />
    </label>
  );
}

const ALIGNS = [
  { value: "left", label: "Left" },
  { value: "center", label: "Center" },
  { value: "right", label: "Right" },
] as const;

function StyleFields({ layer, editor }: { layer: MotionLayer; editor: MotionEditor }) {
  if (layer.type === "shape") {
    return typeof layer.fill === "string" ? (
      <ColorField label="Fill" value={layer.fill} onChange={(v) => editor.setStyle("fill", v)} />
    ) : (
      <p className="mr-revise__lede">This shape uses a gradient. Ask the agent to change it.</p>
    );
  }
  if (layer.type !== "text") return null;
  const { style } = layer;
  return (
    <>
      <div className="mi-row">
        <div className="mi-field">
          <span>Font</span>
          <SelectMenu
            ariaLabel="Font"
            value={style.font}
            options={
              FONTS.some((f) => f.value === style.font)
                ? FONTS
                : [...FONTS, { value: style.font, label: style.font }]
            }
            onChange={(v) => editor.setStyle("style.font", v)}
          />
        </div>
        <NumberField
          label="Size"
          value={style.size}
          min={4}
          max={1000}
          onCommit={(v) => editor.setStyle("style.size", v)}
        />
        <div className="mi-field">
          <span>Weight</span>
          <SelectMenu
            ariaLabel="Weight"
            value={String(style.weight)}
            options={WEIGHTS.map((w) => ({ value: String(w), label: String(w) }))}
            onChange={(v) => editor.setStyle("style.weight", Number(v))}
          />
        </div>
      </div>
      <div className="mi-row">
        {typeof style.fill === "string" ? (
          <ColorField
            label="Color"
            value={style.fill}
            onChange={(v) => editor.setStyle("style.fill", v)}
          />
        ) : null}
        <Segmented
          label="Alignment"
          value={style.align ?? "left"}
          options={ALIGNS.map((a) => ({ value: a.value, label: a.label }))}
          onChange={(v) => editor.setStyle("style.align", v)}
        />
      </div>
    </>
  );
}

function ColorField({
  label,
  value,
  onChange,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
}) {
  // The native picker speaks #rrggbb; other CSS colors show as black until changed.
  const hex = /^#[0-9a-f]{6}$/i.test(value) ? value : "#000000";
  return (
    <label className="mi-field">
      <span>{label}</span>
      <input
        type="color"
        className="mi-input mi-input--color"
        value={hex}
        onChange={(e) => onChange(e.currentTarget.value)}
      />
    </label>
  );
}

/** A number typed freely and sent only once it is a valid value. */
function NumberField({
  label,
  value,
  min,
  max,
  step = 1,
  onCommit,
  hideLabel = false,
}: {
  label: string;
  value: number;
  min: number;
  max: number;
  step?: number;
  onCommit: (value: number) => void;
  hideLabel?: boolean;
}) {
  const id = useId();
  const [text, setText] = useState(String(value));
  useEffect(() => setText(String(value)), [value]);
  const input = (
    <input
      id={id}
      type="number"
      inputMode="decimal"
      className="mi-input mi-input--num"
      aria-label={hideLabel ? label : undefined}
      value={text}
      min={min}
      max={max}
      step={step}
      onChange={(e) => {
        const next = e.currentTarget.value;
        setText(next);
        const n = Number(next);
        if (next.trim() !== "" && Number.isFinite(n) && n >= min && n <= max) onCommit(n);
      }}
      onBlur={() => setText(String(value))}
    />
  );
  if (hideLabel) return input;
  return (
    <div className="mi-field">
      <label htmlFor={id}>{label}</label>
      {input}
    </div>
  );
}

const EASE_OPTIONS = Object.entries(EASE_LABELS).map(([value, label]) => ({ value, label }));
const CUSTOM = "custom";

function MotionFields({ layer, editor }: { layer: MotionLayer; editor: MotionEditor }) {
  const animated = TRANSFORM_PROPERTIES.filter((p) => (layer.keys?.[p]?.length ?? 0) > 0);
  if (animated.length === 0) {
    return <p className="mr-revise__lede">This layer doesn't move. Ask the agent to animate it.</p>;
  }
  return (
    <>
      {animated.map((property) => {
        const keys = layer.keys?.[property] ?? [];
        const change = (i: number, patch: Partial<MotionKey>) =>
          editor.setKeys(
            property,
            keys.map((k, j) => (j === i ? { ...k, ...patch } : k)),
          );
        return (
          <table key={property} className="mi-keys">
            <caption className="mi-keys__caption">{KEY_LABELS[property]}</caption>
            <thead>
              <tr>
                <th scope="col">Frame</th>
                <th scope="col">Value</th>
                <th scope="col">Easing</th>
              </tr>
            </thead>
            <tbody>
              {keys.map((k, i) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: keys have no id and their frames are being edited; position is the identity that keeps focus
                <tr key={`${property}-${i}`}>
                  <td>
                    <NumberField
                      hideLabel
                      label={`${KEY_LABELS[property]} key ${i + 1} frame`}
                      value={k.frame}
                      min={(keys[i - 1]?.frame ?? -1) + 1}
                      max={(keys[i + 1]?.frame ?? 100_000) - 1}
                      onCommit={(frame) => change(i, { frame: Math.round(frame) })}
                    />
                  </td>
                  <td>
                    <NumberField
                      hideLabel
                      label={`${KEY_LABELS[property]} key ${i + 1} value`}
                      value={k.value}
                      min={-100_000}
                      max={100_000}
                      step={property === "opacity" || property.startsWith("scale") ? 0.05 : 1}
                      onCommit={(value) => change(i, { value })}
                    />
                  </td>
                  <td>
                    <EaseSelect
                      label={`${KEY_LABELS[property]} key ${i + 1} easing`}
                      ease={k.ease}
                      onChange={(ease) => change(i, { ease })}
                    />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        );
      })}
    </>
  );
}

function EaseSelect({
  label,
  ease,
  onChange,
}: {
  label: string;
  ease: Ease;
  onChange: (ease: Ease) => void;
}) {
  // A schema-2 curve stays as it is unless a preset replaces it.
  const preset = isPreset(ease);
  return (
    <SelectMenu
      ariaLabel={label}
      variant="inline"
      value={preset ? ease : CUSTOM}
      options={preset ? EASE_OPTIONS : [{ value: CUSTOM, label: "Custom curve" }, ...EASE_OPTIONS]}
      onChange={(v) => {
        if (v !== CUSTOM) onChange(v as Ease);
      }}
    />
  );
}

function ShotFields({
  frames,
  fps,
  editor,
}: {
  frames: number;
  fps: number;
  editor: MotionEditor;
}) {
  const needs = editor.needsApproval.includes("setShotDuration");
  return (
    <>
      <NumberField
        label="Shot length (seconds)"
        value={Math.round((frames / fps) * 100) / 100}
        min={1 / fps}
        max={600}
        step={0.1}
        onCommit={(s) => editor.setShotDuration(Math.max(1, Math.round(s * fps)))}
      />
      <p className="mr-revise__meta">Later shots move with it, and the film's length changes.</p>
      {needs ? (
        <label className="mr-choice">
          <input
            type="checkbox"
            checked={editor.approvals.has("setShotDuration")}
            onChange={(e) => editor.approve("setShotDuration", e.currentTarget.checked)}
          />
          <span>
            Allow changing the film's length
            <small>Required to save a new shot length.</small>
          </span>
        </label>
      ) : null}
    </>
  );
}

function Pending({ editor, scene }: { editor: MotionEditor; scene: MotionScene }) {
  return (
    <div>
      <p className="mr-revise__label">
        {editor.ops.length === 1 ? "1 unsaved change" : `${editor.ops.length} unsaved changes`}
      </p>
      <ul className="mr-revise__list">
        {editor.ops.map((op) => {
          const key = opKey(op);
          const label = opLabel(op, scene);
          return (
            <li key={key} className="mi-pending">
              <span className="mr-revise__item">{label}</span>
              <Button
                size="sm"
                variant="ghost"
                iconOnly
                aria-label={`Undo ${label}`}
                icon={<Icon name="x" size={12} />}
                disabled={editor.saving}
                onClick={() => editor.remove(key)}
              />
            </li>
          );
        })}
      </ul>
    </div>
  );
}

const EDIT_PROBLEM_COPY: Record<EditProblem["kind"], string> = {
  newer: "There's a newer version. Nothing was saved; your edits are kept.",
  approval: "Allow the shot-length change before saving.",
  invalid: "The server refused these edits as invalid. Nothing was saved.",
  denied: "You can't edit this film anymore.",
  offline: "Couldn't reach the server. Nothing was saved; try again.",
};

function EditProblemNote({
  problem,
  editor,
}: { problem: EditProblem | null; editor: MotionEditor }) {
  if (!problem) return null;
  return (
    <div className="mr-problem" role="alert">
      <span>
        {EDIT_PROBLEM_COPY[problem.kind]}
        {problem.kind === "invalid" && problem.path ? (
          <span className="rai-mono">{` (${problem.path})`}</span>
        ) : null}
      </span>
      {problem.kind === "newer" ? (
        <button type="button" className="mr-link" onClick={editor.moveToLatest}>
          Move my edits to the latest version
        </button>
      ) : null}
    </div>
  );
}
