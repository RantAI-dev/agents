import type { ImageModelDto, ImageProposalDto } from "@rantai/api-client";
import { Button, Icon, SelectMenu, Switch } from "@rantai/ui";
import { useId } from "react";
import { useResource } from "../../lib/resource";
import { ImageJobStatus } from "./ImageJobStatus";
import type { ProposalState } from "./proposalController";
import { DECLINED_COPY, creditsLabel, isExpired, pickerOptions, sameDraft } from "./proposalModel";
import { type ImageCardApi, useNowAfter, useProposalController } from "./useImageGeneration";

interface Props {
  api: ImageCardApi;
  chatId: string;
  proposal: ImageProposalDto;
  /** Sends a normal chat message; `undefined` while the chat is busy. */
  ask?: ((text: string) => void) | undefined;
  /** The server recorded the decline; `kind` says what the person wants instead. */
  onDeclined: (kind: "skip" | "useExisting") => void;
}

function statusLine(s: ProposalState, expired: boolean): string {
  if (s.closed) return s.closed;
  if (s.approving) return "Starting…";
  if (s.declining) return "Declining…";
  if (s.declineError) return s.declineError;
  if (s.quoting) return "Updating the price…";
  if (s.quoteError) return s.quoteError;
  if (s.approveError) return s.approveError;
  if (expired) return "This price expired. Refresh it to continue.";
  if (s.priceChanged)
    return `The price changed to ${creditsLabel(s.quote.maxCredits)}. Generate again to confirm.`;
  return "";
}

