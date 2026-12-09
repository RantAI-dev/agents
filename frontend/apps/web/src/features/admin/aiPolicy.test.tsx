import { describe, expect, test } from "bun:test";
import type { AiPolicy, BuiltinEntity, SafetyCategory } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import {
  entityFrom,
  fromPresidio,
  linesOf,
  removeTopic,
  setBuiltinAction,
  setSafetyRule,
  toPresidio,
  topicIdFrom,
  upsertCustom,
  upsertTopic,
} from "./aiPolicy";
import { SafetyCard, TopicsCard } from "./sections/AiPolicyGuards";
import { PiiCard } from "./sections/AiPolicyPii";

const ENTITIES: BuiltinEntity[] = [
  "nik",
  "npwp",
  "bpjs",
  "phone",
  "bank_account",
  "payment_card",
  "email",
  "iban",
  "ip_address",
  "secret",
];
const CATEGORIES: SafetyCategory[] = [
  "violence",
  "self_harm",
  "sexual",
  "hate",
  "illegal_activity",
  "weapons",
  "jailbreak",
  "pii",
  "politically_sensitive",
];

/** The server's defaults (`AiPolicy::default()` in agents-core). */
function defaults(): AiPolicy {
  return {
    routing: {
      autoEnabled: true,
      switchThreshold: 0.75,
      defaultAgentId: null,
      onTie: "both",
      tieMargin: 0.1,
    },
    pii: {
      builtins: ENTITIES.map((entity) => ({
        entity,
        enabled: true,
        input: entity === "secret" ? "block" : "mask",
        output: "mask",
      })),
      custom: [],
      allowList: [],
    },
    topics: { mode: "monitor", denyTopics: [], injectionCheck: true },
    safety: {
      categories: CATEGORIES.map((category) => ({
        category,
        mode: "monitor",
        strictness: "strict",
      })),
      onUnavailable: "block",
    },
    retractedRetention: "encrypted",
  };
}

const editor = (policy: AiPolicy) => ({ policy, saving: false, save: () => undefined });

describe("AI policy edits", () => {
  test("change one identifier's action without touching the others or the input", () => {
    const before = defaults();
    const after = setBuiltinAction(before, "phone", "output", "block");
    expect(after.pii.builtins.find((r) => r.entity === "phone")?.output).toBe("block");
    expect(after.pii.builtins.find((r) => r.entity === "phone")?.input).toBe("mask");
    expect(after.pii.builtins.find((r) => r.entity === "email")?.output).toBe("mask");
    expect(before.pii.builtins.find((r) => r.entity === "phone")?.output).toBe("mask");
  });

  test("safety rules, topics and recognizers are edited immutably by position", () => {
    const p = setSafetyRule(defaults(), "hate", { mode: "enforce" });
    expect(p.safety.categories.find((r) => r.category === "hate")?.mode).toBe("enforce");
    const withTopic = upsertTopic(p, null, {
      id: "pricing",
      description: "Client pricing",
      examples: [],
    });
    expect(withTopic.topics.denyTopics).toHaveLength(1);
    expect(removeTopic(withTopic, 0).topics.denyTopics).toHaveLength(0);
    const r = upsertCustom(p, null, {
      name: "Employee",
      entity: "EMPLOYEE",
      enabled: true,
      patterns: [{ regex: "EMP-\\d{6}", score: 0.6 }],
      context: [],
      validator: "none",
      denyList: [],
      input: "mask",
      output: "mask",
      minScore: 0.5,
    });
    const first = r.pii.custom[0];
    if (!first) throw new Error("recognizer was not added");
    expect(upsertCustom(r, 0, { ...first, name: "Staff" }).pii.custom[0]?.name).toBe("Staff");
  });

  test("ids and labels are derived the way the server validates them", () => {
    expect(topicIdFrom("Our pricing with clients!", [])).toBe("our_pricing_with_clients");
    expect(topicIdFrom("Pricing", ["pricing"])).toBe("pricing_2");
    expect(entityFrom("Employee ID")).toBe("EMPLOYEE_ID");
    expect(entityFrom("2nd key")).toBe("X_2ND_KEY");
    expect(entityFrom("  ")).toBe("");
    expect(linesOf(" a \n\nb\na ")).toEqual(["a", "b"]);
  });
});

describe("Presidio import and export", () => {
  test("reads an array, a single recognizer, or { recognizers }", () => {
    const one = {
      name: "Employee number",
      supported_language: "id",
      supported_entity: "employee number",
      patterns: [{ name: "p", regex: "EMP-\\d{6}", score: 0.7 }],
      context: ["nip"],
      deny_list: [],
    };
    for (const text of [
      JSON.stringify([one]),
      JSON.stringify(one),
      JSON.stringify({ recognizers: [one] }),
    ]) {
      const parsed = fromPresidio(text);
      expect(parsed.ok).toBe(true);
      if (!parsed.ok) continue;
      expect(parsed.recognizers[0]).toMatchObject({
        name: "Employee number",
        entity: "EMPLOYEE_NUMBER",
        patterns: [{ regex: "EMP-\\d{6}", score: 0.7 }],
        context: ["nip"],
        input: "mask",
        output: "mask",
      });
    }
  });

  test("rejects bad JSON and recognizers with nothing to match", () => {
    expect(fromPresidio("{oops").ok).toBe(false);
    expect(fromPresidio(JSON.stringify({ name: "Empty", patterns: [] })).ok).toBe(false);
  });

  test("export round-trips through import", () => {
    const r = fromPresidio(
      JSON.stringify({ name: "Codename", supported_entity: "CODENAME", deny_list: ["Garuda"] }),
    );
    if (!r.ok) throw new Error(r.message);
    const back = fromPresidio(JSON.stringify(toPresidio(r.recognizers)));
    expect(back.ok && back.recognizers[0]?.denyList).toEqual(["Garuda"]);
  });
});

describe("AI policy cards", () => {
  test("personal data lists every built-in with prompt and answer actions", () => {
    const html = renderToStaticMarkup(<PiiCard editor={editor(defaults())} />);
    for (const label of ["NIK", "NPWP", "BPJS", "Secrets and API keys"])
      expect(html).toContain(label);
    expect(html).toContain('aria-label="NIK in prompts"');
    expect(html).toContain('aria-label="NIK in answers"');
    expect(html).toContain("Import from Presidio");
  });

  test("says plainly when no safety model is installed", () => {
    const without = renderToStaticMarkup(
      <SafetyCard editor={editor(defaults())} installed={false} />,
    );
    expect(without).toContain("No safety model is installed");
    const withModel = renderToStaticMarkup(<SafetyCard editor={editor(defaults())} installed />);
    expect(withModel).not.toContain("No safety model is installed");
    expect(withModel).toContain("Messages are stopped until it");
  });

  test("blocked topics show an empty state, then each topic with its id", () => {
    expect(renderToStaticMarkup(<TopicsCard editor={editor(defaults())} />)).toContain(
      "No topics yet",
    );
    const p = upsertTopic(defaults(), null, {
      id: "client_pricing",
      description: "Client pricing",
      examples: ["Berapa diskon klien X?"],
    });
    const html = renderToStaticMarkup(<TopicsCard editor={editor(p)} />);
    expect(html).toContain("Client pricing");
    expect(html).toContain("deny_topic:client_pricing");
  });
});
