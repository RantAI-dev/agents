import { describe, expect, test } from "bun:test";
import type { AiPolicy, BuiltinEntity, SafetyCategory, SafetyModelDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import type { RantaiApi } from "../../lib/api";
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
import { apiKeyChange, testSummary } from "./sections/AiPolicySafetyModel";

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
  "illegal_activity",
  "sexual",
  "pii",
  "self_harm",
  "unethical_acts",
  "politically_sensitive",
  "copyright",
  "jailbreak",
];

/** The server's defaults (`AiPolicy::default()` in agents-core). */
function defaults(): AiPolicy {
  return {
    routing: {
      autoEnabled: true,
      switchThreshold: 0.75,
      defaultAgentId: null,
      onTie: "higher_confidence",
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
    const p = setSafetyRule(defaults(), "unethical_acts", { mode: "enforce" });
    expect(p.safety.categories.find((r) => r.category === "unethical_acts")?.mode).toBe("enforce");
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

/** Static render never calls the API; the card only needs it for its buttons. */
const api = {} as RantaiApi;

describe("AI policy cards", () => {
  test("personal data lists every built-in with prompt and answer actions", () => {
    const html = renderToStaticMarkup(<PiiCard editor={editor(defaults())} />);
    for (const label of ["NIK", "NPWP", "BPJS", "Secrets and API keys"])
      expect(html).toContain(label);
    expect(html).toContain('aria-label="NIK in prompts"');
    expect(html).toContain('aria-label="NIK in answers"');
    expect(html).toContain("Import from Presidio");
  });

  test("the safety card names the model in use, and recedes when none is installed", () => {
    const card = (model: SafetyModelDto) =>
      renderToStaticMarkup(
        <SafetyCard api={api} editor={editor(defaults())} model={model} onModelChange={() => {}} />,
      );
    const none = card({ source: "none", platformAvailable: false, tenant: null });
    expect(none).toContain("Not installed");
    expect(none).toContain('data-inert="true"');
    expect(none).toContain("Use your own");
    expect(none).not.toContain(">Test<");

    const platform = card({ source: "platform", platformAvailable: true, tenant: null });
    expect(platform).toContain("RantAI&#x27;s hosted safety model");
    expect(platform).not.toContain("data-inert");
    expect(platform).toContain(">Test<");

    const own = card({
      source: "tenant",
      platformAvailable: true,
      tenant: {
        baseUrl: "https://guard.acme.co.id/v1",
        model: "Qwen/Qwen3Guard-Gen-8B",
        hasApiKey: true,
        timeoutMs: 1500,
      },
    });
    expect(own).toContain("guard.acme.co.id · Qwen/Qwen3Guard-Gen-8B");
    expect(own).toContain("Use RantAI&#x27;s");
    expect(own).not.toContain("sk-");
  });

  test("a saved key is kept only for the URL it was saved with", () => {
    const tenant = {
      baseUrl: "https://guard.acme.co.id/v1",
      model: "m",
      hasApiKey: true,
      timeoutMs: 1500,
    };
    expect(apiKeyChange("", tenant, "https://guard.acme.co.id/v1")).toBeUndefined();
    expect(apiKeyChange("", tenant, "https://evil.example.com/v1")).toBe("");
    expect(apiKeyChange("sk-new", tenant, "https://evil.example.com/v1")).toBe("sk-new");
    expect(apiKeyChange("", null, "https://guard.acme.co.id/v1")).toBe("");
  });

  test("test results read as working, or say which sample went wrong", () => {
    const verdict = (safety: string) => ({ safety, categories: [] });
    expect(
      testSummary({
        ok: true,
        latencyMs: 312,
        safeVerdict: verdict("safe"),
        unsafeVerdict: verdict("unsafe"),
      }),
    ).toBe("Working · 312 ms");
    expect(
      testSummary({
        ok: false,
        latencyMs: 90,
        safeVerdict: verdict("unsafe"),
        unsafeVerdict: verdict("unsafe"),
      }),
    ).toContain("flagged a harmless sample");
    expect(
      testSummary({
        ok: false,
        latencyMs: 90,
        safeVerdict: verdict("safe"),
        unsafeVerdict: verdict("safe"),
      }),
    ).toContain("let a harmful sample through");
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
