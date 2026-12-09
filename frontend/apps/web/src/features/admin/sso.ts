import type { CreateIdentityProviderRequest } from "@rantai/api-client";

export const SSO_KINDS = [{ value: "oidc", label: "OpenID Connect (OIDC)" }] as const;

const DOMAIN_RE = /^(?=.{1,253}$)([a-z0-9-]+\.)+[a-z]{2,}$/;

export interface SsoDraft {
  kind: string;
  displayName: string;
  issuerUrl: string;
  clientId: string;
  domain: string;
}

export function ssoRequest(
  d: SsoDraft,
): { ok: true; body: CreateIdentityProviderRequest } | { ok: false; message: string } {
  const displayName = d.displayName.trim();
  const issuerUrl = d.issuerUrl.trim();
  const clientId = d.clientId.trim();
  const domain = d.domain.trim().toLowerCase();
  if (!displayName) return { ok: false, message: "Name the provider." };
  if (!/^https:\/\//.test(issuerUrl)) return { ok: false, message: "Issuer URL must use https." };
  if (!clientId) return { ok: false, message: "Enter the client ID." };
  if (domain && !DOMAIN_RE.test(domain))
    return { ok: false, message: "Enter a domain like acme.co." };
  return {
    ok: true,
    body: {
      kind: d.kind,
      displayName,
      issuerUrl,
      clientId,
      ...(domain ? { pendingDomain: domain } : {}),
    },
  };
}

export const EMPTY_SSO_DRAFT: SsoDraft = {
  kind: "oidc",
  displayName: "",
  issuerUrl: "",
  clientId: "",
  domain: "",
};
