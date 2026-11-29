import { type ReactNode, useEffect, useId, useRef } from "react";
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
      onCancel={(event) => {
        // Escape is handled in onKeyDown so the parent decides when the dialog unmounts.
        event.preventDefault();
      }}
      onClick={(event) => {
        // Clicks on ::backdrop target the dialog itself; content sits in the inner frame.
        if (event.target === event.currentTarget) onClose();
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape") onClose();
      }}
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
