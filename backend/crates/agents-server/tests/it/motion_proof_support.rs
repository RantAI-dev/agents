//! Shared fixture helpers for the confirmed Motion frame still proof test.

use std::error::Error;
use std::path::Path;

use serde_json::{Value, json};

pub(crate) fn proof_scene() -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 360, "background": "#102030", "seed": 7,
        "assets": [{
            "id": "pack", "fileId": "00000000-0000-4000-8000-000000000001",
            "hash": format!("sha256:{}", "a".repeat(64)),
            "mime": "image/png", "bytes": 20480, "width": 2, "height": 2
        }],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 360,
            "layers": [{
                "id": "dot", "type": "shape", "name": "Dot", "z": 1,
                "inFrame": 0, "outFrameExclusive": 360,
                "box": [100, 100, 120, 120], "shape": "ellipse", "fill": "#ff8a00",
                "keys": {
                    "translateX": [
                        {"frame": 0, "value": 0.0, "ease": "linear"},
                        {"frame": 359, "value": 1200.0, "ease": "linear"}
                    ]
                }
            }]
        }]
    })
}

pub(crate) fn proof_script() -> String {
    r#"#!/bin/sh
set -eu
IN="$MOTION_RENDER_IN"
OUT="$MOTION_RENDER_OUT"
DIR="$MOTION_PROOF_TEST_DIR"
FRAME=$(sed -n 's/.*"frame":\([0-9]*\).*/\1/p' "$IN/job.json")
[ -n "$FRAME" ] || { echo invalid_request >&2; exit 1; }
EXPECTED="frame-$FRAME.png"
printf '%s\n' "$FRAME" >> "$DIR/frames.log"
if [ -f "$DIR/block" ]; then
  printf '%s\n' "$FRAME" >> "$DIR/started.log"
  while [ ! -f "$DIR/release" ]; do sleep 0.01; done
fi
if [ -f "$DIR/slow" ]; then
  while ! (set -C; : > "$DIR/lock") 2>/dev/null; do sleep 0.005; done
  active=$(cat "$DIR/active" 2>/dev/null || echo 0)
  active=$((active + 1))
  printf '%s\n' "$active" > "$DIR/active"
  max=$(cat "$DIR/max" 2>/dev/null || echo 0)
  if [ "$active" -gt "$max" ]; then printf '%s\n' "$active" > "$DIR/max"; fi
  rm -f "$DIR/lock"
  sleep 0.2
  while ! (set -C; : > "$DIR/lock") 2>/dev/null; do sleep 0.005; done
  active=$(cat "$DIR/active")
  active=$((active - 1))
  printf '%s\n' "$active" > "$DIR/active"
  rm -f "$DIR/lock"
fi
if [ -f "$DIR/corrupt" ]; then
  printf 'not a png' > "$OUT/$EXPECTED"
elif [ -f "$DIR/wrong_index" ]; then
  cp "$DIR/golden/sola-f000.png" "$OUT/frame-0.png"
  if [ -f "$DIR/wrong_index_extra" ]; then cp "$DIR/golden/sola-f000.png" "$OUT/$EXPECTED"; fi
else
  padded=$(printf '%03d' "$FRAME")
  cp "$DIR/golden/sola-f$padded.png" "$OUT/$EXPECTED"
fi
printf '%s\n' "$FRAME" >> "$DIR/finished.log"
"#
    .to_owned()
}

pub(crate) fn proof_golden(name: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../agents-motion/tests/golden")
        .join(name);
    Ok(std::fs::read(path)?)
}
