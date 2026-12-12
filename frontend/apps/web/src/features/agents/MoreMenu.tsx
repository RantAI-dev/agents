import { Button, Icon, cx } from "@rantai/ui";
import { useRef, useState } from "react";
import { focusOpener, useDismiss } from "../workspace/ComposerContext";

export interface MoreMenuItem {
  label: string;
  onSelect: () => void;
  danger?: boolean;
  disabled?: boolean;
  /** Has its own button wherever there is room for one. */
  phoneOnly?: boolean;
}

/** The actions that need no button of their own, behind `…`. Plain buttons, so Tab walks them. */
export function MoreMenu({ label, items }: { label: string; items: readonly MoreMenuItem[] }) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  useDismiss(root, open, () => setOpen(false));
  return (
    <div
      className="ag-more"
      ref={root}
      onBlur={(event) => {
        // Only when focus moved elsewhere on the page; a press on the popover's edge moves it nowhere.
        if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget))
          setOpen(false);
      }}
    >
      <Button
        variant="ghost"
        size="sm"
        iconOnly
        aria-label={label}
        aria-expanded={open}
        icon={<Icon name="more" size={16} />}
        onClick={() => setOpen((o) => !o)}
      />
      {open ? (
        <div className="ag-more__pop">
          {items.map((item) => (
            <button
              key={item.label}
              type="button"
              disabled={item.disabled}
              className={cx(item.danger && "is-danger", item.phoneOnly && "ag-phone-only")}
              onClick={() => {
                setOpen(false);
                focusOpener(root.current);
                item.onSelect();
              }}
            >
              {item.label}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}
