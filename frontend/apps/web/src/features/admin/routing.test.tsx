import { describe, expect, test } from "bun:test";
import type { AiPolicy, AiPolicyDto, DecisionModelOption } from "@rantai/api-client";

type RoutingPolicy = AiPolicy["routing"];
import { renderToStaticMarkup } from "react-dom/server";
import type { RantaiApi } from "../../lib/api";
import { decisionModelChoices, engineChoiceOf, engineHint, engineOf, priceHint } from "./routing";
import { RoutingCard } from "./sections/AiPolicyRouting";

const JEV: DecisionModelOption = {
  id: "~typesafe/jev-latest",
  name: "TypeSafe: Jev",
  promptPricePerMTok: 0.042,
  free: false,
};
const CLEF: DecisionModelOption = {
  id: "cloudflare/clef",
  name: "Cloudflare: Clef",
  promptPricePerMTok: 0,
  free: true,
};

describe("router choice", () => {
  test("automatic is the stored null, both ways", () => {
    expect(engineChoiceOf(null)).toBe("automatic");
    expect(engineChoiceOf(undefined)).toBe("automatic");
    expect(engineOf("automatic")).toBeNull();
    expect(engineOf("decision_model")).toBe("decision_model");
  });

  test("automatic names what it resolves to on this server", () => {
    expect(engineHint("automatic", "decision_model", true)).toBe("Uses the decision model here.");
    expect(engineHint("automatic", "llm", false)).toContain("Uses the language model here.");
    expect(engineHint("automatic", "llm", false)).toContain("aren't set up on this server");
  });
});

describe("decision model picker", () => {
  test("prices read per million tokens; free and unknown are told apart", () => {
    expect(priceHint(JEV)).toBe("$0.042 / 1M");
    expect(priceHint({ ...JEV, promptPricePerMTok: 1.5 })).toBe("$1.50 / 1M");
    expect(priceHint(CLEF)).toBe("Free");
    expect(priceHint({ ...JEV, promptPricePerMTok: 0 })).toBeUndefined();
  });

  test("the platform default comes first, named after the model it resolves to", () => {
    const choices = decisionModelChoices([JEV, CLEF], JEV.id, null);
    expect(choices[0]).toEqual({
      value: "",
      label: "Default · TypeSafe: Jev",
      hint: "$0.042 / 1M",
    });
    expect(choices.map((c) => c.value)).toEqual(["", CLEF.id, JEV.id]);
  });

  test("a stored model the catalog dropped stays visible", () => {
    const choices = decisionModelChoices([JEV], JEV.id, "gone/model");
    expect(choices.at(-1)).toEqual({
      value: "gone/model",
      label: "gone/model",
      hint: "No longer listed",
    });
  });
});

const ROUTING: RoutingPolicy = {
  autoEnabled: true,
  switchThreshold: 0.75,
  defaultAgentId: null,
  onTie: "higher_confidence",
  tieMargin: 0.1,
};

function render(
  routing: Partial<RoutingPolicy>,
  available: boolean,
  effective: "llm" | "decision_model",
) {
  const pending = new Promise<never>(() => {});
  const api = {
    listDefaultAgentChoices: () => pending,
    getAdminDecisionModels: () => pending,
  } as unknown as RantaiApi;
  const dto = {
    capabilities: { decisionModel: available, safetyModel: false },
    effectiveEngine: effective,
    version: 1,
    policy: { routing: { ...ROUTING, ...routing } },
  } as unknown as AiPolicyDto;
  return renderToStaticMarkup(
    <RoutingCard
      api={api}
      dto={dto}
      editor={{ policy: dto.policy, saving: false, save: () => {} }}
    />,
  );
}

describe("routing card", () => {
  test("without a decision-model key, that router cannot be picked and has no picker", () => {
    const html = render({}, false, "llm");
    expect(html).toMatch(/disabled="" name="[^"]*" value="decision_model"/);
    expect(html).not.toContain('aria-label="Decision model"');
    expect(html).not.toContain("Compare routers");
  });

  test("tie settings show only where two agents can tie", () => {
    expect(render({}, false, "llm")).toContain("When two agents fit equally");
    expect(render({}, false, "llm")).toContain("Tie margin");
    const decision = render({}, true, "decision_model");
    expect(decision).not.toContain("When two agents fit equally");
    expect(decision).not.toContain("Tie margin");
  });

  test("automatic on a server with a key shows the model picker and the comparison switch", () => {
    const html = render({}, true, "decision_model");
    expect(html).toMatch(/checked="" value="automatic"/);
    expect(html).toContain('aria-label="Decision model"');
    expect(html).toContain("Compare routers");
  });

  test("choosing the language model hides the model picker", () => {
    const html = render({ engine: "llm" }, true, "llm");
    expect(html).not.toContain('aria-label="Decision model"');
  });
});
