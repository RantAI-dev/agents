import type { McpServerDto, McpToolDto } from "@rantai/api-client";
import { Badge, Icon } from "@rantai/ui";
import { useState } from "react";
import { McpLogo } from "../tools/McpLogo";
import { policyInfo } from "../tools/tools";
import { setIds, toggleId } from "./agentDraft";

/** A tool the server dropped stays listed only while picked, so it can still be unpicked. */
export function pickableTools(
  server: McpServerDto,
  toolIds: readonly string[],
): readonly McpToolDto[] {
  return server.tools.filter((t) => t.catalogState !== "removed" || toolIds.includes(t.id));
}

export interface ToolPickerProps {
  servers: readonly McpServerDto[];
  toolIds: readonly string[];
  onChange: (toolIds: string[]) => void;
  /** Servers open on first render (tests). */
  defaultOpenIds?: readonly string[];
}

/** Integrations first; a server's tools appear once it is opened. */
export function ToolPicker({ servers, toolIds, onChange, defaultOpenIds = [] }: ToolPickerProps) {
  const [openIds, setOpenIds] = useState<readonly string[]>(defaultOpenIds);
  return (
    <ul className="ag-list" aria-label="Integrations">
      {servers.map((server) => {
        const tools = pickableTools(server, toolIds);
        if (tools.length === 0) return null;
        const open = openIds.includes(server.id);
        const ids = tools.map((t) => t.id);
        const picked = ids.filter((id) => toolIds.includes(id)).length;
        const all = picked === ids.length;
        const bodyId = `ag-tools-${server.id}`;
        return (
          <li key={server.id} className="ag-srv">
            <button
              type="button"
              className="ag-srv__toggle"
              aria-expanded={open}
              aria-controls={open ? bodyId : undefined}
              onClick={() => setOpenIds(toggleId(openIds, server.id))}
            >
              <span className="tl-tile" aria-hidden="true">
                <McpLogo endpointUrl={server.endpointUrl} />
              </span>
              <span className="ag-srv__name">
                {server.name}
                {server.isEnabled ? null : <span className="ag-muted"> · disabled</span>}
              </span>
              <span className={picked > 0 ? "ag-srv__count is-picked" : "ag-srv__count"}>
                {picked > 0
                  ? `${picked} of ${ids.length} selected`
                  : `${ids.length} ${ids.length === 1 ? "tool" : "tools"}`}
              </span>
              <Icon name={open ? "chevron-down" : "chevron-right"} size={15} />
            </button>
            {open ? (
              <div className="ag-srv__body" id={bodyId}>
                <label className="ag-check ag-srv__all">
                  <input
                    type="checkbox"
                    aria-label={`Select all ${server.name} tools`}
                    checked={all}
                    ref={(el) => {
                      if (el) el.indeterminate = picked > 0 && !all;
                    }}
                    onChange={() => onChange(setIds(toolIds, ids, !all))}
                  />
                  <span>Select all</span>
                </label>
                <ul className="ag-srv__tools" aria-label={`${server.name} tools`}>
                  {tools.map((tool) => {
                    const policy = policyInfo(tool.approvalPolicy);
                    return (
                      <li key={tool.id} className="ag-list__row">
                        <label className="ag-check">
                          <input
                            type="checkbox"
                            checked={toolIds.includes(tool.id)}
                            onChange={() => onChange(toggleId(toolIds, tool.id))}
                          />
                          <span className="ag-list__text">
                            <b className="ag-mono">{tool.toolName}</b>
                            {tool.description ? <span>{tool.description}</span> : null}
                          </span>
                        </label>
                        {tool.catalogState === "removed" ? (
                          <Badge tone="danger">Removed</Badge>
                        ) : null}
                        <Badge tone={policy.tone} data-policy={tool.approvalPolicy}>
                          {policy.label}
                        </Badge>
                      </li>
                    );
                  })}
                </ul>
              </div>
            ) : null}
          </li>
        );
      })}
    </ul>
  );
}
