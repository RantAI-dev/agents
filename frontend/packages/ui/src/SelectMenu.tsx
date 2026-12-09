import {
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { Icon } from "./Icon";
import { cx } from "./cx";
import { type MenuPlacement, moveActive, placeMenu, typeahead } from "./selectMenuLogic";

export interface SelectMenuOption<T extends string> {
  value: T;
  label: string;
  hint?: string;
}

export interface SelectMenuProps<T extends string> {
  value: T;
  options: ReadonlyArray<SelectMenuOption<T>>;
  onChange: (value: T) => void;
  ariaLabel: string;
  /** `field` looks like a bordered input; `inline` is a quiet ghost trigger for toolbars. */
  variant?: "field" | "inline";
  /** Which trigger edge the menu lines up with. */
  align?: "start" | "end";
  /** Trigger content; defaults to the selected option's label. */
  display?: ReactNode;
  disabled?: boolean;
  className?: string;
  id?: string;
}

function popoverOpen(el: HTMLElement): boolean {
  try {
    return el.matches(":popover-open");
  } catch {
    return false;
  }
}

/**
 * Themed replacement for `<select>`: native popups ignore the app theme (white-on-white in dark
 * mode on Linux). The listbox is a `popover`, so it renders in the top layer above a modal
 * `<dialog>` and no ancestor's `overflow` can clip it.
 */
export function SelectMenu<T extends string>({
  value,
  options,
  onChange,
  ariaLabel,
  variant = "field",
  align = "start",
  display,
  disabled,
  className,
  id,
}: SelectMenuProps<T>) {
  const baseId = useId();
  const listId = `${baseId}-list`;
  const optionId = (i: number) => `${baseId}-opt-${i}`;
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(-1);
  const [place, setPlace] = useState<(MenuPlacement & { minWidth: number }) | null>(null);
  const selectedIndex = options.findIndex((o) => o.value === value);

  const close = useCallback((refocus: boolean) => {
    setOpen(false);
    setPlace(null);
    if (refocus) triggerRef.current?.focus();
  }, []);

  const show = (index: number) => {
    setActive(index < 0 ? 0 : index);
    setOpen(true);
  };

  const choose = (index: number) => {
    const option = options[index];
    if (!option) return;
    if (option.value !== value) onChange(option.value);
    close(true);
  };

  const reposition = useCallback(() => {
    const trigger = triggerRef.current;
    const menu = menuRef.current;
    if (!trigger || !menu) return;
    const rect = trigger.getBoundingClientRect();
    const viewport = { width: window.innerWidth, height: window.innerHeight };
    const cappedHeight = Math.min(menu.scrollHeight + 2, Math.floor(viewport.height * 0.6), 360);
    const size = { width: Math.max(menu.offsetWidth, rect.width), height: cappedHeight };
    setPlace({ ...placeMenu(rect, size, viewport, align), minWidth: rect.width });
  }, [align]);

  useLayoutEffect(() => {
    const menu = menuRef.current;
    if (!open || !menu) return;
    if (typeof menu.showPopover === "function" && !popoverOpen(menu)) menu.showPopover();
    reposition();
  }, [open, reposition]);

  // Focus only once placed: the measuring pass is visibility:hidden, which cannot take focus.
  const placed = place !== null;
  useEffect(() => {
    if (open && placed) menuRef.current?.focus({ preventScroll: true });
  }, [open, placed]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (!target) return;
      if (menuRef.current?.contains(target) || triggerRef.current?.contains(target)) return;
      close(false);
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("resize", reposition);
    window.addEventListener("scroll", reposition, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("resize", reposition);
      window.removeEventListener("scroll", reposition, true);
    };
  }, [open, close, reposition]);

  useEffect(() => {
    if (!open || active < 0) return;
    menuRef.current
      ?.querySelector(`[data-index="${active}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [open, active]);

  const onTriggerKey = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    event.preventDefault();
    show(selectedIndex);
  };

  const onMenuKey = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      // Stop here so the surrounding Modal stays open: Escape closes only the menu.
      event.preventDefault();
      event.stopPropagation();
      close(true);
      return;
    }
    if (event.key === "Tab") {
      close(false);
      return;
    }
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      choose(active);
      return;
    }
    const labels = options.map((o) => o.label);
    const next =
      moveActive(event.key, active, options.length) ?? typeahead(labels, event.key, active);
    if (next === null) return;
    event.preventDefault();
    setActive(next);
  };

  const indexFromEvent = (event: MouseEvent<HTMLDivElement>): number | null => {
    const item = (event.target as HTMLElement).closest<HTMLElement>("[data-index]");
    return item ? Number(item.dataset.index) : null;
  };

  return (
    <span className={cx("rai-select", `rai-select--${variant}`, className)}>
      <button
        ref={triggerRef}
        id={id}
        type="button"
        // biome-ignore lint/a11y/useSemanticElements: a native <select> popup cannot be themed (white-on-white in dark mode).
        role="combobox"
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listId : undefined}
        disabled={disabled}
        className="rai-select__trigger"
        onClick={() => (open ? close(true) : show(selectedIndex))}
        onKeyDown={onTriggerKey}
      >
        <span className="rai-select__value">{display ?? options[selectedIndex]?.label ?? ""}</span>
        <Icon name="chevron-down" size={14} className="rai-select__chev" />
      </button>
      {open ? (
        <div
          ref={menuRef}
          id={listId}
          popover="manual"
          // biome-ignore lint/a11y/useSemanticElements: the themed listbox replaces <select>, whose popup cannot be styled.
          role="listbox"
          aria-label={ariaLabel}
          aria-activedescendant={active >= 0 ? optionId(active) : undefined}
          tabIndex={-1}
          className="rai-select__menu"
          data-side={place?.side}
          style={{
            top: place?.top ?? 0,
            left: place?.left ?? 0,
            minWidth: place?.minWidth,
            maxHeight: place ? Math.min(place.maxHeight, 360) : undefined,
            visibility: place ? undefined : "hidden",
          }}
          onKeyDown={onMenuKey}
          onBlur={(event) => {
            const next = event.relatedTarget as Node | null;
            if (next && (menuRef.current?.contains(next) || triggerRef.current?.contains(next)))
              return;
            close(false);
          }}
          onMouseDown={(event) => event.preventDefault()}
          onMouseMove={(event) => {
            const i = indexFromEvent(event);
            if (i !== null && i !== active) setActive(i);
          }}
          onClick={(event) => {
            const i = indexFromEvent(event);
            if (i !== null) choose(i);
          }}
        >
          {options.map((o, i) => (
            // biome-ignore lint/a11y/useFocusableInteractive: options stay unfocusable; the listbox tracks them with aria-activedescendant.
            <div
              key={o.value}
              id={optionId(i)}
              // biome-ignore lint/a11y/useSemanticElements: <option> only renders inside a native <select>.
              role="option"
              aria-selected={o.value === value}
              data-index={i}
              data-active={i === active ? "" : undefined}
              className="rai-select__opt"
            >
              <span className="rai-select__opt-text">
                <span className="rai-select__opt-label">{o.label}</span>
                {o.hint ? <span className="rai-select__opt-hint">{o.hint}</span> : null}
              </span>
              <span className="rai-select__check">
                {o.value === value ? <Icon name="check" size={15} /> : null}
              </span>
            </div>
          ))}
        </div>
      ) : null}
    </span>
  );
}
