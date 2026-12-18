import type { WorkspaceFeaturesDto } from "@rantai/api-client";
import type { RantaiApi } from "../../../lib/api";
import { ImageModelsCard } from "../../images/ImageModelsCard";
import { ErasureCard } from "./ErasureCard";
import { PageHead } from "./PageHead";
import { WorkspaceFeaturesCard } from "./WorkspaceFeaturesCard";

/** Organization-wide general settings: member page access and organization lifecycle. */
export function WorkspaceSection({
  api,
  orgName,
  initialFeatures,
}: {
  api: RantaiApi;
  orgName: string;
  initialFeatures?: WorkspaceFeaturesDto;
}) {
  return (
    <>
      <PageHead
        title="General"
        description="Configure which workspace pages and image models members can use, and manage organization lifecycle."
      />
      <WorkspaceFeaturesCard api={api} {...(initialFeatures ? { initialFeatures } : {})} />
      <ImageModelsCard api={api} />
      <section className="adm-danger" aria-labelledby="adm-danger-title">
        <h2 id="adm-danger-title" className="adm-danger__title">
          Danger zone
        </h2>
        <ErasureCard api={api} orgName={orgName} />
      </section>
    </>
  );
}
