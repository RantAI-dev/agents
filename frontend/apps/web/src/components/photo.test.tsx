import { describe, expect, test } from "bun:test";
import { PixelAgentTile } from "@rantai/ui";
import { renderToStaticMarkup } from "react-dom/server";
import { base64Of, centreSquare } from "../lib/photo";
import { json, mockApi } from "../lib/testing";
import { PhotoField } from "./PhotoField";
import { UserAvatar } from "./UserAvatar";

const noop = () => undefined;

describe("photos", () => {
  test("crops the centre square of wide and tall images", () => {
    expect(centreSquare(400, 100)).toEqual({ x: 150, y: 0, side: 100 });
    expect(centreSquare(100, 300)).toEqual({ x: 0, y: 100, side: 100 });
  });

  test("uploads base64 without the data prefix, to the caller or to one agent", async () => {
    const { api, seen } = mockApi(() => json({}));
    await api.setMyAvatar(base64Of("data:image/webp;base64,AAAA"));
    await api.setAgentAvatar("a1", "BBBB");
    await api.removeAgentAvatar("a1");
    expect(seen.map((r) => [r.method, r.path, r.body ?? null])).toEqual([
      ["PUT", "/v1/me/avatar", { dataBase64: "AAAA" }],
      ["PUT", "/v1/agents/a1/avatar", { dataBase64: "BBBB" }],
      ["DELETE", "/v1/agents/a1/avatar", null],
    ]);
  });

  test("a photo replaces the initial and the glyph; without one they stay", () => {
    const person = (src: string | null) =>
      renderToStaticMarkup(<UserAvatar name="Ana" src={src} className="user-av" />);
    expect(person("/v1/avatars/p1")).toContain('src="/v1/avatars/p1"');
    expect(person(null)).toContain(">A<");
    expect(renderToStaticMarkup(<PixelAgentTile src="/v1/avatars/p1" />)).toContain("<img");
    expect(renderToStaticMarkup(<PixelAgentTile src={null} />)).toContain("<svg");
  });

  test("Remove is offered only when there is a photo", () => {
    const field = (hasPhoto: boolean) =>
      renderToStaticMarkup(
        <PhotoField subject="Legal" avatar={null} hasPhoto={hasPhoto} onPick={noop} onRemove={noop}>
          text
        </PhotoField>,
      );
    expect(field(false)).toContain("Upload photo");
    expect(field(false)).not.toContain("Remove");
    expect(field(true)).toContain("Change photo");
    expect(field(true)).toContain('aria-label="Remove photo for Legal"');
  });
});
