import type { Load } from "./inspector";

/** One pane's loading or failed state; nothing once its data is there. */
export function Pending({ state, what }: { state: Load<unknown>; what: string }) {
  if (state.kind === "loading" || state.kind === "idle") {
    return <p className="kb-note">Loading {what}…</p>;
  }
  if (state.kind === "error") {
    return (
      <p className="kb-doc__error" role="alert">
        {state.message}
      </p>
    );
  }
  return null;
}
