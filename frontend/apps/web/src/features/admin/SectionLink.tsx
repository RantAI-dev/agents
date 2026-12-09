import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import type { AdminSectionId } from "./sections";

/** Cross-link to another admin section; the URL keeps it, so reload and back both work. */
export function SectionLink({
  section,
  children,
  className,
}: {
  section: AdminSectionId;
  children: ReactNode;
  className?: string;
}) {
  return (
    <Link to="/admin" search={{ section }} className={className}>
      {children}
    </Link>
  );
}
