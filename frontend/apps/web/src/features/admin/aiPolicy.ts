// Pure rules behind Admin → AI policy: labels, immutable edits to the policy document, and
// Presidio ad-hoc recognizer import/export. The server validates everything again on save.
import type {
  AiPolicy,
  BuiltinEntity,
  CustomRecognizer,
  DenyTopic,
  GuardMode,
  PiiAction,
  SafetyCategory,
  SafetyRule,
} from "@rantai/api-client";

export type Direction = "input" | "output";

export const BUILTIN_LABEL: Record<BuiltinEntity, { label: string; hint: string }> = {
  nik: { label: "NIK", hint: "16-digit population ID, date checked" },
  npwp: { label: "NPWP", hint: "Tax ID, 15 or 16 digits" },
  bpjs: { label: "BPJS", hint: "13-digit health card, near “BPJS” or “KIS”" },
  phone: { label: "Phone number", hint: "+62 and international numbers" },
  bank_account: { label: "Bank account", hint: "Near “rekening” or “account”" },
  payment_card: { label: "Payment card", hint: "Card numbers passing the Luhn check" },
  email: { label: "Email address", hint: "" },
  iban: { label: "IBAN", hint: "Checksum verified" },
  ip_address: { label: "IP address", hint: "IPv4 and IPv6" },
  secret: { label: "Secrets and API keys", hint: "Key formats and private-key blocks" },
};

export const SAFETY_LABEL: Record<SafetyCategory, string> = {
  violence: "Violence",
  illegal_activity: "Illegal activity",
  sexual: "Sexual content",
  pii: "Personal data the rules miss",
  self_harm: "Self-harm",
  unethical_acts: "Hate, harassment and unethical acts",
  politically_sensitive: "Politically sensitive",
  copyright: "Copyright",
  jailbreak: "Jailbreak attempts",
};

export const ACTION_OPTIONS: { value: PiiAction; label: string }[] = [
  { value: "allow", label: "Allow" },
  { value: "mask", label: "Mask" },
  { value: "block", label: "Block" },
];

export const MODE_OPTIONS: { value: GuardMode; label: string }[] = [
  { value: "off", label: "Off" },
  { value: "monitor", label: "Monitor" },
  { value: "enforce", label: "Enforce" },
];

export function setBuiltinAction(
  policy: AiPolicy,
  entity: BuiltinEntity,
  direction: Direction,
  action: PiiAction,
): AiPolicy {
  return {
    ...policy,
    pii: {
      ...policy.pii,
      builtins: policy.pii.builtins.map((r) =>
        r.entity === entity ? { ...r, [direction]: action, enabled: true } : r,
      ),
    },
  };
}

export function setSafetyRule(
  policy: AiPolicy,
  category: SafetyCategory,
  change: Partial<Omit<SafetyRule, "category">>,
): AiPolicy {
  return {
    ...policy,
    safety: {
      ...policy.safety,
      categories: policy.safety.categories.map((r) =>
        r.category === category ? { ...r, ...change } : r,
      ),
    },
  };
}

/** Replaces the recognizer at `index`, or appends when `index` is null. */
export function upsertCustom(
  policy: AiPolicy,
  index: number | null,
  recognizer: CustomRecognizer,
): AiPolicy {
  const custom =
    index === null
      ? [...policy.pii.custom, recognizer]
      : policy.pii.custom.map((r, i) => (i === index ? recognizer : r));
  return { ...policy, pii: { ...policy.pii, custom } };
}

export function removeCustom(policy: AiPolicy, index: number): AiPolicy {
  return {
    ...policy,
    pii: { ...policy.pii, custom: policy.pii.custom.filter((_, i) => i !== index) },
  };
}

export function upsertTopic(policy: AiPolicy, index: number | null, topic: DenyTopic): AiPolicy {
  const denyTopics =
    index === null
      ? [...policy.topics.denyTopics, topic]
      : policy.topics.denyTopics.map((t, i) => (i === index ? topic : t));
  return { ...policy, topics: { ...policy.topics, denyTopics } };
}

export function removeTopic(policy: AiPolicy, index: number): AiPolicy {
  return {
    ...policy,
    topics: {
      ...policy.topics,
      denyTopics: policy.topics.denyTopics.filter((_, i) => i !== index),
    },
  };
}

