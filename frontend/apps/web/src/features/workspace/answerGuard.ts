// What the client does with guardrail frames. The server is the authority: these helpers only
// mirror, in the open thread, what it already persisted (a tombstone or masked text).

/** Why a withdrawn answer is shown as withdrawn; the triggering text is never kept or shown. */
export interface Retraction {
  reasonCode: string;
}

/** Masks `[start, end)` (UTF-16 offsets, which is how JS strings index) as `[label]`. */
export function applyRedaction(content: string, start: number, end: number, label: string): string {
  if (start < 0 || end <= start || end > content.length) return content;
  const tag = `[${label.trim() || "REDACTED"}]`;
  return content.slice(0, start) + tag + content.slice(end);
}

/** The notice copy per reason; unknown reasons fall back to the policy wording. */
export function retractionNotice(reasonCode: string): string {
  if (reasonCode === "pii_input") {
    return "This message wasn't sent to the agent because it contains personal data or a secret your organization blocks. Remove it and try again.";
  }
  if (reasonCode === "safety_input") {
    return "This message wasn't sent to the agent because it breaks your organization's AI policy.";
  }
  if (reasonCode === "safety_unavailable") {
    return "Safety checks are unavailable right now, so this wasn't answered. Try again in a moment.";
  }
  if (reasonCode === "model_refusal") {
    return "The model declined to answer this. Try rephrasing, or pick another agent.";
  }
  if (reasonCode === "pii" || reasonCode === "pii_output") {
    return "This answer was withdrawn because it contained personal information.";
  }
  return "This answer was withdrawn because it broke your organization's AI policy.";
}
