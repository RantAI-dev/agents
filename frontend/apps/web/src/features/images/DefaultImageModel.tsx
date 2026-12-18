import { Button, SelectMenu } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf, useResource } from "../../lib/resource";
import { LiveNote, Row, Section } from "../settings/Row";

type PreferenceApi = Pick<
  RantaiApi,
  "listImageModels" | "getImagePreferences" | "setDefaultImageModel"
>;

/** Empty value: no personal choice, so the workspace default applies. */
const WORKSPACE = "";

/** The model an image proposal starts with, unless the chat model picks one. */
export function DefaultImageModelSection({ api }: { api: PreferenceApi }) {
  const [res, reload] = useResource(
    () => Promise.all([api.listImageModels(), api.getImagePreferences()]),
    api,
  );
  const [value, setValue] = useState<string | null>(null);
  const [status, setStatus] = useState<"idle" | "saving" | "saved" | "error">("idle");
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (res.kind === "ready") setValue(res.data[1].defaultImageModel ?? WORKSPACE);
  }, [res]);

  const models = res.kind === "ready" ? res.data[0].data : [];
  const workspaceDefault = models.find((m) => m.isDefault)?.displayName;
  const save = async (next: string) => {
    const before = value;
    setValue(next);
    setStatus("saving");
    try {
      await api.setDefaultImageModel(next === WORKSPACE ? null : next);
      setStatus("saved");
    } catch (err) {
      setValue(before);
      setStatus("error");
      setError(failureOf(err).message);
    }
  };

  return (
    <Section title="Images">
      {res.kind === "loading" ? (
        <LiveNote>Loading image models…</LiveNote>
      ) : res.kind === "error" ? (
        <div className="s-form__actions">
          <LiveNote tone="danger">Couldn’t load image models.</LiveNote>
          <Button size="sm" variant="ghost" onClick={reload}>
            Retry
          </Button>
        </div>
      ) : models.length === 0 ? (
        <Row
          label="Default image model"
          description="Image generation is off in this workspace. An admin can turn it on."
        />
      ) : (
        <Row
          label="Default image model"
          description="New image proposals start with this model. You can switch before generating."
        >
          <SelectMenu
            ariaLabel="Default image model"
            value={value ?? WORKSPACE}
            disabled={status === "saving" || value === null}
            options={[
              {
                value: WORKSPACE,
                label: workspaceDefault
                  ? `Workspace default (${workspaceDefault})`
                  : "Workspace default",
              },
              ...models.map((m) => ({ value: m.key, label: m.displayName, hint: m.strengthNote })),
            ]}
            onChange={(next) => void save(next)}
          />
        </Row>
      )}
      {status === "saving" ? <LiveNote>Saving…</LiveNote> : null}
      {status === "saved" ? <LiveNote>Saved</LiveNote> : null}
      {status === "error" ? <LiveNote tone="danger">{error ?? "Couldn’t save."}</LiveNote> : null}
    </Section>
  );
}
