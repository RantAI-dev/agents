import { describe, expect, test } from "bun:test";
import { ThemeProvider } from "@rantai/ui";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { LoginPage } from "./LoginPage";
import { authErrorMessage } from "./SocialButtons";

describe("pixelated login page", () => {
  test("renders split pixelated showcase, password form, and enterprise SSO entry", () => {
    const { api } = mockApi(() => json({}));
    const html = renderToStaticMarkup(
      <ThemeProvider storage={null}>
        <LoginPage api={api} initialSocialProviders={[]} onNavigate={() => undefined} />
      </ThemeProvider>,
    );
    expect(html).toContain("Sign in to RantAI Agents");
    expect(html).toContain("RANTAI.AGENTS // WORKSPACE");
    expect(html).toContain("Continue with company SSO");
    expect(html).not.toContain("Continue with Google");
  });

  test("renders Cloud Google, Apple, and GitHub buttons when advertised", () => {
    const { api } = mockApi(() => json({}));
    const html = renderToStaticMarkup(
      <ThemeProvider storage={null}>
        <LoginPage
          api={api}
          initialSocialProviders={[
            { id: "google", label: "Google", startPath: "/v1/auth/oauth/google/start" },
            { id: "apple", label: "Apple", startPath: "/v1/auth/oauth/apple/start" },
            { id: "github", label: "GitHub", startPath: "/v1/auth/oauth/github/start" },
          ]}
          onNavigate={() => undefined}
        />
      </ThemeProvider>,
    );
    expect(html).toContain("Continue with Google");
    expect(html).toContain("Continue with Apple");
    expect(html).toContain("Continue with GitHub");
    expect(html).toContain("or continue with email");
  });

  test("maps fixed auth_error query codes to calm user-facing messages", () => {
    expect(authErrorMessage("link_required")).toContain("already exists");
    expect(authErrorMessage("email_unverified")).toContain("verified email");
    expect(authErrorMessage("unknown_code")).toBe("Could not complete sign-in. Please try again.");
    expect(authErrorMessage(null)).toBeNull();
  });
});
