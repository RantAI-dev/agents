import type { DesignSystemDto, PrismDto, RantaiApi } from "@rantai/api-client";
import { useCallback, useEffect, useState } from "react";
import { type Resource, settle } from "../../lib/resource";
import "./prismStudio.css";
import { DesignSystemsPanel } from "./DesignSystemsPanel";
import { PrismStudio } from "./PrismStudio";
import { PrismsGallery, type PromptBriefInput } from "./PrismsGallery";
import { createPrismFrom, duplicatePrismFrom, loadPrisms, shownVersion } from "./prismModel";

export interface PrismsViewProps {
  api: RantaiApi;
  /** The open Prism when the address bar holds it; without a router the view keeps its own. */
  prismId?: string | null;
  onOpen?: (prismId: string | null) => void;
  /** Starts a fresh AI chat with the user's Prism brief + optional Design System. */
  onStartPrismBrief?: ((input: PromptBriefInput) => void) | undefined;
}

export function PrismsView({ api, prismId, onOpen, onStartPrismBrief }: PrismsViewProps) {
  const [localId, setLocalId] = useState<string | null>(null);
  const openId = onOpen ? (prismId ?? null) : localId;
  const setOpenId = onOpen ?? setLocalId;
  const [searchQuery, setSearchQuery] = useState("");
  const [prisms, setPrisms] = useState<Resource<PrismDto[]>>({ kind: "loading" });
  const [designSystemChoices, setDesignSystemChoices] = useState<readonly DesignSystemDto[]>([]);

  const reload = useCallback(
    (q = searchQuery) => {
      void settle(() => loadPrisms(api, q)).then(setPrisms);
    },
    [api, searchQuery],
  );

  useEffect(() => {
    if (openId) return;
    const timer = setTimeout(
      () => {
        void settle(() => loadPrisms(api, searchQuery)).then(setPrisms);
      },
      searchQuery ? 180 : 0,
    );
    return () => clearTimeout(timer);
  }, [api, searchQuery, openId]);

  useEffect(() => {
    void api
      .listDesignSystems()
      .then((page) => setDesignSystemChoices(page.data))
      .catch(() => setDesignSystemChoices([]));
  }, [api]);

  const back = () => setOpenId(null);

  if (openId) {
    return <PrismStudio key={openId} api={api} prismId={openId} onBack={back} onDeleted={back} />;
  }
  return (
    <PrismsGallery
      prisms={prisms}
      api={api}
      designSystemChoices={designSystemChoices}
      onRetry={() => reload()}
      onSearchChange={setSearchQuery}
      onOpen={(p) => setOpenId(p.id)}
      onCreateWithPrompt={onStartPrismBrief}
      designSystems={<DesignSystemsPanel api={api} />}
      onCreate={async (input) => {
        const created = await createPrismFrom(api, input);
        setOpenId(created.id);
      }}
      onDuplicate={async (p) => {
        // Nothing published yet: copy the newest, as the person can see it is not ready.
        const copy = await duplicatePrismFrom(
          api,
          p.id,
          shownVersion(p) === null ? { version: p.latestVersion } : {},
        );
        setOpenId(copy.id);
      }}
      onDelete={async (p) => {
        await api.deletePrism(p.id);
        reload();
      }}
    />
  );
}
