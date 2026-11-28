import { Button, Icon } from "@rantai/ui";
import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { BrandMark } from "../workspace/BrandMark";
import { isLikelyEmail, ssoDomainFrom } from "./sso";

type Step = { kind: "password" } | { kind: "sso" } | { kind: "sso-found"; domain: string };

export function LoginPage() {
  const navigate = useNavigate();
  const [step, setStep] = useState<Step>({ kind: "password" });
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [ssoInput, setSsoInput] = useState("");
  const [error, setError] = useState<string | null>(null);

  const signIn = (event: FormEvent) => {
    event.preventDefault();
    if (!isLikelyEmail(email) || password.length === 0) {
      setError("Enter your email and password.");
      return;
    }
    setError(null);
    void navigate({ to: "/" });
  };

  const findSso = (event: FormEvent) => {
    event.preventDefault();
    const result = ssoDomainFrom(ssoInput);
    if (result.kind === "invalid") {
      setError(result.message);
      return;
    }
    setError(null);
    setStep({ kind: "sso-found", domain: result.domain });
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
          <form className="login__form" onSubmit={signIn} noValidate>
            <label className="field">
              <span className="field__label">Email</span>
              <input
                className="field__input"
                type="email"
                autoComplete="email"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
              />
            </label>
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
            <Button type="submit" variant="primary" size="lg" className="login__submit">
              Sign in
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
          <form className="login__form" onSubmit={findSso} noValidate>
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
            <Button type="submit" variant="primary" size="lg" className="login__submit">
              Find my organization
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
