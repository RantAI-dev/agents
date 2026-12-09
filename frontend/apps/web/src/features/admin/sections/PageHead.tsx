import { Icon } from "@rantai/ui";
import type { ReactNode } from "react";

export interface PageCrumb {
  label: string;
  onClick: () => void;
}

/** Section title row; with `crumb`, the title reads "Parent / Title" and the parent goes back. */
export function PageHead({
  title,
  description,
  actions,
  crumb,
}: {
  title: string;
  description?: string;
  actions?: ReactNode;
  crumb?: PageCrumb;
}) {
  return (
    <div className="pg-head">
      <div className="pg-head__text">
        <h1 className="pg-head__title">
          {crumb ? (
            <>
              <button type="button" className="pg-head__crumb" onClick={crumb.onClick}>
                {crumb.label}
              </button>
              <Icon name="chevron-right" size={16} className="pg-head__sep" />
            </>
          ) : null}
          <span className="pg-head__current">{title}</span>
        </h1>
        {description ? <p className="pg-head__sub">{description}</p> : null}
      </div>
      {actions ? <div className="pg-head__actions">{actions}</div> : null}
    </div>
  );
}
