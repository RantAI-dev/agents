import type { ReactNode } from "react";
import type { WorkspaceView } from "./incognito";

/**
 * Holds the active workspace destination. The caller keys it by view, so a switch remounts
 * it and replays the short settle in `motion.css`; chat ↔ thread inside one view does not.
 */
export function ViewStage({ view, children }: { view: WorkspaceView; children: ReactNode }) {
  return (
    <div className="view-stage" data-view={view}>
      {children}
    </div>
  );
}
