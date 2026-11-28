import type { ReactNode } from "react";

export function PageHead({
  title,
  description,
  actions,
}: { title: string; description: string; actions?: ReactNode }) {
  return (
    <div className="pg-head">
      <div>
        <h1 className="pg-head__title">{title}</h1>
        <p className="pg-head__sub">{description}</p>
      </div>
      {actions ? <div className="pg-head__actions">{actions}</div> : null}
    </div>
  );
}
