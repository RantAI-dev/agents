import { useState } from "react";
import "./photoField.css";

export interface UserAvatarProps {
  name: string;
  src?: string | null | undefined;
  /** The host's circle: `user-av` in the sidebar, `av-lg` in Settings. */
  className: string;
}

/** A person's photo, or their initial when there is none or it fails to load. */
export function UserAvatar({ name, src, className }: UserAvatarProps) {
  const [failed, setFailed] = useState<string | null>(null);
  if (src && src !== failed) {
    return (
      <img className={`${className} user-photo`} src={src} alt="" onError={() => setFailed(src)} />
    );
  }
  return (
    <span className={className} aria-hidden="true">
      {name.slice(0, 1).toUpperCase()}
    </span>
  );
}
