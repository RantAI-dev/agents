import { Button, Icon } from "@rantai/ui";
import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { type RantaiApi, api as liveApi } from "../../lib/api";
import { BrandMark } from "../workspace/BrandMark";
import { discoverRoute, signInWithPassword } from "./session";
import { isLikelyEmail, ssoDomainFrom } from "./sso";

type Step = { kind: "password" } | { kind: "sso" } | { kind: "sso-found"; domain: string };

export function LoginPage({ api = liveApi }: { api?: RantaiApi }) {
  const navigate = useNavigate();
  const [step, setStep] = useState<Step>({ kind: "password" });
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [ssoInput, setSsoInput] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [ssoHint, setSsoHint] = useState<string | null>(null);

  const signIn = async (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    const outcome = await signInWithPassword(api, email, password);
    setBusy(false);
    if (outcome.kind === "error") {
      setError(outcome.message);
      return;
    }
    setError(null);
    void navigate({ to: "/" });
  };

  /** Quietly checks the domain on blur; only a verified IdP route surfaces a hint. */
  const checkEmail = async () => {
    if (!isLikelyEmail(email)) return;
    const route = await discoverRoute(api, email);
    setSsoHint(route.kind === "sso" ? route.domain : null);
  };

  const findSso = async (event: FormEvent) => {
    event.preventDefault();
    const result = ssoDomainFrom(ssoInput);
    if (result.kind === "invalid") {
      setError(result.message);
      return;
    }
    setBusy(true);
    const route = await discoverRoute(api, ssoInput);
    setBusy(false);
    if (route.kind === "error") {
      setError(route.message);
      return;
    }
    if (route.kind === "password") {
      setError(`${result.domain} doesn't use single sign-on yet. Sign in with email instead.`);
      return;
    }
    setError(null);
    setStep({ kind: "sso-found", domain: route.domain });
  };

  const goTo = (next: Step) => {
    setError(null);
    setStep(next);
  };

  return (
    <div className="login">
      <div className="login__card">
        <div className="login__brand">
          <BrandMark size={30} />
        </div>
        <h1 className="login__title">
          {step.kind === "password" ? "Welcome back" : "Sign in with SSO"}
        </h1>
        <p className="login__sub">
          {step.kind === "password"
            ? "Sign in to your RantAI workspace."
            : "Use your company account to continue."}
        </p>

        {step.kind === "password" ? (
          <form className="login__form" onSubmit={(e) => void signIn(e)} noValidate>
            <label className="field">
              <span className="field__label">Email</span>
              <input
                className="field__input"
                type="email"
                autoComplete="email"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                onBlur={() => void checkEmail()}
              />
            </label>
            {ssoHint ? (
              <output className="login__found">
                <Icon name="shield" size={18} />
                <div>
                  <b>{ssoHint} uses single sign-on</b>
                  <span>
                    <button
                      type="button"
                      className="login__link"
                      onClick={() => {
                        setSsoInput(email);
                        goTo({ kind: "sso-found", domain: ssoHint });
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
              <input
                className="field__input"
                type="password"
                autoComplete="current-password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
            </label>
            {error ? (
              <p className="login__error" role="alert">
                {error}
              </p>
            ) : null}
            <Button
              type="submit"
              variant="primary"
              size="lg"
              className="login__submit"
              disabled={busy}
            >
              {busy ? "Signing in…" : "Sign in"}
            </Button>
            <div className="login__divider">
              <span>or</span>
            </div>
            <Button
              size="lg"
              icon={<Icon name="key" size={16} />}
              onClick={() => goTo({ kind: "sso" })}
            >
              Continue with SSO
            </Button>
          </form>
        ) : null}

        {step.kind === "sso" ? (
          <form className="login__form" onSubmit={(e) => void findSso(e)} noValidate>
            <label className="field">
              <span className="field__label">Work email or company domain</span>
              <input
                className="field__input"
                autoComplete="email"
                placeholder="you@company.com"
                value={ssoInput}
                onChange={(e) => setSsoInput(e.target.value)}
              />
            </label>
            {error ? (
              <p className="login__error" role="alert">
                {error}
              </p>
            ) : null}
            <Button
              type="submit"
              variant="primary"
              size="lg"
              className="login__submit"
              disabled={busy}
            >
              {busy ? "Looking up…" : "Find my organization"}
            </Button>
          </form>
        ) : null}

        {step.kind === "sso-found" ? (
          <div className="login__form">
            <output className="login__found">
              <Icon name="shield" size={18} />
              <div>
                <b>{step.domain}</b>
                <span>You'll continue on your company's sign-in page.</span>
              </div>
            </output>
            <Button variant="primary" size="lg" className="login__submit">
              Continue to {step.domain}
            </Button>
          </div>
        ) : null}

        {step.kind === "password" ? null : (
          <button type="button" className="login__back" onClick={() => goTo({ kind: "password" })}>
            <Icon name="chevron-left" size={14} />
            Sign in with email instead
          </button>
        )}
      </div>
      <p className="login__foot">Protected by your workspace's security settings.</p>
    </div>
  );
}
