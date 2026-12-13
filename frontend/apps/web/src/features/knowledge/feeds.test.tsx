import { describe, expect, test } from "bun:test";
import type { KbConnectorDto, KbSyncRunDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { FeedRow } from "./KbCorpusPanel";

const FEED: KbConnectorDto = {
  id: "c1",
  kbId: "k1",
  kind: "webhook_feed",
  name: "Policy wiki",
  status: "idle",
  lastSyncAt: null,
  createdAt: "2026-12-13T08:00:00.000Z",
  updatedAt: "2026-12-13T08:00:00.000Z",
};

const noop = () => undefined;
const row = (over: Partial<KbConnectorDto>, runs?: KbSyncRunDto[], canEdit = true) =>
  renderToStaticMarkup(
    <FeedRow
      connector={{ ...FEED, ...over }}
      runs={runs}
      canEdit={canEdit}
      busy={false}
      onLatest={noop}
      onRemove={noop}
    />,
  );

describe("knowledge feeds", () => {
  test("a feed shows where to push and never offers to fetch", () => {
    const html = row({});
    expect(html).toContain("POST /v1/kb/k1/connectors/c1/sync");
    expect(html).toContain("Nothing received yet");
    expect(html).toContain("Remove");
    expect(html).not.toContain("Sync now");
    expect(row({}, undefined, false)).not.toContain("Remove");
  });

  test("an old crawler source does not claim it was synced", () => {
    const html = row({
      kind: "url_crawl",
      sourceHost: "docs.example.com",
      lastSyncAt: "2026-12-01T08:00:00.000Z",
    });
    expect(html).toContain("docs.example.com");
    expect(html).toContain("This source was never fetched.");
    expect(html).not.toContain("Last synced");
  });

  test("a partial run says what failed", () => {
    const run: KbSyncRunDto = {
      id: "r1",
      connectorId: "c1",
      kbId: "k1",
      status: "partial",
      itemsTotal: 3,
      itemsIndexed: 1,
      itemsDeduped: 1,
      itemsFailed: 1,
      errorSummary: "item 2: index failed",
      startedAt: "2026-12-13T08:00:00.000Z",
    };
    const html = row({ status: "error" }, [run]);
    expect(html).toContain("1 indexed, 1 already there, 1 failed.");
    expect(html).toContain("item 2: index failed");
    expect(html).toContain("Last sync failed");
  });
});
