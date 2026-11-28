export interface Person {
  id: string;
  name: string;
  team: string;
  role: string;
}

export interface Feature {
  id: string;
  label: string;
}

export interface AccessStep {
  layer: string;
  detail: string;
  passed: boolean;
}

export interface AccessResult {
  allowed: boolean;
  summary: string;
  steps: AccessStep[];
}

export const PEOPLE: readonly Person[] = [
  { id: "dina", name: "Dina Pratama", team: "Legal", role: "Member" },
  { id: "budi", name: "Budi Santoso", team: "People & HR", role: "Member" },
  { id: "maya", name: "Maya Lestari", team: "Product", role: "Agent Builder" },
  { id: "shiro", name: "Shiro", team: "Product", role: "Admin" },
];

export const FEATURES: readonly Feature[] = [
  { id: "chat", label: "Chat" },
  { id: "agents.create", label: "Create agents" },
  { id: "tools.docusign", label: "Use DocuSign" },
  { id: "prisms.share", label: "Share Prisms outside the org" },
];

/** Which roles may use a feature, which teams have it granted, and what the org turned off. */
const POLICY = {
  orgDisabled: new Set(["prisms.share"]),
  roleAllows: {
    Admin: ["chat", "agents.create", "tools.docusign", "prisms.share"],
    "Agent Builder": ["chat", "agents.create"],
    Member: ["chat", "tools.docusign"],
  } as Record<string, readonly string[]>,
  teamGrants: {
    "tools.docusign": ["Legal"],
  } as Record<string, readonly string[]>,
};

/**
 * Dry-run of the access layers, outermost first. Evaluation stops at the first layer
 * that says no, so admins see exactly where access is blocked.
 */
export function checkAccess(personId: string, featureId: string): AccessResult {
  const person = PEOPLE.find((p) => p.id === personId);
  const feature = FEATURES.find((f) => f.id === featureId);
  if (!person || !feature) {
    return { allowed: false, summary: "Pick a person and a feature to check.", steps: [] };
  }

  const grantedTeams = POLICY.teamGrants[feature.id];
  const layers: Array<{ layer: string; passed: boolean; yes: string; no: string }> = [
    { layer: "Workspace", passed: true, yes: "Feature is available", no: "" },
    {
      layer: "Organization",
      passed: !POLICY.orgDisabled.has(feature.id),
      yes: "Turned on for everyone",
      no: "Turned off for the whole organization",
    },
    {
      layer: "Role",
      passed: (POLICY.roleAllows[person.role] ?? []).includes(feature.id),
      yes: `${person.role} role includes it`,
      no: `${person.role} role doesn't include it`,
    },
    {
      layer: "Team",
      passed: !grantedTeams || grantedTeams.includes(person.team) || person.role === "Admin",
      yes: grantedTeams ? `Granted to ${person.team}` : "No team restriction",
      no: `Only granted to ${grantedTeams?.join(", ") ?? ""}`,
    },
  ];

  const steps: AccessStep[] = [];
  for (const l of layers) {
    steps.push({ layer: l.layer, detail: l.passed ? l.yes : l.no, passed: l.passed });
    if (!l.passed) {
      return {
        allowed: false,
        summary: `${person.name} can't ${feature.label.toLowerCase()}.`,
        steps,
      };
    }
  }
  return { allowed: true, summary: `${person.name} can ${feature.label.toLowerCase()}.`, steps };
}
