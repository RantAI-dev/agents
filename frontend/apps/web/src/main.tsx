import "@rantai/ui/styles.css";
import "./styles/shell.css";
import "./styles/composer-ctx.css";
import "./styles/settings.css";
import "./styles/memory.css";
import "./styles/login.css";
import "./styles/landing.css";
import "./styles/admin.css";
import "./styles/thread.css";
import "./styles/markdown.css";
import "./styles/agents.css";
import "./features/agents/agentEditor.css";
import "./styles/prisms.css";
import "./styles/projects.css";
import "./features/projects/projectWorkspace.css";
import "./styles/knowledge.css";
import "./styles/tools.css";
import "./styles/toolsDetail.css";
import "./styles/citations.css";
import "./styles/ownership-modal.css";
import "./styles/motion.css";
import { RouterProvider } from "@tanstack/react-router";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { router } from "./router";

const container = document.getElementById("root");
if (container) {
  createRoot(container).render(
    <StrictMode>
      <RouterProvider router={router} />
    </StrictMode>,
  );
}
