#!/usr/bin/env python3
"""Generate the revisioned built-in asset catalog manifest from the pinned Lucide set.

The repository does not add `lucide-react` as a dependency: the sandbox image pins
`lucide-react@0.475.0` and the catalog allowlist lives here. Pass an extracted
`lucide-react@0.475.0` package directory (for example from the npm tarball) to read the
reviewed icon node data and emit the committed manifest with SVG bytes, aliases, tags,
digests and the ISC redistribution record.

Usage:
  scripts/generate-asset-catalog.py /path/to/lucide-react-0.475.0 \
      backend/crates/agents-server/assets/asset-catalog.v1.json
"""

from __future__ import annotations

import hashlib
import json
import re
import sys
from pathlib import Path

SOURCE_REVISION = "lucide-react@0.475.0"
CATALOG_REVISION = "asset-catalog-v1"

# Reviewed Lucide keys shipped offline for Prism artifacts. This is the existing P0
# allowlist plus `calculator`, which the sandbox contract fixture already imports.
LUCIDE_KEYS: list[str] = [
    "activity",
    "airplay",
    "alarm-clock",
    "alert-circle",
    "alert-octagon",
    "alert-triangle",
    "align-center",
    "align-justify",
    "align-left",
    "align-right",
    "anchor",
    "aperture",
    "archive",
    "arrow-down",
    "arrow-left",
    "arrow-right",
    "arrow-up",
    "at-sign",
    "award",
    "bar-chart",
    "bar-chart-2",
    "bar-chart-3",
    "battery",
    "bell",
    "bell-ring",
    "book",
    "book-open",
    "bookmark",
    "box",
    "briefcase",
    "calculator",
    "calendar",
    "calendar-check",
    "calendar-clock",
    "camera",
    "check",
    "check-circle",
    "check-square",
    "chevron-down",
    "chevron-left",
    "chevron-right",
    "chevron-up",
    "chevrons-left",
    "chevrons-right",
    "circle",
    "clapperboard",
    "clipboard",
    "clipboard-check",
    "clipboard-list",
    "clock",
    "cloud",
    "cloud-download",
    "cloud-upload",
    "code",
    "code-2",
    "coffee",
    "columns",
    "command",
    "compass",
    "copy",
    "cpu",
    "credit-card",
    "crop",
    "database",
    "download",
    "edit",
    "edit-2",
    "edit-3",
    "eye",
    "eye-off",
    "file",
    "file-code",
    "file-image",
    "file-text",
    "film",
    "filter",
    "flag",
    "folder",
    "folder-open",
    "frame",
    "gauge",
    "gift",
    "git-branch",
    "globe",
    "grid",
    "hand",
    "hash",
    "headphones",
    "headset",
    "heart",
    "help-circle",
    "history",
    "home",
    "image",
    "inbox",
    "info",
    "key",
    "layers",
    "layout",
    "layout-dashboard",
    "layout-grid",
    "layout-list",
    "life-buoy",
    "link",
    "list",
    "lock",
    "log-in",
    "log-out",
    "mail",
    "map",
    "map-pin",
    "maximize",
    "menu",
    "message-circle",
    "message-square",
    "mic",
    "minus",
    "monitor",
    "moon",
    "more-horizontal",
    "more-vertical",
    "move",
    "music",
    "navigation",
    "package",
    "paperclip",
    "pause",
    "pen-tool",
    "percent",
    "phone",
    "pie-chart",
    "play",
    "plus",
    "power",
    "printer",
    "refresh-cw",
    "repeat",
    "rotate-cw",
    "rss",
    "save",
    "search",
    "send",
    "server",
    "settings",
    "share",
    "share-2",
    "shield",
    "shield-check",
    "shopping-bag",
    "shopping-cart",
    "sidebar",
    "sliders",
    "smartphone",
    "sparkles",
    "speaker",
    "square",
    "star",
    "sun",
    "table",
    "tablet",
    "tag",
    "target",
    "terminal",
    "thumbs-down",
    "thumbs-up",
    "trash",
    "trending-up",
    "triangle",
    "truck",
    "type",
    "umbrella",
    "unlock",
    "upload",
    "user",
    "user-check",
    "user-minus",
    "user-plus",
    "users",
    "video",
    "volume",
    "wallet",
    "wifi",
    "wrench",
    "x",
    "zap",
    "zoom-in",
    "zoom-out",
]

SEMANTIC_ALIASES: dict[str, list[str]] = {
    "search": ["find", "lookup", "knowledge search"],
    "users": ["team", "people", "hr team"],
    "user": ["person", "profile", "employee"],
    "headset": ["support", "it support", "help desk"],
    "headphones": ["audio", "support"],
    "monitor": ["dashboard", "display", "screen"],
    "layout-dashboard": ["dashboard", "overview", "HR dashboard"],
    "database": ["data", "storage", "IT"],
    "server": ["infrastructure", "IT"],
    "shield": ["security", "IT support", "protection"],
    "shield-check": ["security", "verified", "IT support"],
    "wrench": ["tool", "IT support", "settings"],
    "settings": ["configure", "preferences", "gear"],
    "life-buoy": ["help", "IT support"],
    "file-text": ["document", "policy"],
    "image": ["picture", "photo", "asset"],
    "clapperboard": ["video", "film", "motion"],
    "sparkles": ["magic", "generate", "illustration"],
}

