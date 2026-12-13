import {
  type KeyboardEvent,
  type ReactNode,
  type SyntheticEvent,
  useEffect,
  useId,
  useRef,
} from "react";
import { Icon } from "./Icon";
import { cx } from "./cx";

export interface ModalProps {
  open: boolean;
  onClose: () => void;
  title: ReactNode;
  children: ReactNode;
  size?: "md" | "lg";
  className?: string;
}

const INITIAL_FOCUS =
  ".rai-modal__body :is(input:not([type=hidden], [type=radio], [type=checkbox]), textarea):not(:disabled, [readonly])";

/** Closes on Escape wherever the focus is; the parent decides when the dialog unmounts. */
export function escapeHandlers(onClose: () => void) {
  return {
    onKeyDown: (event: Pick<KeyboardEvent, "key" | "preventDefault">) => {
      if (event.key !== "Escape") return;
      // Stops the browser's own cancel, which would call onClose a second time.
      event.preventDefault();
      onClose();
    },
    onCancel: (event: Pick<SyntheticEvent, "target" | "currentTarget" | "preventDefault">) => {
      event.preventDefault();
      // Escape only arrives here when focus left the dialog, as when a focused button is disabled.
      // A cancelled file picker inside the dialog bubbles the same event and must not close it.
      if (event.target === event.currentTarget) onClose();
    },
  };
}

/** Native modal `<dialog>`: top layer, focus containment, and Escape come from the browser. */
export function Modal({ open, onClose, title, children, size = "md", className }: ModalProps) {
  const titleId = useId();
  const ref = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const dialog = ref.current;
    if (!open || !dialog || dialog.open) return;
    if (typeof dialog.showModal === "function") dialog.showModal();
    else dialog.setAttribute("open", "");
    // showModal() focuses the first focusable, which is the × button, and Chrome rings it.
    // Start on the first field instead, or on the dialog itself when there is none.
    const field = dialog.querySelector<HTMLElement>(INITIAL_FOCUS);
    (field ?? dialog).focus({ preventScroll: true });
    return () => dialog.close();
  }, [open]);

  if (!open) return null;
  return (
    <dialog
      ref={ref}
      aria-labelledby={titleId}
      tabIndex={-1}
      className={cx("rai-modal", `rai-modal--${size}`, className)}
      onClick={(event) => {
        // Clicks on ::backdrop target the dialog itself; content sits in the inner frame.
        if (event.target === event.currentTarget) onClose();
      }}
      {...escapeHandlers(onClose)}
    >
      <div className="rai-modal__frame">
        <div className="rai-modal__head">
          <h2 id={titleId} className="rai-modal__title">
            {title}
          </h2>
          <button type="button" className="rai-modal__close" aria-label="Close" onClick={onClose}>
            <Icon name="x" size={18} />
          </button>
        </div>
        <div className="rai-modal__body">{children}</div>
      </div>
    </dialog>
  );
}
