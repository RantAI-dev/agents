import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import type { AdminSectionId } from "./sections";

/** Cross-link to another admin section; the URL keeps it, so reload and back both work. */
export function SectionLink({
  section,
  agentId,
  children,
  className,
}: {
  section: AdminSectionId;
  agentId?: string;
  children: ReactNode;
  className?: string;
}) {
  return (
    <Link to="/admin" search={agentId ? { section, agentId } : { section }} className={className}>
      {children}
    </Link>
  );
}
