import type { UpdateWorkspaceFeaturesRequest, WorkspaceFeaturesDto } from "@rantai/api-client";
import { Button, Card, Segmented, SettingRow, SettingsList, Switch } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, useResource } from "../../../lib/resource";
import {
  MEMBER_ACCESS_MODE_LABEL,
  MEMBER_PAGE_ROWS,
  type MemberAccessMode,
  memberAccessMode,
  memberFlags,
  presetPatch,
} from "../memberAccess";
import { useSaveStatus } from "../saveStatus";
import { Skeleton } from "./LiveState";
import { SaveError, SaveIndicator } from "./SaveFeedback";

const MODE_HINT: Record<MemberAccessMode, string> = {
  "chat-only": "Members chat with published agents and use Creations.",
  hybrid: "A custom mix of pages. Pick a preset to reset all four.",
  "self-serve": "Members build agents, tools and knowledge on their own.",
};

/** Member page access: one preset control plus a switch per page; admins always see everything. */
export function WorkspaceFeaturesCard({
  api,
  initialFeatures,
  onChange,
}: {
  api: RantaiApi;
  initialFeatures?: WorkspaceFeaturesDto;
  /** Called with the server's copy after every successful save. */
  onChange?: (features: WorkspaceFeaturesDto) => void;
}) {
  const [res, reload] = useResource(
    (skip: boolean) =>
      skip ? Promise.resolve(initialFeatures ?? null) : api.getAdminWorkspaceFeatures(),
    Boolean(initialFeatures),
  );
  const [features, setFeatures] = useState<WorkspaceFeaturesDto | null>(initialFeatures ?? null);
  const save = useSaveStatus();

  useEffect(() => {
    if (res.kind === "ready" && res.data) setFeatures(res.data);
  }, [res]);

  const patch = async (body: UpdateWorkspaceFeaturesRequest) => {
    const next = await save.run(() => api.updateAdminWorkspaceFeatures(body));
    if (next) {
      setFeatures(next);
      onChange?.(next);
    }
  };

  const mode = features ? memberAccessMode(memberFlags(features)) : null;

  return (
    <Card
      headingLevel="h2"
      title="Member access"
      description="Admins always see every page."
      actions={<SaveIndicator state={save.state} />}
    >
      <SaveError message={save.error} onDismiss={save.dismissError} />
      {res.kind === "loading" && !features ? (
        <Skeleton what="member access" />
      ) : res.kind === "error" && !features ? (
        <div className="adm-alert" role="alert">
          <span>{failureCopy(res.reason)}</span>
          <Button size="sm" variant="ghost" onClick={reload}>
            Retry
          </Button>
        </div>
      ) : features && mode ? (
        <SettingsList label="Member page access">
          <SettingRow
            className="adm-mode-row"
            title="Mode"
            description={MODE_HINT[mode]}
            control={
              <Segmented<MemberAccessMode>
                label="Member access mode"
                value={mode}
                options={[
                  { value: "chat-only", label: MEMBER_ACCESS_MODE_LABEL["chat-only"] },
                  {
                    value: "hybrid",
                    label: MEMBER_ACCESS_MODE_LABEL.hybrid,
                    disabled: mode !== "hybrid",
                  },
                  { value: "self-serve", label: MEMBER_ACCESS_MODE_LABEL["self-serve"] },
                ]}
                onChange={(next) => {
                  const body = save.saving ? null : presetPatch(next, memberFlags(features));
                  if (body) void patch(body);
                }}
              />
            }
          />
          {MEMBER_PAGE_ROWS.map((row) => (
            <SettingRow
              key={row.key}
              title={row.label}
              description={row.off}
              control={
                <Switch
                  checked={features[row.key]}
                  disabled={save.saving}
                  label={`Members can open ${row.label}`}
                  onCheckedChange={(on) => void patch({ [row.key]: on })}
                />
              }
            />
          ))}
        </SettingsList>
      ) : null}
    </Card>
  );
}
