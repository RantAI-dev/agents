import type { KbDto } from "@rantai/api-client";
import { Icon, type IconName, cx } from "@rantai/ui";
import { type KeyboardEvent, type ReactNode, useRef, useState } from "react";
import { useDismiss } from "./ComposerContext";
import type { ContextCatalog, DesignPick } from "./chatContext";
import { Glyph } from "./glyphs";

export type PlusSub = "knowledge" | "design" | "plugins";

export interface PlusMenuProps {
  incognito: boolean;
  catalog: ContextCatalog;
  loading: boolean;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Opens straight into a submenu (tests and screenshots). */
  defaultSub?: PlusSub | null;
  onUpload: () => void;
  kbIds: readonly string[];
  onToggleKb: (kb: KbDto) => void;
  designSystemId: string | null;
  onPickDesignSystem: (pick: DesignPick | null) => void;
  toolIds: readonly string[];
  onToggleTool: (id: string) => void;
  useMemory: boolean;
  onToggleMemory: () => void;
}

/** `⌘U` on Apple keyboards, `Ctrl+U` everywhere else. */
export function uploadShortcut(): string {
  const platform = globalThis.navigator?.platform ?? "";
  return /Mac|iPhone|iPad/.test(platform) ? "⌘U" : "Ctrl+U";
}

const ITEMS = '[role^="menuitem"]:not([aria-disabled="true"])';

/** Arrow keys move focus between the enabled items of one menu; Home/End jump to the ends. */
function moveFocus(menu: HTMLElement | null, key: string): boolean {
  if (!menu) return false;
  const items = [...menu.querySelectorAll<HTMLElement>(ITEMS)];
  if (items.length === 0) return false;
  const at = items.indexOf(document.activeElement as HTMLElement);
  const next =
    key === "ArrowDown"
      ? items[(at + 1) % items.length]
      : key === "ArrowUp"
        ? items[(at - 1 + items.length) % items.length]
        : key === "Home"
          ? items[0]
          : key === "End"
            ? items[items.length - 1]
            : undefined;
  next?.focus();
  return next !== undefined;
}

function Row({
  icon,
  label,
  trailing,
  role = "menuitem",
  checked,
  disabled,
  note,
  sub,
  dataSub,
  open,
  onActivate,
  onHover,
}: {
  icon: ReactNode;
  label: string;
  trailing?: ReactNode;
  role?: "menuitem" | "menuitemcheckbox" | "menuitemradio";
  checked?: boolean;
  disabled?: boolean;
  note?: string | undefined;
  sub?: boolean;
  dataSub?: PlusSub | undefined;
  open?: boolean;
  onActivate: () => void;
  onHover?: () => void;
}) {
  return (
    <button
      type="button"
      role={role}
      className={cx("plus__item", open && "is-open")}
      aria-checked={role === "menuitem" ? undefined : checked === true}
      aria-disabled={disabled || undefined}
      aria-haspopup={sub ? "menu" : undefined}
      aria-expanded={sub ? open === true : undefined}
      data-sub={dataSub}
      tabIndex={-1}
      onClick={() => {
        if (!disabled) onActivate();
      }}
      onMouseEnter={onHover}
    >
      <span className="plus__ico">{icon}</span>
      <span className="plus__label">
        <span>{label}</span>
        {note ? <small>{note}</small> : null}
      </span>
      {trailing}
      {sub ? <Icon name="chevron-right" size={14} className="plus__chev" /> : null}
    </button>
  );
}

const tick = <Icon name="check" size={14} className="plus__tick" />;