/** Everything the chosen model lets the person change, priced again on every edit. */
export function ImageProposalCard({ api, chatId, proposal, ask, onDeclined }: Props) {
  const [models, reloadModels] = useResource(() => api.listImageModels(), api);
  const list: readonly ImageModelDto[] = models.kind === "ready" ? models.data.data : [];
  const controller = useProposalController(api, chatId, proposal, list);
  const s = controller.get();
  const now = useNowAfter(s.quote.expiresAt);
  const promptId = useId();
  const statusId = useId();

  if (s.job) {
    return (
      <ImageJobStatus
        api={api}
        jobId={s.job.id}
        initial={s.job}
        prompt={s.draft.prompt}
        ask={ask}
      />
    );
  }

  if (s.declined) return <output className="img-job__status">{DECLINED_COPY}</output>;

  const decline = (kind: "skip" | "useExisting") => {
    void controller
      .decline(kind === "skip" ? "skip" : "use_existing")
      .then((ok) => ok && onDeclined(kind));
  };
  const model = list.find((m) => m.key === s.draft.model);
  const caps = model?.capabilities;
  const expired = isExpired(s.quote, now);
  const locked = Boolean(s.closed) || s.approving || s.declining;
  const settings = s.draft.settings;
  const shown = sameDraft(s.draft, s.quote.draft) && !s.quoting;
  const line = statusLine(s, expired);
  // A model turned off since the proposal is never offered again; the person picks another.
  const modelGone = models.kind === "ready" && !model;

  return (
    <section className="img-prop" aria-label="Image proposal" aria-busy={s.quoting || s.approving}>
      <header className="img-prop__head">
        <Icon name="image" size={15} />
        <span className="img-prop__title">
          {proposal.placement ? `Image for ${proposal.placement}` : "New image"}
        </span>
        <span className="img-prop__cost" aria-describedby={statusId}>
          {shown ? `Up to ${creditsLabel(s.quote.maxCredits)}` : "Pricing…"}
        </span>
      </header>

      <label className="img-prop__label" htmlFor={promptId}>
        Prompt
      </label>
      <textarea
        id={promptId}
        className="img-prop__prompt"
        rows={3}
        value={s.draft.prompt}
        disabled={locked}
        maxLength={caps?.maxPromptLength}
        onChange={(e) => controller.edit({ prompt: e.target.value })}
      />

      <div className="img-prop__controls">
        <div className="img-field img-field--wide">
          <span className="img-field__label">Model</span>
          <SelectMenu
            ariaLabel="Image model"
            value={s.draft.model}
            options={pickerOptions(list)}
            {...(modelGone ? { display: "Choose a model" } : {})}
            disabled={locked || models.kind !== "ready"}
            onChange={(key) => controller.edit({ model: key })}
          />
        </div>
        {caps && caps.aspectRatios.length > 0 ? (
          <div className="img-field">
            <span className="img-field__label">Aspect</span>
            <SelectMenu
              ariaLabel="Aspect ratio"
              value={s.draft.aspectRatio}
              options={caps.aspectRatios.map((r) => ({ value: r, label: r }))}
              disabled={locked}
              onChange={(aspectRatio) => controller.edit({ aspectRatio })}
            />
          </div>
        ) : null}
        {caps && caps.sizeTiers.length > 0 ? (
          <div className="img-field">
            <span className="img-field__label">Size</span>
            <SelectMenu
              ariaLabel="Size"
              value={settings.size ?? caps.sizeTiers[0] ?? ""}
              options={caps.sizeTiers.map((t) => ({ value: t, label: t }))}
              disabled={locked}
              onChange={(size) => controller.edit({ settings: { ...settings, size } })}
            />
          </div>
        ) : null}
        {caps?.supportsTransparentBackground ? (
          <div className="img-field img-field--switch">
            <span className="img-field__label">Transparent</span>
            <Switch
              label="Transparent background"
              checked={settings.background === "transparent"}
              disabled={locked}
              onCheckedChange={(on) =>
                controller.edit({
                  settings: { ...settings, background: on ? "transparent" : null },
                })
              }
            />
          </div>
        ) : null}
      </div>
      {model ? <p className="img-note">{model.strengthNote}</p> : null}
      {modelGone && list.length > 0 ? (
        <p className="img-note">The proposed model was turned off. Choose another to continue.</p>
      ) : null}
      {models.kind === "error" ? (
        <p className="img-note">
          Couldn’t load the other models.{" "}
          <button type="button" className="img-link" onClick={reloadModels}>
            Try again
          </button>
        </p>
      ) : models.kind === "ready" && list.length === 0 ? (
        <p className="img-note">Image generation is turned off in this workspace.</p>
      ) : null}

      {caps && (caps.supportsSeed || caps.supportsNegativePrompt) ? (
        <details className="img-prop__more">
          <summary>More settings</summary>
          <div className="img-prop__controls">
            {caps.supportsNegativePrompt ? (
              <label className="img-field img-field--wide">
                <span className="img-field__label">Avoid</span>
                <input
                  className="img-input"
                  value={settings.negativePrompt ?? ""}
                  disabled={locked}
                  onChange={(e) =>
                    controller.edit({ settings: { ...settings, negativePrompt: e.target.value } })
                  }
                />
              </label>
            ) : null}
            {caps.supportsSeed ? (
              <label className="img-field">
                <span className="img-field__label">Seed</span>
                <input
                  className="img-input"
                  inputMode="numeric"
                  value={settings.seed ?? ""}
                  disabled={locked}
                  onChange={(e) => {
                    const digits = e.target.value.replace(/\D/g, "").slice(0, 15);
                    controller.edit({
                      settings: { ...settings, seed: digits ? Number(digits) : null },
                    });
                  }}
                />
              </label>
            ) : null}
          </div>
        </details>
      ) : null}

      <output
        id={statusId}
        className={
          s.quoteError || s.approveError || s.declineError
            ? "img-prop__line is-error"
            : "img-prop__line"
        }
        aria-live="polite"
      >
        {line}
      </output>

      <div className="img-actions img-actions--split">
        <div className="img-actions__secondary">
          <Button
            size="sm"
            variant="ghost"
            disabled={!ask || !controller.canDecline()}
            onClick={() => decline("skip")}
          >
            Continue without it
          </Button>
          <Button
            size="sm"
            variant="ghost"
            disabled={!ask || !controller.canDecline()}
            onClick={() => decline("useExisting")}
          >
            Use an existing image
          </Button>
        </div>
        {expired || s.quoteError ? (
          <Button size="sm" variant="secondary" disabled={locked} onClick={controller.refresh}>
            Refresh price
          </Button>
        ) : null}
        <Button
          size="sm"
          variant="primary"
          disabled={modelGone || !controller.canApprove()}
          aria-describedby={statusId}
          onClick={() => void controller.approve()}
        >
          {s.approving ? "Starting…" : "Generate"}
        </Button>
      </div>
    </section>
  );
}
