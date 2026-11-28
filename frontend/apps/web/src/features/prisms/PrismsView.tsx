import type { RantaiApi } from "@rantai/api-client";
import { useState } from "react";
import { useResource } from "../../lib/resource";
import "./prismStudio.css";
import { DesignSystemsPanel } from "./DesignSystemsPanel";
import { PrismStudio } from "./PrismStudio";
import { PrismsGallery } from "./PrismsGallery";
import { createPrismFrom, loadPrisms } from "./prismModel";

export interface PrismsViewProps {
  api: RantaiApi;
  /** Opens straight into a studio (tests, deep links). */
  initialPrismId?: string;
}

export function PrismsView({ api, initialPrismId }: PrismsViewProps) {
  const [openId, setOpenId] = useState<string | null>(initialPrismId ?? null);
  const [prisms, reload] = useResource(loadPrisms, api);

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
      onRetry={reload}
      onOpen={(p) => setOpenId(p.id)}
      designSystems={<DesignSystemsPanel api={api} />}
      onCreate={async (input) => {
        const created = await createPrismFrom(api, input);
        reload();
        setOpenId(created.id);
      }}
    />
  );
}