/** The composer's `+`: upload, then Knowledge / Design system / Plugins, then Memory. */
export function PlusMenu(props: PlusMenuProps) {
  const { incognito, catalog, loading, open, onOpenChange } = props;
  const rootRef = useRef<HTMLDivElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const subRef = useRef<HTMLDivElement>(null);
  const [sub, setSub] = useState<PlusSub | null>(props.defaultSub ?? null);
  const close = () => {
    setSub(null);
    onOpenChange(false);
  };
  useDismiss(rootRef, open, close);

  const toolCount = catalog.mcpServers.reduce((n, s) => n + (s.isEnabled ? s.tools.length : 0), 0);
  const badge = props.toolIds.length > 0 ? props.toolIds.length : toolCount;

  const openSub = (id: PlusSub, focus = false) => {
    setSub(id);
    if (focus) requestAnimationFrame(() => moveFocus(subRef.current, "Home"));
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!open) return;
    const inSub = subRef.current?.contains(document.activeElement) ?? false;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      if (inSub) {
        setSub(null);
        menuRef.current?.querySelector<HTMLElement>('[aria-expanded="true"]')?.focus();
      } else close();
      return;
    }
    if (event.key === "ArrowLeft" && inSub) {
      event.preventDefault();
      setSub(null);
      menuRef.current?.querySelector<HTMLElement>('[aria-expanded="true"]')?.focus();
      return;
    }
    if (event.key === "ArrowRight" && !inSub) {
      const target = (document.activeElement as HTMLElement | null)?.dataset.sub as PlusSub;
      if (target) {
        event.preventDefault();
        openSub(target, true);
      }
      return;
    }
    if (moveFocus(inSub ? subRef.current : menuRef.current, event.key)) event.preventDefault();
  };

  const subRow = (
    id: PlusSub,
    icon: IconName,
    label: string,
    extra: { disabled?: boolean; note?: string | undefined; trailing?: ReactNode },
  ) => (
    <Row
      icon={<Icon name={icon} size={16} />}
      label={label}
      sub={!extra.disabled}
      dataSub={extra.disabled ? undefined : id}
      open={sub === id}
      onActivate={() => (sub === id ? setSub(null) : openSub(id, true))}
      onHover={() => (extra.disabled ? setSub(null) : setSub(id))}
      {...extra}
    />
  );

  return (
    <div className="plus" ref={rootRef} onKeyDown={onKeyDown}>
      <button
        type="button"
        className={cx("composer__tool", open && "is-on")}
        aria-label="Add context"
        title={`Add files and context (${uploadShortcut()})`}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => (open ? close() : onOpenChange(true))}
        onKeyDown={(event) => {
          if (event.key === "ArrowDown" || event.key === "ArrowUp") {
            event.preventDefault();
            onOpenChange(true);
            requestAnimationFrame(() => moveFocus(menuRef.current, "Home"));
          }
        }}
      >
        <Icon name="plus" size={16} />
      </button>
      {open ? (
        <div className="plus__menu" role="menu" aria-label="Add to chat" ref={menuRef}>
          <Row
            icon={<Glyph name="paperclip" size={16} />}
            label="Upload or add files"
            trailing={<kbd className="plus__kbd">{uploadShortcut()}</kbd>}
            onActivate={() => {
              close();
              props.onUpload();
            }}
            onHover={() => setSub(null)}
          />
          <hr className="plus__sep" />
          {subRow("knowledge", "doc", "Knowledge", {
            disabled: incognito,
            note: incognito ? "Off in Incognito" : undefined,
            trailing:
              !incognito && props.kbIds.length > 0 ? (
                <span className="plus__count">{props.kbIds.length}</span>
              ) : null,
          })}
          {subRow("design", "palette", "Design system", {})}
          {subRow("plugins", "plug", "Plugins", {
            trailing:
              badge > 0 ? (
                <span className={cx("plus__count", props.toolIds.length === 0 && "is-quiet")}>
                  {badge}
                </span>
              ) : null,
          })}
          <hr className="plus__sep" />
          <Row
            role="menuitemcheckbox"
            icon={<Icon name="brain" size={16} />}
            label="Memory"
            checked={props.useMemory && !incognito}
            disabled={incognito}
            note={incognito ? "Never used in Incognito" : undefined}
            trailing={props.useMemory && !incognito ? tick : null}
            onActivate={props.onToggleMemory}
            onHover={() => setSub(null)}
          />
          {sub ? (
            <div
              className={cx("plus__sub", `plus__sub--${sub}`)}
              role="menu"
              aria-label={
                sub === "knowledge" ? "Knowledge" : sub === "design" ? "Design system" : "Plugins"
              }
              ref={subRef}
            >
              {sub === "knowledge" ? <KnowledgeList {...props} /> : null}
              {sub === "design" ? <DesignList {...props} /> : null}
              {sub === "plugins" ? <PluginList {...props} /> : null}
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

function Empty({ loading, children }: { loading: boolean; children: ReactNode }) {
  return <p className="plus__empty">{loading ? "Loading…" : children}</p>;
}

function KnowledgeList({ catalog, loading, kbIds, onToggleKb }: PlusMenuProps) {
  if (catalog.kbs.length === 0) return <Empty loading={loading}>No knowledge bases yet</Empty>;
  return (
    <>
      <p className="plus__head">Ground answers in</p>
      {catalog.kbs.map((kb) => (
        <Row
          key={kb.id}
          role="menuitemcheckbox"
          icon={<Icon name="doc" size={15} />}
          label={kb.name}
          note={`${kb.documentCount} ${kb.documentCount === 1 ? "doc" : "docs"}`}
          checked={kbIds.includes(kb.id)}
          trailing={kbIds.includes(kb.id) ? tick : null}
          onActivate={() => onToggleKb(kb)}
        />
      ))}
    </>
  );
}

function DesignList({ catalog, loading, designSystemId, onPickDesignSystem }: PlusMenuProps) {
  return (
    <>
      <Row
        role="menuitemradio"
        icon={<Icon name="x" size={15} />}
        label="None"
        checked={designSystemId === null}
        trailing={designSystemId === null ? tick : null}
        onActivate={() => onPickDesignSystem(null)}
      />
      {catalog.designSystems.length > 0 ? <hr className="plus__sep" /> : null}
      {catalog.designSystems.map((ds) => (
        <Row
          key={ds.id}
          role="menuitemradio"
          icon={<Icon name="palette" size={15} />}
          label={ds.name}
          checked={designSystemId === ds.id}
          trailing={designSystemId === ds.id ? tick : null}
          onActivate={() => onPickDesignSystem({ id: ds.id, name: ds.name })}
        />
      ))}
      {catalog.designSystems.length === 0 ? (
        <Empty loading={loading}>No design systems yet</Empty>
      ) : null}
    </>
  );
}

function PluginList({ catalog, loading, toolIds, onToggleTool }: PlusMenuProps) {
  if (catalog.mcpServers.length === 0) return <Empty loading={loading}>No connected servers</Empty>;
  return (
    <>
      {catalog.mcpServers.map((server) => (
        <div key={server.id} className="plus__group">
          <p className="plus__head">
            <span>{server.name}</span>
            {server.isEnabled ? null : <span className="plus__off">off</span>}
          </p>
          {server.tools.length === 0 ? <p className="plus__empty">No tools</p> : null}
          {server.tools.map((tool) => (
            <Row
              key={tool.id}
              role="menuitemcheckbox"
              icon={<Icon name="wrench" size={15} />}
              label={tool.toolName}
              checked={toolIds.includes(tool.id)}
              disabled={!server.isEnabled || tool.approvalPolicy === "disabled"}
              trailing={toolIds.includes(tool.id) ? tick : null}
              onActivate={() => onToggleTool(tool.id)}
            />
          ))}
        </div>
      ))}
    </>
  );
}
