import { Button, cx } from "@rantai/ui";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { CanvasGlyph } from "./canvasGlyphs";
import { useFocusReturn } from "./focusReturn";

/** An anchored popover that closes on outside click and Escape. */
export function Popover({
  open,
  onClose,
  anchor,
  children,
  className,
}: {
  open: boolean;
  onClose: () => void;
  anchor: ReactNode;
  children: ReactNode;
  className?: string;
}) {
  const root = useRef<HTMLSpanElement>(null);
  useFocusReturn(open);
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (root.current && !root.current.contains(e.target as Node)) onClose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [open, onClose]);
  return (
    <span ref={root} className={cx("pc-pop", className)}>
      {anchor}
      {open ? children : null}
    </span>
  );
}

export interface MenuItem {
  id: string;
  label: string;
  hint?: string;
  run: () => unknown;
}

export function DownloadMenu({ items }: { items: readonly MenuItem[] }) {
  const [open, setOpen] = useState(false);
  return (
    <Popover
      open={open}
      onClose={() => setOpen(false)}
      anchor={
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Download"
          title="Download"
          aria-expanded={open}
          aria-haspopup="menu"
          icon={<CanvasGlyph name="download" size={15} />}
          onClick={() => setOpen((v) => !v)}
        />
      }
    >
      <div className="pc-menu" role="menu" aria-label="Download">
        {items.map((item) => (
          <button
            key={item.id}
            type="button"
            role="menuitem"
            className="pc-menu__item"
            onClick={() => {
              setOpen(false);
              void item.run();
            }}
          >
            <span>{item.label}</span>
            {item.hint ? <span className="pc-menu__hint rai-mono">{item.hint}</span> : null}
          </button>
        ))}
      </div>
    </Popover>
  );
}
