import { beforeEach, describe, expect, test } from "bun:test";
import { mockApi } from "../../lib/testing";
import { canvasDownloads } from "./canvasDownloads";
import {
  clearRenderCache,
  invalidateRenderCacheForAssetRevocation,
  invalidateRenderCacheForSignOut,
  invalidateRenderCacheForTenantSwitch,
  loadExportableHtml,
  loadRenderedPage,
  peekRenderedHtml,
  renderCacheKey,
  setRenderCacheBindings,
  setRenderCacheScope,
} from "./prismRuntime";

const PID = "0193b5c2-0000-7000-8000-0000000000a1";

describe("browser render cache identity and invalidation", () => {
  beforeEach(() => {
    clearRenderCache();
    setRenderCacheScope({
      tenantId: "tenant-a",
      catalogRevision: "cat-1",
      rendererRevision: "r-1",
    });
  });

  test("key covers tenant, version, sorted binding digests, catalog and renderer revisions", () => {
    const base = {
      tenantId: "tenant-a",
      prismId: PID,
      version: 1,
      bindingDigests: ["b", "a"],
      catalogRevision: "cat-1",
      rendererRevision: "r-1",
    };
    const key = renderCacheKey(base);
    expect(renderCacheKey({ ...base, bindingDigests: ["a", "b"] })).toBe(key);
    expect(renderCacheKey({ ...base, tenantId: "tenant-b" })).not.toBe(key);
    expect(renderCacheKey({ ...base, version: 2 })).not.toBe(key);
    expect(renderCacheKey({ ...base, bindingDigests: ["a"] })).not.toBe(key);
    expect(renderCacheKey({ ...base, catalogRevision: "cat-2" })).not.toBe(key);
    expect(renderCacheKey({ ...base, rendererRevision: "r-2" })).not.toBe(key);
  });

  test("hits within scope and invalidates on revocation, catalog change, tenant switch and sign-out", async () => {
    let calls = 0;
    const { api } = mockApi(() => {
      calls += 1;
      return new Response(`<h1>page ${calls}</h1>`, {
        headers: { "Content-Type": "text/html", "x-prism-build-status": "ok" },
      });
    });
    setRenderCacheBindings(PID, 1, ["sha-b", "sha-a"]);
    const first = await loadRenderedPage(api, PID, 1);
    expect(first.html).toBe("<h1>page 1</h1>");
    expect(calls).toBe(1);
    expect(peekRenderedHtml(PID, 1)).toBe("<h1>page 1</h1>");
    await loadRenderedPage(api, PID, 1, { bindingDigests: ["sha-a", "sha-b"] });
    expect(calls).toBe(1);

    // Different binding digests miss.
    await loadRenderedPage(api, PID, 1, { bindingDigests: ["sha-c"] });
    expect(calls).toBe(2);

    // Catalog/renderer revision changes miss.
    setRenderCacheScope({
      tenantId: "tenant-a",
      catalogRevision: "cat-2",
      rendererRevision: "r-1",
    });
    await loadRenderedPage(api, PID, 1, { bindingDigests: ["sha-c"] });
    expect(calls).toBe(3);
    setRenderCacheScope({
      tenantId: "tenant-a",
      catalogRevision: "cat-2",
      rendererRevision: "r-2",
    });
    await loadRenderedPage(api, PID, 1, { bindingDigests: ["sha-c"] });
    expect(calls).toBe(4);

    // Asset revocation and sign-out clear cached pages.
    invalidateRenderCacheForAssetRevocation();
    expect(peekRenderedHtml(PID, 1, { bindingDigests: ["sha-c"] })).toBeNull();
    await loadRenderedPage(api, PID, 1, { bindingDigests: ["sha-c"] });
    expect(calls).toBe(5);
    invalidateRenderCacheForSignOut();
    expect(peekRenderedHtml(PID, 1, { bindingDigests: ["sha-c"] })).toBeNull();

    // A tenant switch never reuses the previous tenant's page.
    setRenderCacheScope({
      tenantId: "tenant-a",
      catalogRevision: "cat-2",
      rendererRevision: "r-2",
    });
    await loadRenderedPage(api, PID, 1, { bindingDigests: ["sha-c"] });
    expect(calls).toBe(6);
    invalidateRenderCacheForTenantSwitch("tenant-b");
    expect(peekRenderedHtml(PID, 1, { bindingDigests: ["sha-c"] })).toBeNull();
    await loadRenderedPage(api, PID, 1, { bindingDigests: ["sha-c"] });
    expect(calls).toBe(7);
  });

  test("standalone download always asks the server even when a preview page is cached", async () => {
    let calls = 0;
    const { api } = mockApi(() => {
      calls += 1;
      return new Response(`<html>${calls}</html>`, {
        headers: { "Content-Type": "text/html", "x-prism-build-status": "ok" },
      });
    });
    await loadRenderedPage(api, PID, 1);
    expect(calls).toBe(1);
    const exported = await loadExportableHtml(api, PID, 1);
    expect(exported).toBe("<html>2</html>");
    expect(calls).toBe(2);
    const failed = mockApi(
      () =>
        new Response("diagnostic", {
          headers: { "Content-Type": "text/html", "x-prism-build-status": "failed" },
        }),
    ).api;
    await expect(loadExportableHtml(failed, PID, 1)).rejects.toThrow("did not build");
  });
});

describe("download actions separate source from standalone download", () => {
  test("source is clearly labelled and standalone is a distinct server-built download", () => {
    const { api } = mockApi(() => new Response("", { status: 500 }));
    const items = canvasDownloads({
      api,
      prismId: PID,
      title: "Launch",
      kind: "html",
      version: 1,
      body: '<img src="asset:a1">',
      graphic: "",
      svg: null,
      ext: "html",
      notify: () => undefined,
    });
    const source = items.find((item) => item.id === "source");
    const standalone = items.find((item) => item.id === "html");
    expect(source?.label).toBe("Source");
    expect(source?.hint).toContain("local handles");
    expect(standalone?.label).toBe("Standalone download");
    expect(standalone?.hint).toBe(".html");
  });
});
