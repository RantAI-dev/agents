import type { ChatAttachmentDto, McpApprovalRequest } from "@rantai/api-client";
import { Icon, PixelAgentTile, type PixelGlyph, cx } from "@rantai/ui";
import { Fragment, type ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { ImageGenerationCard, type ImageGenerationHandlers } from "../images/ImageGenerationCard";
import { indexImageCards } from "../images/imageThread";
import { CitationViewer, type DocumentLoader } from "../knowledge/CitationViewer";
import { CitedMarkdown, SourcesCard } from "../knowledge/CitedAnswer";
import { withhold } from "../knowledge/citations";
import { isStoryboardBody } from "../prisms/motion/storyboard/storyboardModel";
import { usePrismsEnabled } from "../settings/preferences";
import { ScoreReasons } from "./AnswerScore";
import { AnsweredBy, type AnsweredByProps } from "./AnsweredBy";
import { ApprovalRequestCard } from "./ApprovalRequestCard";
import { ArtifactCard, type ArtifactCardState } from "./ArtifactCard";
import { MarkdownBody } from "./MarkdownBody";
import { MessageActions } from "./MessageActions";
import type { FileUrl } from "./MessageAttachments";
import { MotionPreviewMessage } from "./MotionPreviewMessage";
import { ToolTrace } from "./ToolTrace";
import { UserMessage } from "./UserMessage";
import { retractionNotice } from "./answerGuard";
import type { Score } from "./answerScores";
import { type MessagePart, type ParsedArtifact, proseOf, splitArtifacts } from "./artifacts";
import { type ChatThread, type ThreadMessage, turnPrismsEnabled } from "./chatThread";
import { Glyph } from "./glyphs";
import type { PrismBlock } from "./openInPrism";
import { useStickToBottom } from "./useStickToBottom";
import "./chatUx.css";

/** Product name used where no agent name is known. */
export const BRAND_NAME = "Agents";

interface OpenSource {
  messageId: string;
  index: number;
}

export interface ChatThreadViewProps {
  thread: ChatThread;
  /** Loads full documents into the source viewer; without it only the cited passage shows. */
  api?: DocumentLoader | undefined;
  /** Re-sends a user prompt (and its uploaded files); enables Retry on the latest answer. */
  onRetry?:
    | ((prompt: string, attachments?: readonly ChatAttachmentDto[], retryOf?: string) => void)
    | undefined;
  /** Resolves uploaded file URLs against the API's base URL. */
  fileUrl?: FileUrl | undefined;
  chatTitle?: string | null | undefined;
  /** Read-only project badge shown at the top of the thread when the chat belongs to a project. */
  projectName?: string | null | undefined;
  /** Shown as "Answered by …" on assistant turns. */
  agentName?: string | null | undefined;
  /** The photo of the agent that answered, or of the active one without an id. */
  agentPhoto?: ((agentId?: string) => string | null | undefined) | undefined;
  /** The answering agent's pixel glyph; Incognito always shows the spy. */
  agentGlyph?: PixelGlyph | undefined;
  /** Knowledge grounding is on, so the wait before the first token reads "Searching knowledge…". */
  knowledgeActive?: boolean | undefined;
  /** Resends an edited user prompt, with its uploaded files, as a new turn. */
  onEdit?: ((text: string, attachments?: readonly ChatAttachmentDto[]) => void) | undefined;
  /** Saves a fenced html/svg/mermaid block from an answer as a prism. */
  /** Opens a prose block of a stored answer in Prism. */
  onSaveAsPrism?: ((messageId: string, block: PrismBlock) => unknown) | undefined;
  /** The docked composer, kept in the conversation pane so the source viewer sits beside both. */
  footer?: ReactNode;
  /** Inline artifact cards: their saved state and what clicking one opens. */
  artifacts?: ArtifactHandlers | undefined;
  /** The artifact canvas split pane; while it is open the citation viewer stays closed. */
  canvas?: ReactNode;
  /** Mints a single-use MCP approval and resumes the turn when the user clicks Approve & Run. */
  onApproveTool?:
    | ((
        req: McpApprovalRequest,
      ) => Promise<import("@rantai/api-client").McpInvocationDto | null | undefined>)
    | undefined;
  /** How an answer is scored; nothing for one that cannot be. */
  onScore?: ((message: ThreadMessage) => ((score: Score) => void) | undefined) | undefined;
  /** In the menu of "Answered by": the person picks another agent for this answer. */
  onSwitchAgent?: ((messageId: string) => void) | undefined;
  /** "Turn off for me" on the agent that answered; nothing for an agent that is always on. */
  offSwitch?:
    | ((agentId: string) => Pick<AnsweredByProps, "off" | "offFailed" | "onSetOff">)
    | undefined;
  /** Persists denial of a durable MCP approval request. */
  onDenyTool?: ((req: McpApprovalRequest) => Promise<void>) | undefined;
  /** Image proposal cards and the jobs they approved; absent where nothing is stored. */
  imageGeneration?: ImageGenerationHandlers | undefined;
}

export interface ArtifactHandlers {
  stateFor: (messageId: string, ordinal: number, artifact: ParsedArtifact) => ArtifactCardState;
  onOpen?: ((messageId: string, ordinal: number, artifact: ParsedArtifact) => void) | undefined;
  /** Saves an answer on top of versions made elsewhere since. */
  onReplaceNewer?:
    | ((messageId: string, ordinal: number, artifact: ParsedArtifact) => void)
    | undefined;
  /** Saves the artifact of a cut-off answer as it stands. */
  onKeepIncomplete?:
    | ((messageId: string, ordinal: number, artifact: ParsedArtifact) => void)
    | undefined;
  /** Opening a citation closes the canvas so only one side pane shows. */
  onCloseCanvas?: (() => void) | undefined;
  /** A finished Motion storyboard renders as its saved, editable card instead of an artifact. */
  storyboard?: ((message: ThreadMessage, ordinal: number) => ReactNode) | undefined;
}

function AssistantBody({
  message,
  parts,
  activeSource,
  onOpenSource,
  artifacts,
  deniedDocs,
}: {
  message: ThreadMessage;
  parts: readonly MessagePart[];
  activeSource: number | null;
  onOpenSource: (index: number) => void;
  artifacts?: ArtifactHandlers | undefined;
  deniedDocs: ReadonlySet<string>;
}) {
  const citations = withhold(message.citations ?? [], deniedDocs);
  const markdown = (text: string, key?: string) =>
    citations.length === 0 ? (
      <MarkdownBody key={key} source={text} />
    ) : (
      <CitedMarkdown
        key={key}
        source={text}
        citations={citations}
        activeSource={activeSource}
        onOpenSource={onOpenSource}
      />
    );
  const hasArtifacts = parts.some((p) => p.type === "artifact");
  return (
    <>
      {hasArtifacts
        ? parts.map((p, i) =>
            p.type === "markdown" ? (
              markdown(p.text, `md${i}`)
            ) : artifacts?.storyboard && isFinishedStoryboard(p.artifact) ? (
              <Fragment key={`sb${p.ordinal}`}>{artifacts.storyboard(message, p.ordinal)}</Fragment>
            ) : (
              <ArtifactCard
                key={`art${p.ordinal}`}
                artifact={p.artifact}
                state={artifacts?.stateFor(message.id, p.ordinal, p.artifact)}
                onOpen={
                  artifacts?.onOpen
                    ? () => artifacts.onOpen?.(message.id, p.ordinal, p.artifact)
                    : undefined
                }
                onReplaceNewer={
                  artifacts?.onReplaceNewer
                    ? () => artifacts.onReplaceNewer?.(message.id, p.ordinal, p.artifact)
                    : undefined
                }
                onKeepIncomplete={
                  artifacts?.onKeepIncomplete
                    ? () => artifacts.onKeepIncomplete?.(message.id, p.ordinal, p.artifact)
                    : undefined
                }
              />
            ),
          )
        : markdown(message.status === "streaming" ? proseOf(parts) : message.content)}
      {citations.length > 0 ? (
        <SourcesCard
          text={hasArtifacts ? proseOf(parts) : message.content}
          citations={citations}
          activeSource={activeSource}
          onOpenSource={onOpenSource}
        />
      ) : null}
    </>
  );
}

/** A whole Motion artifact that is a storyboard; while it streams it is still an artifact card. */
function isFinishedStoryboard(a: ParsedArtifact): boolean {
  return a.kind === "motion" && !a.streaming && !a.incomplete && isStoryboardBody(a.body);
}

/** What to say under an answer that is not whole; nothing under one that is. */
function endingOf(m: ThreadMessage): string | null {
  if (m.stopped) return "Stopped";
  if (m.cutOff) return "Cut off: the answer reached the model's length limit.";
  return m.status === "failed" && m.content ? "Unfinished: something went wrong." : null;
}

/** The prompt that produced the answer at `index`: the nearest user turn before it. */
export function promptBefore(messages: readonly ThreadMessage[], index: number): string | null {
  return userTurnBefore(messages, index)?.content ?? null;
}

export function userTurnBefore(
  messages: readonly ThreadMessage[],
  index: number,
): ThreadMessage | null {
  for (let i = index - 1; i >= 0; i--) {
    const m = messages[i];
    if (m?.role === "user") return m;
  }
  return null;
}

/** Calm "Thinking…" shown before the first token, in place of a lone caret. */
export function StreamStatus({ knowledge }: { knowledge: boolean }) {
  return (
    <output className="msg__status">
      <span className="msg__pulse" aria-hidden="true">
        <i />
        <i />
        <i />
      </span>
      {knowledge ? "Searching knowledge…" : "Thinking…"}
    </output>
  );
}

function lastAssistantIndex(messages: readonly ThreadMessage[]): number {
  for (let i = messages.length - 1; i >= 0; i--) if (messages[i]?.role === "assistant") return i;
  return -1;
}

/** The live message list; incognito threads keep the muted, dashed treatment of the composer. */
export function ChatThreadView({
  thread,
  api,
  onRetry,
  fileUrl,
  chatTitle,
  projectName,
  agentName,
  agentPhoto,
  agentGlyph,
  knowledgeActive = false,
  onEdit,
  onSaveAsPrism,
  footer,
  artifacts,
  canvas,
  onApproveTool,
  onDenyTool,
  onScore,
  onSwitchAgent,
  offSwitch,
  imageGeneration,
}: ChatThreadViewProps) {
  // Off still shows tagged ones: the model sends those only to someone who asked for a Prism.
  const prismsOn = usePrismsEnabled();
  const [open, setOpen] = useState<OpenSource | null>(null);
  /** Documents the server refused since this chat was loaded. */
  const [deniedDocs, setDeniedDocs] = useState<ReadonlySet<string>>(new Set());
  const onDenied = useCallback(
    (docId: string) => setDeniedDocs((cur) => (cur.has(docId) ? cur : new Set(cur).add(docId))),
    [],
  );
  const canvasOpen = Boolean(canvas);
  useEffect(() => {
    if (canvasOpen) setOpen(null);
  }, [canvasOpen]);
  const endRef = useRef<HTMLDivElement>(null);
  const last = thread.messages[thread.messages.length - 1];
  const { away, jump } = useStickToBottom(
    endRef,
    `${thread.messages.length}:${last?.content.length ?? 0}:${last?.status ?? ""}`,
  );
  const glyph: PixelGlyph = thread.incognito ? "spy" : (agentGlyph ?? "mascot");
  const hasHead =
    Boolean(chatTitle) || Boolean(projectName && !thread.incognito) || thread.incognito;
  const viewing = open ? thread.messages.find((m) => m.id === open.messageId) : undefined;
  const viewerCitations = withhold(viewing?.citations ?? [], deniedDocs);
  const lastAssistant = lastAssistantIndex(thread.messages);
  const viewerOpen = !canvasOpen && open !== null && viewerCitations.length > 0;
  const images = indexImageCards(thread.messages);
  const imageCard = (card: ReturnType<typeof images.forAnswer>[number]) =>
    imageGeneration ? (
      <ImageGenerationCard
        key={`img-${card.key}`}
        card={card}
        handlers={imageGeneration}
        busy={thread.streaming}
      />
    ) : null;

  return (
    <div
      className={cx(
        "thread-split",
        viewerOpen && "thread-split--viewer",
        canvasOpen && "thread-split--canvas",
      )}
    >
      <div className="thread-split__main convo">
        <section
          className={cx("thread", thread.incognito && "thread--incognito")}
          aria-label={thread.incognito ? "Incognito conversation" : "Conversation"}
          aria-busy={thread.streaming}
        >
          {hasHead ? (
            <header className="thread__head">
              {chatTitle ? <h2 className="thread__title">{chatTitle}</h2> : null}
              {projectName && !thread.incognito ? (
                <span className="thread__project-pill" aria-label={`Project: ${projectName}`}>
                  <Icon name="folder" size={12} />
                  <span>{projectName}</span>
                </span>
              ) : null}
              {thread.incognito ? (
                <span className="thread__incog" title="Not saved to history or memory">
                  <Icon name="ghost" size={13} />
                  Incognito · not saved
                </span>
              ) : null}
            </header>
          ) : null}
          <ol className="thread__list">
            {thread.messages.map((m, i) => {
              if (m.role === "tool" && (m.imageProposal || m.imageJobId)) {
                const card = images.forTool(m);
                return card ? (
                  <li key={m.id} className="msg msg--assistant">
                    <div className="msg__body">{imageCard(card)}</div>
                  </li>
                ) : null;
              }
              if (m.role === "tool")
                return m.motionPrismId ? (
                  <MotionPreviewMessage
                    key={m.id}
                    id={m.id}
                    prismId={m.motionPrismId}
                    content={m.content}
                  />
                ) : (
                  <li key={m.id} className="msg">
                    {m.content}
                  </li>
                );
              const score = onScore?.(m);
              const settled = m.status === "done" || m.status === "failed";
              const asked =
                onRetry && i === lastAssistant ? userTurnBefore(thread.messages, i) : null;
              const prompt = asked?.content ?? null;
              const canRetry = asked !== null && (asked.content !== "" || !!asked.attachments);
              const ending = endingOf(m);
              const turnPrisms =
                m.role === "assistant"
                  ? turnPrismsEnabled(thread.messages, m.id, prismsOn)
                  : prismsOn;
              const parts =
                m.role === "assistant"
                  ? splitArtifacts(m.content, {
                      live: m.status === "streaming",
                      fences: turnPrisms,
                    })
                  : [];
              return (
                <li
                  key={m.id}
                  className={cx("msg", `msg--${m.role}`, m.status === "failed" && "msg--failed")}
                >
                  {m.role === "assistant" ? (
                    <div className="msg__body">
                      <AnsweredBy
                        name={m.answeredBy?.agentName || agentName || BRAND_NAME}
                        glyph={glyph}
                        photo={thread.incognito ? null : agentPhoto?.(m.answeredBy?.agentId)}
                        onSwitch={
                          m.answeredBy &&
                          m.answeredBy.step !== "named" &&
                          onSwitchAgent &&
                          settled &&
                          !thread.streaming
                            ? () => onSwitchAgent(m.id)
                            : undefined
                        }
                        {...(settled && m.answeredBy ? offSwitch?.(m.answeredBy.agentId) : {})}
                      />
                      {m.toolCalls && m.toolCalls.length > 0 ? (
                        <ToolTrace calls={m.toolCalls} />
                      ) : null}
                      {onApproveTool && m.toolCalls
                        ? m.toolCalls
                            .filter((c) => c.approvalRequest)
                            .map((c) =>
                              c.approvalRequest ? (
                                <ApprovalRequestCard
                                  key={`appr-${c.callId}`}
                                  request={c.approvalRequest}
                                  disabled={thread.streaming}
                                  onApprove={onApproveTool}
                                  onDeny={onDenyTool}
                                />
                              ) : null,
                            )
                        : null}
                      {images.forAnswer(m).map(imageCard)}
                      {m.retracted ? (
                        <output className="msg__retracted">
                          <Icon name="shield" size={15} />
                          <span>{retractionNotice(m.retracted.reasonCode)}</span>
                        </output>
                      ) : m.status === "streaming" && !m.content ? (
                        thread.reconnecting || thread.stopping ? null : (
                          <StreamStatus knowledge={knowledgeActive && !thread.incognito} />
                        )
                      ) : (
                        <AssistantBody
                          message={m}
                          parts={parts}
                          artifacts={artifacts}
                          deniedDocs={deniedDocs}
                          activeSource={open?.messageId === m.id ? open.index : null}
                          onOpenSource={(index) => {
                            artifacts?.onCloseCanvas?.();
                            setOpen({ messageId: m.id, index });
                          }}
                        />
                      )}
                      {m.status === "streaming" && (thread.stopping || thread.reconnecting) ? (
                        <output className="msg__status">
                          {thread.stopping ? "Stopping…" : "Reconnecting…"}
                        </output>
                      ) : m.status === "streaming" && m.content && !m.retracted ? (
                        <span className="msg__caret" aria-label={`${BRAND_NAME} is responding`} />
                      ) : null}
                      {ending && !m.retracted ? (
                        <span className="msg__ending">{ending}</span>
                      ) : null}
                      {settled && m.retracted && canRetry && !thread.streaming ? (
                        <button
                          type="button"
                          className="msg__retracted-retry"
                          onClick={() =>
                            onRetry?.(
                              prompt ?? "",
                              asked?.attachments,
                              asked?.storedId ?? asked?.id,
                            )
                          }
                        >
                          Try again
                        </button>
                      ) : null}
                      {settled && !m.retracted && (m.content || canRetry) ? (
                        <MessageActions
                          score={m.score}
                          onScore={score}
                          markdown={m.content}
                          prismSource={proseOf(parts)}
                          onRetry={
                            canRetry && !thread.streaming
                              ? () =>
                                  onRetry?.(
                                    prompt ?? "",
                                    asked?.attachments,
                                    asked?.storedId ?? asked?.id,
                                  )
                              : undefined
                          }
                          onSaveAsPrism={
                            thread.incognito || m.status !== "done" || !onSaveAsPrism
                              ? undefined
                              : (block: PrismBlock) => onSaveAsPrism(m.storedId ?? m.id, block)
                          }
                        />
                      ) : null}
                      {score ? (
                        <ScoreReasons
                          score={m.score ?? null}
                          failed={m.scoreFailed}
                          onScore={score}
                        />
                      ) : null}
                    </div>
                  ) : m.content || m.attachments ? (
                    <UserMessage
                      content={m.content}
                      attachments={m.attachments}
                      fileUrl={fileUrl}
                      stopped={m.stopped}
                      onEdit={onEdit && !thread.streaming ? onEdit : undefined}
                    />
                  ) : null}
                </li>
              );
            })}
          </ol>
          {thread.error ? (
            <p className="thread__error" role="alert">
              {thread.error}
            </p>
          ) : null}
          <div ref={endRef} className="thread__end" aria-hidden="true" />
        </section>
        <div className="thread__dock">
          {away ? (
            <button
              type="button"
              className="thread__jump"
              aria-label="Scroll to bottom"
              title="Scroll to bottom"
              onClick={jump}
            >
              <Glyph name="arrow-down" size={16} />
            </button>
          ) : null}
          {footer}
        </div>
      </div>
      {canvasOpen ? canvas : null}
      {viewerOpen ? (
        <CitationViewer
          citations={viewerCitations}
          activeIndex={open.index}
          onSelect={(index) => setOpen({ messageId: open.messageId, index })}
          onClose={() => setOpen(null)}
          onDenied={onDenied}
          api={api}
        />
      ) : null}
    </div>
  );
}
