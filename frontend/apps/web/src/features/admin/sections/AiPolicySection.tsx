import type { AiPolicy, AiPolicyDto, AiPolicyPatch, RetractedRetention } from "@rantai/api-client";
import { Button, Card, Segmented, SettingRow, SettingsList, type TabItem, Tabs } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, useResource } from "../../../lib/resource";
import { useSaveStatus } from "../saveStatus";
import { SafetyCard, TopicsCard } from "./AiPolicyGuards";
import { InstructionsTab } from "./AiPolicyInstructionsTab";
import { PiiCard } from "./AiPolicyPii";
import { RoutingCard } from "./AiPolicyRouting";
import { useSafetyModel } from "./AiPolicySafetyModel";
import { Skeleton } from "./LiveState";
import { PageHead } from "./PageHead";
import { RoutingTestsCard } from "./RoutingTestsCard";
import { SaveError, SaveIndicator } from "./SaveFeedback";
import "../aiPolicy.css";

/** What every card gets: the current document and a way to save an edited copy. */
export interface PolicyEditor {
  policy: AiPolicy;
  saving: boolean;
  /** A whole policy, or one with `defaults` in patch form (reset, acknowledge). */
  save: (next: AiPolicyPatch) => void;
}

const RETENTION_HINT: Record<RetractedRetention, string> = {
  none: "Withdrawn answers are discarded.",
  hash: "Only a fingerprint is kept, enough to prove what was withdrawn.",
  encrypted: "Kept encrypted for 30 days. Only people who can read the audit log can open it.",
};

export type AiPolicyTab = "routing" | "instructions" | "personal-data" | "safety";

const TABS: ReadonlyArray<TabItem<AiPolicyTab>> = [
  { id: "routing", label: "Routing" },
  { id: "instructions", label: "Instructions" },
  { id: "personal-data", label: "Personal data" },
  { id: "safety", label: "Safety" },
];

/** Admin → AI policy, one tab each: routing, instructions, personal data, and safety. */
export function AiPolicySection({
  api,
  initialTab = "routing",
}: {
  api: RantaiApi;
  initialTab?: AiPolicyTab;
}) {
  const [tab, setTab] = useState<AiPolicyTab>(initialTab);
  const [res, reload] = useResource(() => api.getAdminAiPolicy(), null);
  const [dto, setDto] = useState<AiPolicyDto | null>(null);
  const save = useSaveStatus();
  const safety = useSafetyModel(api);

  useEffect(() => {
    if (res.kind === "ready") setDto(res.data);
  }, [res]);

  const editor: PolicyEditor | null = dto
    ? {
        policy: dto.policy,
        saving: save.saving,
        save: (next) => {
          if (save.saving) return;
          void save
            .run(() => api.updateAdminAiPolicy({ policy: next, expectedVersion: dto.version }))
            .then((saved) => {
              if (saved) setDto(saved);
              // Someone else saved first: show their version; the error explains why.
              else reload();
            });
        },
      }
    : null;

  return (
    <>
      <PageHead
        title="AI policy"
        description="Choose which agent answers, and what people may send and receive."
        actions={<SaveIndicator state={save.state} />}
      />
      <SaveError message={save.error} onDismiss={save.dismissError} />
      {res.kind === "loading" && !dto ? (
        <Skeleton what="AI policy" />
      ) : res.kind === "error" && !dto ? (
        <div className="adm-alert" role="alert">
          <span>{failureCopy(res.reason)}</span>
          <Button size="sm" variant="ghost" onClick={reload}>
            Retry
          </Button>
        </div>
      ) : editor && dto ? (
        <Tabs label="AI policy" items={TABS} value={tab} onChange={setTab}>
          <div className="aip">
            {tab === "routing" ? (
              <>
                <RoutingCard api={api} editor={editor} dto={dto} />
                <RoutingTestsCard api={api} dto={dto} />
              </>
            ) : tab === "instructions" ? (
              <InstructionsTab api={api} editor={editor} version={dto.version} />
            ) : tab === "personal-data" ? (
              <PiiCard editor={editor} />
            ) : (
              <>
                <TopicsCard editor={editor} />
                <SafetyCard
                  api={api}
                  editor={editor}
                  model={safety.model}
                  onModelChange={safety.setModel}
                />
                <RetentionCard editor={editor} />
              </>
            )}
          </div>
        </Tabs>
      ) : null}
    </>
  );
}

function RetentionCard({ editor }: { editor: PolicyEditor }) {
  const { policy, saving, save } = editor;
  return (
    <Card
      headingLevel="h2"
      title="Withdrawn answers"
      description="Withdrawn answers never go back to an agent. Choose what is kept for review."
    >
      <SettingsList label="Withdrawn answers">
        <SettingRow
          title="Keep"
          description={RETENTION_HINT[policy.retractedRetention]}
          control={
            <Segmented<RetractedRetention>
              label="What to keep of withdrawn answers"
              value={policy.retractedRetention}
              options={[
                { value: "none", label: "Nothing" },
                { value: "hash", label: "Fingerprint" },
                { value: "encrypted", label: "Encrypted copy" },
              ]}
              onChange={(retractedRetention) => {
                if (!saving) save({ ...policy, retractedRetention });
              }}
            />
          }
        />
      </SettingsList>
    </Card>
  );
}
