import { afterEach, describe, expect, test } from "bun:test";
import { ApiRequestError, errorFromEnvelope } from "@rantai/api-client";
import {
  ALL_ON,
  isPausedRefusal,
  loadMotionSwitches,
  motionSwitches,
  pausedBy,
  resetMotionSwitches,
  switchesFromMe,
} from "./switches";

const refusal = (status: number, code: string) =>
  errorFromEnvelope(status, { error: { code, message: "No.", requestId: "r" } });

afterEach(() => resetMotionSwitches());

describe("motion switches", () => {
  test("a missing motion object or field means on; only an explicit false turns one off", () => {
    expect(switchesFromMe({ userId: "u" })).toEqual(ALL_ON);
    expect(switchesFromMe(null)).toEqual(ALL_ON);
    expect(switchesFromMe({ motion: null })).toEqual(ALL_ON);
    expect(switchesFromMe({ motion: { export: false, review: "no" } })).toEqual({
      ...ALL_ON,
      export: false,
    });
    expect(
      switchesFromMe({
        motion: { authoring: false, review: false, proposals: false, export: false },
      }),
    ).toEqual({ authoring: false, review: false, proposals: false, export: false });
  });

  test("a 403 or 409 whose code mentions disabled or paused is a pause; nothing else is", () => {
    expect(isPausedRefusal(refusal(403, "motion_review_disabled"))).toBe(true);
    expect(isPausedRefusal(refusal(409, "motion_export_paused"))).toBe(true);
    expect(isPausedRefusal(refusal(403, "MOTION_PROPOSALS_PAUSED"))).toBe(true);
    // Controls: the same words on another status, and a plain denial, are not pauses.
    expect(isPausedRefusal(refusal(400, "motion_review_disabled"))).toBe(false);
    expect(isPausedRefusal(refusal(503, "motion_export_paused"))).toBe(false);
    expect(isPausedRefusal(refusal(403, "forbidden"))).toBe(false);
    expect(isPausedRefusal(refusal(409, "prism_conflict"))).toBe(false);
    expect(isPausedRefusal(new Error("paused"))).toBe(false);
    expect(
      isPausedRefusal(new ApiRequestError({ status: 403, code: "unknown", message: "x" })),
    ).toBe(false);
  });

  test("a refusal turns its one switch off for every reader", () => {
    expect(pausedBy(refusal(403, "forbidden"), "export")).toBe(false);
    expect(motionSwitches()).toEqual(ALL_ON);
    expect(pausedBy(refusal(409, "motion_export_paused"), "export")).toBe(true);
    expect(motionSwitches()).toEqual({ ...ALL_ON, export: false });
  });

  test("loads /v1/me once per client; a signed-out guest keeps everything on", async () => {
    let calls = 0;
    const api = {
      getMe: async () => {
        calls += 1;
        return { motion: { proposals: false } } as never;
      },
    };
    await Promise.all([loadMotionSwitches(api), loadMotionSwitches(api)]);
    expect(calls).toBe(1);
    expect(motionSwitches()).toEqual({ ...ALL_ON, proposals: false });

    resetMotionSwitches();
    await loadMotionSwitches({
      getMe: () => Promise.reject(refusal(401, "unauthenticated")),
    });
    expect(motionSwitches()).toEqual(ALL_ON);
  });
});
