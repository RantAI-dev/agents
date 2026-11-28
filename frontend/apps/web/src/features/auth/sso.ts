export type SsoLookup = { kind: "invalid"; message: string } | { kind: "found"; domain: string };

const DOMAIN_RE = /^(?=.{1,253}$)(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/;

/** Accepts a work email or a bare domain and returns the organization domain to look up. */
export function ssoDomainFrom(input: string): SsoLookup {
  const value = input.trim().toLowerCase();
  if (!value) return { kind: "invalid", message: "Enter your work email or company domain." };
  const at = value.lastIndexOf("@");
  const domain = at >= 0 ? value.slice(at + 1) : value;
  if (at === 0 || !DOMAIN_RE.test(domain)) {
    return { kind: "invalid", message: "That doesn't look like a work email or domain." };
  }
  return { kind: "found", domain };
}

export function isLikelyEmail(value: string): boolean {
  return /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(value.trim());
}
