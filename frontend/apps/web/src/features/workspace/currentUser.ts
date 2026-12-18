import { ApiRequestError, type MeProfileDto } from "@rantai/api-client";
import { useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { setRenderCacheScope } from "../prisms/prismRuntime";
import { type CurrentUser, PENDING_USER, userFromMe } from "./data";

const listeners = new Set<(user: CurrentUser) => void>();

/** Settings saved the profile; the sidebar shows it without a reload. */
export function announceProfile(me: MeProfileDto): void {
  const user = userFromMe(me);
  for (const listener of listeners) listener(user);
}

/** Only a 401 means "no session"; offline or 5xx keep the user on the page. */
export function isSignedOut(err: unknown): boolean {
  return err instanceof ApiRequestError && err.status === 401;
}

/**
 * The caller's `/v1/me` profile as the sidebar's account. A 401 calls `onSignedOut` (the shell
 * redirects to `/login`); any other failure leaves the pending placeholder in place.
 */
export function useCurrentUser(
  api: Pick<RantaiApi, "getMe">,
  onSignedOut: () => void,
): CurrentUser {
  const [user, setUser] = useState<CurrentUser>(PENDING_USER);
  const signedOut = useRef(onSignedOut);
  signedOut.current = onSignedOut;

  useEffect(() => {
    let active = true;
    api.getMe().then(
      (me) => {
        if (!active) return;
        setRenderCacheScope({ tenantId: me.tenantId });
        setUser(userFromMe(me));
      },
      (err: unknown) => {
        if (active && isSignedOut(err)) signedOut.current();
      },
    );
    return () => {
      active = false;
    };
  }, [api]);

  useEffect(() => {
    listeners.add(setUser);
    return () => {
      listeners.delete(setUser);
    };
  }, []);

  return user;
}