SEMANTIC_TAGS: dict[str, list[str]] = {
    "users": ["hr", "team"],
    "headset": ["it", "support"],
    "life-buoy": ["it", "support"],
    "wrench": ["it", "support"],
    "search": ["knowledge"],
}

DEFAULT_ATTRIBUTES = {
    "xmlns": "http://www.w3.org/2000/svg",
    "width": "24",
    "height": "24",
    "viewBox": "0 0 24 24",
    "fill": "none",
    "stroke": "currentColor",
    "stroke-width": "2",
    "stroke-linecap": "round",
    "stroke-linejoin": "round",
}

REDISTRIBUTION_NOTICE = (
    "Lucide icons are distributed under the ISC License. "
    "Copyright (c) for portions of Lucide are held by Cole Bemis 2013-2022 as part of "
    "Feather (MIT). All other copyright (c) for Lucide are held by Lucide Contributors 2022."
)

REEXPORT_RE = re.compile(r"export\s*\{\s*default\s*\}\s*from\s*'(\./[^']+)'")
NODE_ENTRY_RE = re.compile(r'\[\s*"([a-zA-Z0-9:-]+)",\s*\{(.*?)\}\s*\]', re.S)
ATTR_RE = re.compile(r'([a-zA-Z0-9:-]+):\s*"([^"]*)"', re.S)
CONST_NAME_RE = re.compile(r'const\s+([A-Za-z0-9_]+)\s*=\s*createLucideIcon\(')


def pascal(key: str) -> str:
    return "".join(part[:1].upper() + part[1:] for part in key.split("-") if part)


def resolve_icon_file(icons_dir: Path, key: str) -> Path:
    path = icons_dir / f"{key}.js"
    seen = 0
    while path.exists() and seen < 8:
        text = path.read_text(encoding="utf-8")
        alias = REEXPORT_RE.search(text)
        if not alias:
            return path
        path = (path.parent / alias.group(1)).resolve()
        seen += 1
    raise SystemExit(f"icon source not found for {key}")


def xml_escape(value: str) -> str:
    return (
        value.replace("&", "&amp;")
        .replace('"', "&quot;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
    )


def render_svg(icon_file: Path) -> str:
    text = icon_file.read_text(encoding="utf-8")
    body = text.split("const __iconNode =", 1)
    if len(body) != 2:
        raise SystemExit(f"no __iconNode in {icon_file}")
    entries = body[1].split("];", 1)[0]
    elements: list[str] = []
    for tag, attrs_raw in NODE_ENTRY_RE.findall(entries):
        attrs = {
            name: value
            for name, value in ATTR_RE.findall(attrs_raw)
            if name != "key"
        }
        rendered_attrs = " ".join(
            f'{name}="{xml_escape(value)}"' for name, value in attrs.items()
        )
        elements.append(f"<{tag} {rendered_attrs}/>")
    if not elements:
        raise SystemExit(f"no icon nodes parsed in {icon_file}")
    attributes = " ".join(
        f'{name}="{xml_escape(value)}"' for name, value in DEFAULT_ATTRIBUTES.items()
    )
    return f"<svg {attributes}>{''.join(elements)}</svg>"


def label_from_key(key: str) -> str:
    return " ".join(part[:1].upper() + part[1:] for part in key.split("-") if part)


def entry_for(key: str, package_dir: Path) -> dict[str, object]:
    icon_path = package_dir / "dist" / "esm" / "icons"
    svg = render_svg(resolve_icon_file(icon_path, key))
    digest = "sha256:" + hashlib.sha256(svg.encode("utf-8")).hexdigest()
    aliases = [key]
    for alias in SEMANTIC_ALIASES.get(key, []):
        if alias not in aliases:
            aliases.append(alias)
    tags: list[str] = []
    for tag in SEMANTIC_TAGS.get(key, []):
        if tag not in tags:
            tags.append(tag)
    for part in key.split("-"):
        if part not in tags:
            tags.append(part)
    return {
        "key": f"icon:lucide/{key}",
        "iconName": pascal(key),
        "label": label_from_key(key),
        "family": "lucide",
        "aliases": aliases,
        "tags": tags,
        "renderers": ["html", "react", "markdown", "deck", "motion", "svg"],
        "colorOptions": ["currentColor", "brand", "custom"],
        "sizeOptions": ["16", "20", "24", "32", "48"],
        "sourceRevision": SOURCE_REVISION,
        "digest": digest,
        "mime": "image/svg+xml",
        "width": 24,
        "height": 24,
        "byteSize": len(svg.encode("utf-8")),
        "license": "ISC",
        "attribution": "Lucide Contributors",
        "svg": svg,
    }


def main() -> None:
    if len(sys.argv) != 3:
        raise SystemExit(
            "usage: generate-asset-catalog.py <lucide-react-0.475.0 dir> <output json>"
        )
    package_dir = Path(sys.argv[1])
    output = Path(sys.argv[2])
    entries = [entry_for(key, package_dir) for key in LUCIDE_KEYS]
    manifest = {
        "revision": CATALOG_REVISION,
        "sourceRevision": SOURCE_REVISION,
        "license": {
            "spdx": "ISC",
            "attribution": "Lucide Contributors",
            "notice": REDISTRIBUTION_NOTICE,
        },
        "entries": entries,
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(
        json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(f"wrote {len(entries)} entries to {output}")


if __name__ == "__main__":
    main()
