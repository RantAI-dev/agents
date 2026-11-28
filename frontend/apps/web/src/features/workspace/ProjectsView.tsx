import type { ProjectDto } from "@rantai/api-client";
import { EmptyState, Icon } from "@rantai/ui";

/** Projects from `GET /v1/projects`; an empty or unavailable list keeps the calm placeholder. */
export function ProjectsView({ projects }: { projects: readonly ProjectDto[] }) {
  if (projects.length === 0) {
    return (
      <div className="main__placeholder">
        <EmptyState
          icon="projects"
          title="No projects yet"
          description="Projects keep related chats, files, and instructions together."
        />
      </div>
    );
  }
  return (
    <section className="projects" aria-label="Projects">
      <h1 className="projects__title">Projects</h1>
      <ul className="projects__grid">
        {projects.map((p) => (
          <li key={p.id} className="projects__card">
            <Icon name="projects" size={16} />
            <b>{p.name}</b>
            {p.description ? <span>{p.description}</span> : null}
          </li>
        ))}
      </ul>
    </section>
  );
}