/** One entry per line, trimmed, blanks and duplicates dropped. */
export function linesOf(text: string): string[] {
  return [
    ...new Set(
      text
        .split("\n")
        .map((l) => l.trim())
        .filter(Boolean),
    ),
  ];
}

/** A stable topic id from its description: `competitor_pricing`. */
export function topicIdFrom(description: string, taken: readonly string[]): string {
  const base =
    description
      .toLowerCase()
      .normalize("NFKD")
      .replace(/[^a-z0-9]+/g, "_")
      .replace(/^_+|_+$/g, "")
      .slice(0, 32) || "topic";
  let id = base;
  for (let n = 2; taken.includes(id); n++) id = `${base}_${n}`.slice(0, 40);
  return id;
}

/** An upper-case entity label from a free name: `Employee ID` → `EMPLOYEE_ID`. */
export function entityFrom(name: string): string {
  const label = name
    .toUpperCase()
    .replace(/[^A-Z0-9]+/g, "_")
    .replace(/^_+|_+$/g, "")
    .slice(0, 40);
  if (!label) return "";
  return /^[A-Z]/.test(label) ? label : `X_${label}`.slice(0, 40);
}

export function blankRecognizer(): CustomRecognizer {
  return {
    name: "",
    entity: "",
    enabled: true,
    patterns: [{ regex: "", score: 0.6 }],
    context: [],
    validator: "none",
    denyList: [],
    input: "mask",
    output: "mask",
    minScore: 0.5,
  };
}

interface PresidioPattern {
  name?: string;
  regex: string;
  score: number;
}

interface PresidioRecognizer {
  name: string;
  supported_language: string;
  supported_entity: string;
  patterns: PresidioPattern[];
  context: string[];
  deny_list: string[];
}

const strings = (v: unknown): string[] =>
  Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];

const score = (v: unknown, fallback: number): number =>
  typeof v === "number" && v >= 0 && v <= 1 ? v : fallback;

/**
 * Reads Presidio ad-hoc recognizers (one object, an array, or `{ "recognizers": [...] }`).
 * Presidio has no actions or validators, so imports mask both ways with no validator.
 */
export function fromPresidio(
  text: string,
): { ok: true; recognizers: CustomRecognizer[] } | { ok: false; message: string } {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    return { ok: false, message: "That isn't valid JSON." };
  }
  const list: unknown[] = Array.isArray(raw)
    ? raw
    : typeof raw === "object" &&
        raw !== null &&
        Array.isArray((raw as { recognizers?: unknown }).recognizers)
      ? (raw as { recognizers: unknown[] }).recognizers
      : [raw];
  const out: CustomRecognizer[] = [];
  for (const [i, item] of list.entries()) {
    if (typeof item !== "object" || item === null) {
      return { ok: false, message: `Recognizer ${i + 1} isn't an object.` };
    }
    const r = item as Record<string, unknown>;
    const name = typeof r.name === "string" ? r.name.trim() : "";
    const entitySource =
      typeof r.supported_entity === "string"
        ? r.supported_entity
        : (strings(r.supported_entities)[0] ?? name);
    const patterns = Array.isArray(r.patterns)
      ? r.patterns.flatMap((p) => {
          const row = p as Record<string, unknown>;
          return typeof row?.regex === "string"
            ? [{ regex: row.regex, score: score(row.score, 0.5) }]
            : [];
        })
      : [];
    const denyList = strings(r.deny_list);
    if (!name || (patterns.length === 0 && denyList.length === 0)) {
      return { ok: false, message: `Recognizer ${i + 1} needs a name and a pattern or deny list.` };
    }
    out.push({
      ...blankRecognizer(),
      name,
      entity: entityFrom(entitySource),
      patterns,
      context: strings(r.context),
      denyList,
    });
  }
  return { ok: true, recognizers: out };
}

export function toPresidio(recognizers: readonly CustomRecognizer[]): PresidioRecognizer[] {
  return recognizers.map((r) => ({
    name: r.name,
    supported_language: "id",
    supported_entity: r.entity,
    patterns: r.patterns.map((p, i) => ({ name: `${r.entity.toLowerCase()}_${i + 1}`, ...p })),
    context: [...r.context],
    deny_list: [...r.denyList],
  }));
}
