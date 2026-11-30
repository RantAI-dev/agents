import { useEffect, useState } from "react";

export type SocialProviderId = "google" | "apple" | "github";

export interface SocialAuthProvider {
  id: SocialProviderId;
  label: string;
  startPath: string;
}

const AUTH_ERROR_MESSAGES: Record<string, string> = {
  cancelled: "Sign-in was cancelled. You can try again anytime.",
  oauth_cancelled: "Sign-in was cancelled. You can try again anytime.",
  expired: "Your sign-in session expired. Please try again.",
  oauth_state_invalid: "Your sign-in session expired. Please try again.",
  email_unverified: "Your provider could not confirm a verified email address for this account.",
  link_required:
    "An account with this email already exists. Sign in with your existing method first to link this provider.",
  provider_disabled: "This sign-in provider is not enabled on this workspace.",
  enterprise_required:
    "Your organization requires single sign-on. Continue with company SSO below.",
  sso_required: "Your organization requires single sign-on. Continue with company SSO below.",
  sso_failed: "Single sign-on did not complete. Check with your workspace admin or try again.",
};

const KNOWN_SOCIAL_PROVIDERS: Record<SocialProviderId, SocialAuthProvider> = {
  google: { id: "google", label: "Google", startPath: "/v1/auth/oauth/google/start" },
  apple: { id: "apple", label: "Apple", startPath: "/v1/auth/oauth/apple/start" },
  github: { id: "github", label: "GitHub", startPath: "/v1/auth/oauth/github/start" },
};

/** Maps server-advertised provider IDs to fixed local start routes (ignores unknown IDs). */
export function socialProvidersFromIds(ids: readonly string[] | undefined): SocialAuthProvider[] {
  if (!ids || ids.length === 0) return [];
  const seen = new Set<SocialProviderId>();
  const out: SocialAuthProvider[] = [];
  for (const raw of ids) {
    if (raw === "google" || raw === "apple" || raw === "github") {
      if (!seen.has(raw)) {
        seen.add(raw);
        out.push(KNOWN_SOCIAL_PROVIDERS[raw]);
      }
    }
  }
  return out;
}

/** Maps fixed backend `auth_error` query codes to plain, non-leaky messages. */
export function authErrorMessage(code: string | null): string | null {
  if (!code) return null;
  return AUTH_ERROR_MESSAGES[code] ?? "Could not complete sign-in. Please try again.";
}

function ProviderGlyph({ id }: { id: SocialProviderId }) {
  if (id === "google") {
    return (
      <svg width="17" height="17" viewBox="0 0 24 24" aria-hidden="true">
        <path
          fill="#4285F4"
          d="M23.5 12.3c0-.8-.1-1.6-.2-2.3H12v4.5h6.5a5.6 5.6 0 0 1-2.4 3.7v3h3.9c2.3-2.1 3.5-5.2 3.5-8.9z"
        />
        <path
          fill="#34A853"
          d="M12 24c3.2 0 6-1.1 8-2.9l-3.9-3c-1.1.7-2.5 1.2-4.1 1.2-3.2 0-5.9-2.1-6.8-5H1.2v3.1A12 12 0 0 0 12 24z"
        />
        <path fill="#FBBC05" d="M5.2 14.3a7.2 7.2 0 0 1 0-4.6V6.6H1.2a12 12 0 0 0 0 10.8l4-3.1z" />
        <path
          fill="#EA4335"
          d="M12 4.7c1.8 0 3.3.6 4.6 1.8l3.4-3.4A11.9 11.9 0 0 0 12 0 12 12 0 0 0 1.2 6.6l4 3.1c.9-2.9 3.6-5 6.8-5z"
        />
      </svg>
    );
  }
  if (id === "apple") {
    return (
      <svg width="17" height="17" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
        <path d="M16.4 12.7c0-2.1 1.7-3.1 1.8-3.2-1-1.4-2.5-1.6-3-1.7-1.3-.1-2.5.8-3.1.8-.6 0-1.6-.7-2.7-.7-1.4 0-2.7.8-3.4 2-1.5 2.5-.4 6.2 1 8.2.7 1 1.5 2.1 2.6 2 1-.1 1.4-.7 2.7-.7 1.2 0 1.6.7 2.7.6 1.1 0 1.8-1 2.5-2 .8-1.1 1.1-2.2 1.1-2.3 0 0-2.2-.8-2.2-3zM14.3 6.3c.6-.7 1-1.7.9-2.7-.9 0-1.9.6-2.5 1.3-.5.6-1 1.6-.9 2.6 1 .1 2-.5 2.5-1.2z" />
      </svg>
    );
  }
  return (
    <svg width="17" height="17" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <path d="M12 .5a12 12 0 0 0-3.8 23.4c.6.1.8-.3.8-.6v-2.2c-3.3.7-4-1.4-4-1.4-.5-1.4-1.3-1.8-1.3-1.8-1.1-.7.1-.7.1-.7 1.2.1 1.8 1.2 1.8 1.2 1.1 1.8 2.8 1.3 3.5 1 .1-.8.4-1.3.8-1.6-2.7-.3-5.5-1.3-5.5-6 0-1.3.5-2.4 1.2-3.2-.1-.3-.5-1.5.1-3.2 0 0 1-.3 3.3 1.2a11.4 11.4 0 0 1 6 0c2.3-1.5 3.3-1.2 3.3-1.2.6 1.7.2 2.9.1 3.2.8.8 1.2 1.9 1.2 3.2 0 4.7-2.8 5.7-5.5 6 .4.4.8 1.1.8 2.2v3.3c0 .3.2.7.8.6A12 12 0 0 0 12 .5z" />
    </svg>
  );
}

/**
 * Cloud social sign-in buttons (Google, Apple, GitHub).
 * Renders nothing when the server advertises no social providers (e.g. On-Prem default).
 */
export function SocialButtons({
  providers,
  disabled,
  onStart,
}: {
  providers: readonly SocialAuthProvider[];
  disabled?: boolean;
  onStart?: (startPath: string) => void;
}) {
  const [redirectingId, setRedirectingId] = useState<string | null>(null);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const onPageShow = (event: PageTransitionEvent) => {
      if (event.persisted) setRedirectingId(null);
    };
    window.addEventListener("pageshow", onPageShow);
    return () => window.removeEventListener("pageshow", onPageShow);
  }, []);

  if (providers.length === 0) return null;

  return (
    <div className="login-social" aria-label="Cloud social sign-in">
      {providers.map((provider) => {
        const busy = redirectingId === provider.id;
        return (
          <button
            key={provider.id}
            type="button"
            className="login-social__btn"
            disabled={disabled || redirectingId !== null}
            onClick={() => {
              setRedirectingId(provider.id);
              if (onStart) {
                onStart(provider.startPath);
              } else {
                window.location.assign(provider.startPath);
              }
            }}
          >
            <ProviderGlyph id={provider.id} />
            <span>
              {busy ? `Redirecting to ${provider.label}…` : `Continue with ${provider.label}`}
            </span>
          </button>
        );
      })}
    </div>
  );
}
