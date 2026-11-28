import { describe, expect, test } from "bun:test";
import { isLikelyEmail, ssoDomainFrom } from "./sso";

describe("SSO domain discovery", () => {
  test("takes the domain from a work email or a bare domain", () => {
    expect(ssoDomainFrom(" Dina@Acme.co ")).toEqual({ kind: "found", domain: "acme.co" });
    expect(ssoDomainFrom("legal.acme.co.id")).toEqual({
      kind: "found",
      domain: "legal.acme.co.id",
    });
  });

  test("rejects empty or malformed input with a plain message", () => {
    expect(ssoDomainFrom("").kind).toBe("invalid");
    expect(ssoDomainFrom("@acme.co").kind).toBe("invalid");
    expect(ssoDomainFrom("acme").kind).toBe("invalid");
    expect(ssoDomainFrom("me@-bad-.com").kind).toBe("invalid");
  });

  test("checks email shape for password sign-in", () => {
    expect(isLikelyEmail("shiro@acme.co")).toBe(true);
    expect(isLikelyEmail("shiro")).toBe(false);
  });
});
