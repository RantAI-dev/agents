import type { DesignSystemDto, PrismDto, RantaiApi } from "@rantai/api-client";
import { useCallback, useEffect, useState } from "react";
import { type Resource, settle } from "../../lib/resource";
import "./prismStudio.css";
import { DesignSystemsPanel } from "./DesignSystemsPanel";
import { PrismStudio } from "./PrismStudio";
import { PrismsGallery, type PromptBriefInput } from "./PrismsGallery";
import { createPrismFrom, duplicatePrismFrom, loadPrisms } from "./prismModel";

export interface PrismsViewProps {
  api: RantaiApi;
  /** Opens straight into a studio (tests, deep links). */
  initialPrismId?: string;
  /** Starts a fresh AI chat with the user's Prism brief + optional Design System. */
  onStartPrismBrief?: ((input: PromptBriefInput) => void) | undefined;
}

export function PrismsView({ api, initialPrismId, onStartPrismBrief }: PrismsViewProps) {
  const [openId, setOpenId] = useState<string | null>(initialPrismId ?? null);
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
    const timer = setTimeout(
      () => {
        void settle(() => loadPrisms(api, searchQuery)).then(setPrisms);
      },
      searchQuery ? 180 : 0,
    );
    return () => clearTimeout(timer);
  }, [api, searchQuery]);

  useEffect(() => {
    void api
      .listDesignSystems()
      .then((page) => setDesignSystemChoices(page.data))
      .catch(() => setDesignSystemChoices([]));
  }, [api]);

  const back = () => {
    reload();
    setOpenId(null);
  };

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
        reload();
        setOpenId(created.id);
      }}
      onDuplicate={async (p) => {
        const copy = await duplicatePrismFrom(api, p.id);
        reload();
        setOpenId(copy.id);
      }}
      onDelete={async (p) => {
        await api.deletePrism(p.id);
        reload();
      }}
    />
  );
}
