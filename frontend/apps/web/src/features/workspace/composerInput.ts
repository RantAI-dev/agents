import { type RefObject, useLayoutEffect } from "react";

/** Two 24px lines, matching `rows={2}`; the textarea never shrinks below this. */
export const COMPOSER_MIN_HEIGHT = 48;
export const COMPOSER_MAX_HEIGHT = 200;

/** Height for a textarea whose content measures `scrollHeight`, clamped to the composer range. */
export function grownHeight(scrollHeight: number): number {
  return Math.min(COMPOSER_MAX_HEIGHT, Math.max(COMPOSER_MIN_HEIGHT, scrollHeight));
}

/** Grows the textarea with its content and shrinks it back when the text is cleared. */
export function useAutoGrow(ref: RefObject<HTMLTextAreaElement | null>, value: string) {
  // biome-ignore lint/correctness/useExhaustiveDependencies: `value` is the trigger; the size is read from the element.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = "auto";
    const next = grownHeight(el.scrollHeight);
    el.style.height = `${next}px`;
    el.style.overflowY = el.scrollHeight > COMPOSER_MAX_HEIGHT ? "auto" : "hidden";
  }, [ref, value]);
}

/** True for the upload shortcut: Ctrl+U, or ⌘U on Apple keyboards. */
export function isUploadShortcut(event: {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
}): boolean {
  return (
    (event.ctrlKey || event.metaKey) &&
    !event.altKey &&
    !event.shiftKey &&
    event.key.toLowerCase() === "u"
  );
}

/** Whether a drag carries files (and not just text being moved around). */
export function dragHasFiles(types: readonly string[] | DOMStringList | undefined): boolean {
  if (!types) return false;
  return Array.from(types as ArrayLike<string>).includes("Files");
}

interface ClipboardLike {
  files: ArrayLike<File>;
  items?: ArrayLike<{ kind: string; getAsFile: () => File | null }>;
}

let pasteSeq = 0;

/**
 * Files on a paste. Screenshots arrive as a generic `image.png`, which would replace the
 * previous paste by name, so pasted images get a unique `Pasted image N.png` name.
 */
export function pastedFiles(data: ClipboardLike): File[] {
  let list = Array.from(data.files);
  if (list.length === 0 && data.items) {
    list = Array.from(data.items).flatMap((item) => {
      const file = item.kind === "file" ? item.getAsFile() : null;
      return file ? [file] : [];
    });
  }
  return list.map((file) => {
    if (!file.type.startsWith("image/") || !/^image\.\w+$|^$/.test(file.name)) return file;
    pasteSeq += 1;
    const ext = file.type.split("/")[1]?.replace("jpeg", "jpg") ?? "png";
    return new File([file], `Pasted image ${pasteSeq}.${ext}`, { type: file.type });
  });
}
