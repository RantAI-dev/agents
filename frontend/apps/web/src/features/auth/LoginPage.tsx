import { Button, Icon, useTheme } from "@rantai/ui";
import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { type RantaiApi, api as liveApi } from "../../lib/api";
import { BrandMark } from "../workspace/BrandMark";
import { LoginShowcase } from "./LoginShowcase";
import {
  type SocialAuthProvider,
  SocialButtons,
  authErrorMessage,
  socialProvidersFromIds,
} from "./SocialButtons";
import { discoverRoute, signInWithPassword } from "./session";
import { isLikelyEmail, ssoDomainFrom } from "./sso";

type Step =
  | { kind: "password" }
  | { kind: "sso" }
  | { kind: "sso-found"; domain: string; startPath: string | null };

export interface LoginPageProps {
  api?: RantaiApi;
  initialSocialProviders?: readonly SocialAuthProvider[];
  onNavigate?: (to: string) => void;
}

export function LoginPage({ api = liveApi, initialSocialProviders, onNavigate }: LoginPageProps) {
  const { theme, toggleTheme } = useTheme();
  const [step, setStep] = useState<Step>({ kind: "password" });
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [capsLock, setCapsLock] = useState(false);
  const [ssoInput, setSsoInput] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [shaking, setShaking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [ssoHint, setSsoHint] = useState<{ domain: string; startPath: string | null } | null>(null);
  const [socialProviders, setSocialProviders] = useState<readonly SocialAuthProvider[]>(
    initialSocialProviders ?? [],
  );
  const passwordRef = useRef<HTMLInputElement | null>(null);
  const blurSeq = useRef(0);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const params = new URLSearchParams(window.location.search);
    const code = params.get("auth_error");
    if (code) {
      setError(authErrorMessage(code));
      params.delete("auth_error");
      const nextSearch = params.toString();
      const nextUrl = `${window.location.pathname}${nextSearch ? `?${nextSearch}` : ""}${window.location.hash}`;
      window.history.replaceState(null, "", nextUrl);
    }
  }, []);

  useEffect(() => {
    if (initialSocialProviders !== undefined) return;
    if (typeof window === "undefined") return;
    let active = true;
    void api
      .getAuthProviders()
      .then((body) => {
        if (!active) return;
        setSocialProviders(socialProvidersFromIds(body.social));
      })
      .catch(() => {
        // Older or on-prem servers without social providers simply omit the buttons.
      });
    return () => {
      active = false;
    };
  }, [api, initialSocialProviders]);

  const signIn = async (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    const outcome = await signInWithPassword(api, email, password);
    setBusy(false);
    if (outcome.kind === "error") {
      setError(outcome.message);
      setShaking(true);
      passwordRef.current?.focus();
      passwordRef.current?.select();
      return;
    }
    setError(null);
    onNavigate?.("/");
  };

  /** Quietly checks the domain on blur; ignores stale out-of-order responses. */
  const checkEmail = async () => {
    const seq = ++blurSeq.current;
    if (!isLikelyEmail(email)) {
      setSsoHint(null);
      return;
    }
    const route = await discoverRoute(api, email);
    if (blurSeq.current !== seq) return;
    setSsoHint(route.kind === "sso" ? { domain: route.domain, startPath: route.startPath } : null);
  };

  const findSso = async (event: FormEvent) => {
    event.preventDefault();
    const result = ssoDomainFrom(ssoInput);
    if (result.kind === "invalid") {
      setError(result.message);
      setShaking(true);
      return;
    }
    setBusy(true);
    const route = await discoverRoute(api, ssoInput);
    setBusy(false);
    if (route.kind === "error") {
      setError(route.message);
      setShaking(true);
      return;
    }
    if (route.kind === "password") {
      setError(`${result.domain} doesn't use single sign-on yet. Sign in with email instead.`);
      setShaking(true);
      return;
    }
    setError(null);
    setStep({ kind: "sso-found", domain: route.domain, startPath: route.startPath });
  };

  const goTo = (next: Step) => {
    setError(null);
    setStep(next);
  };

  const startEnterpriseSso = (domain: string, startPath?: string | null) => {
    const target = startPath ?? `/v1/auth/sso/start?domain=${encodeURIComponent(domain)}`;
    window.location.assign(target);
  };

  return (
    <div className="login-shell">
      <LoginShowcase />

      <main className="login-main">
        <header className="login-topbar">
          <button
            type="button"
            className="login-topbar__brand"
            onClick={() => onNavigate?.("/landing")}
          >
            <BrandMark size={26} />
            <span>RantAI Agents</span>
          </button>
          <div className="login-topbar__actions">
            <button
              type="button"
              className="login-topbar__link"
              onClick={() => onNavigate?.("/landing")}
            >
              Overview
            </button>
            <button
              type="button"
              className="login-theme-btn"
              onClick={toggleTheme}
              aria-label={theme === "dark" ? "Switch to light mode" : "Switch to dark mode"}
              title={theme === "dark" ? "Switch to light mode" : "Switch to dark mode"}
            >
              <Icon name={theme === "dark" ? "sun" : "moon"} size={15} />
            </button>
          </div>
        </header>

        <div className="login-center">
          <div className="login-card">
            <LoginShowcase compact />

            <h1 className="login-title">
              {step.kind === "password" ? "Sign in to RantAI Agents" : "Sign in with SSO"}
            </h1>
            <p className="login-sub">
              {step.kind === "password"
                ? "Enter your workspace credentials or continue with your account."
                : "Use your company work email or domain to continue."}
            </p>

            {step.kind === "password" ? (
              <>
                <SocialButtons providers={socialProviders} disabled={busy} />
                {socialProviders.length > 0 ? (
                  <div className="login-divider">
                    <span>or continue with email</span>
                  </div>
                ) : null}

                <form
                  className={shaking ? "login-form login-shake" : "login-form"}
                  onSubmit={(e) => void signIn(e)}
                  onAnimationEnd={(e) => {
                    if (e.target === e.currentTarget) setShaking(false);
                  }}
                  noValidate
                >
                  <label className="field">
                    <span className="field__label">Email</span>
                    <input
                      className="field__input"
                      type="email"
                      autoComplete="email"
                      autoCapitalize="none"
                      spellCheck={false}
                      placeholder="you@company.com"
                      value={email}
                      onChange={(e) => {
                        blurSeq.current += 1;
                        setEmail(e.target.value);
                        setSsoHint(null);
                        setError(null);
                      }}
                      onBlur={() => void checkEmail()}
                      disabled={busy}
                    />
                  </label>

                  {ssoHint ? (
                    <output className="login-found">
                      <Icon name="shield" size={18} />
                      <div>
                        <b>{ssoHint.domain} uses single sign-on</b>
                        <span>
                          <button
                            type="button"
                            className="login-link"
                            onClick={() => {
                              setSsoInput(email);
                              goTo({
                                kind: "sso-found",
                                domain: ssoHint.domain,
                                startPath: ssoHint.startPath,
                              });
                            }}
                          >
                            Continue with SSO
                          </button>
                        </span>
                      </div>
                    </output>
                  ) : null}

                  <label className="field">
                    <span className="field__label">Password</span>
                    <div className="login-pw">
                      <input
                        ref={passwordRef}
                        className="field__input login-pw__input"
                        type={showPassword ? "text" : "password"}
                        autoComplete="current-password"
                        placeholder="Enter your password"
                        value={password}
                        onChange={(e) => {
                          setPassword(e.target.value);
                          setError(null);
                        }}
                        onKeyDown={(e) => setCapsLock(e.getModifierState("CapsLock"))}
                        onKeyUp={(e) => setCapsLock(e.getModifierState("CapsLock"))}
                        onBlur={() => setCapsLock(false)}
                        disabled={busy}
                      />
                      <button
                        type="button"
                        className="login-pw__toggle"
                        tabIndex={-1}
                        disabled={busy}
                        onClick={() => setShowPassword((v) => !v)}
                        aria-label={showPassword ? "Hide password" : "Show password"}
                      >
                        {showPassword ? "Hide" : "Show"}
                      </button>
                    </div>
                    {capsLock ? (
                      <span className="login-caps" role="alert">
                        <Icon name="alert" size={13} />
                        Caps Lock is on
                      </span>
                    ) : null}
                  </label>

                  {error ? (
                    <p className="login-error" role="alert">
                      {error}
                    </p>
                  ) : null}

                  <Button
                    type="submit"
                    variant="primary"
                    size="lg"
                    className="login-submit"
                    disabled={busy}
                  >
                    {busy ? "Signing in…" : "Sign in"}
                  </Button>

                  <div className="login-divider">
                    <span>enterprise</span>
                  </div>

                  <Button
                    size="lg"
                    variant="secondary"
                    icon={<Icon name="key" size={16} />}
                    onClick={() => goTo({ kind: "sso" })}
                  >
                    Continue with company SSO
                  </Button>
                </form>
              </>
            ) : null}

            {step.kind === "sso" ? (
              <form
                className={shaking ? "login-form login-shake" : "login-form"}
                onSubmit={(e) => void findSso(e)}
                onAnimationEnd={(e) => {
                  if (e.target === e.currentTarget) setShaking(false);
                }}
                noValidate
              >
                <label className="field">
                  <span className="field__label">Work email or company domain</span>
                  <input
                    className="field__input"
                    autoComplete="email"
                    placeholder="you@company.com or company.com"
                    value={ssoInput}
                    onChange={(e) => {
                      setSsoInput(e.target.value);
                      setError(null);
                    }}
                    disabled={busy}
                  />
                </label>
                {error ? (
                  <p className="login-error" role="alert">
                    {error}
                  </p>
                ) : null}
                <Button
                  type="submit"
                  variant="primary"
                  size="lg"
                  className="login-submit"
                  disabled={busy}
                >
                  {busy ? "Looking up…" : "Find my organization"}
                </Button>
              </form>
            ) : null}

            {step.kind === "sso-found" ? (
              <div className="login-form">
                <output className="login-found">
                  <Icon name="shield" size={18} />
                  <div>
                    <b>{step.domain}</b>
                    <span>You'll continue on your company's identity provider.</span>
                  </div>
                </output>
                <Button
                  variant="primary"
                  size="lg"
                  className="login-submit"
                  onClick={() => startEnterpriseSso(step.domain, step.startPath)}
                >
                  Continue to {step.domain}
                </Button>
              </div>
            ) : null}

            {step.kind === "password" ? null : (
              <button
                type="button"
                className="login-back"
                onClick={() => goTo({ kind: "password" })}
              >
                <Icon name="chevron-left" size={14} />
                Sign in with email instead
              </button>
            )}
          </div>
        </div>

        <footer className="login-foot">
          <span>© {new Date().getFullYear()} RantAI Agents · Governed workspace</span>
          <button
            type="button"
            className="login-foot__link"
            onClick={() => onNavigate?.("/landing")}
          >
            Explore platform
          </button>
        </footer>
      </main>
    </div>
  );
}

/** Router-bound wrapper used by `routes/login.tsx`. */
export function RoutedLoginPage({ api = liveApi }: { api?: RantaiApi }) {
  const navigate = useNavigate();
  return <LoginPage api={api} onNavigate={(to) => void navigate({ to })} />;
}
