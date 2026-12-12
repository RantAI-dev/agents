// Loading saved routing tests with their runs, and wording for what the server refuses.
import {
  ApiRequestError,
  type RantaiApi,
  type RoutingExample,
  type RoutingTestCase,
  type RoutingTestRun,
} from "@rantai/api-client";
import { failureOf } from "../../lib/resource";
import { allPages } from "../agents/agentsApi";

export interface RoutingSuite {
  cases: RoutingTestCase[];
  /** Newest first, without per-test results. */
  runs: RoutingTestRun[];
  /** What this workspace added to teach Auto, oldest first. */
  examples: RoutingExample[];
}

export async function loadSuite(api: RantaiApi): Promise<RoutingSuite> {
  const [cases, runs, examples] = await Promise.all([
    allPages((cursor) => api.listRoutingTests(cursor)),
    api.listRoutingRuns(),
    api.listRoutingExamples(),
  ]);
  return { cases, runs: runs.data, examples: examples.data };
}

/** Why a request was refused. `numbered` points at the line of a pasted list. */
export function testFailure(err: unknown, numbered = false): string {
  if (err instanceof ApiRequestError) {
    if (err.code === "rate_limited") return "Two tries are already running. Wait a moment.";
    if (err.code === "routing_run_active") return "These tests are already running.";
    const field = err.fieldErrors[0];
    if (field) {
      const line = /^\/messages\/(\d+)$/.exec(field.field);
      const text = field.message;
      return numbered && line ? `Message ${Number(line[1]) + 1}: ${text}` : text;
    }
  }
  return failureOf(err).message;
}
