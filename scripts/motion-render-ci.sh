#!/usr/bin/env bash
# The render CI job (spec docs/specs/prism-motion.md §13): build the hardened render image, pin it
# by digest, and run `agents-eval --suite motion-render` against it: M12 (12 s Sola, silent
# delivery1080 and proof720 with an audio bed), the M11 negatives and E07 (network reachable and
# writable /in fail closed with exit 3; the hardened run renders Sola). Exits non-zero on any
# failed check.
#
# The digest comes from a push to a throwaway local registry, so the child runs as
# `<registry>/agents-motion-render@sha256:…`, the only form the worker accepts.
#
# Options: MOTION_RENDER_REGISTRY_PORT (default 5055)
#          MOTION_RENDER_BUILDX_CACHE=gha  reuse layers through the GitHub Actions cache
#          MOTION_RENDER_CPUS / MOTION_RENDER_MEMORY_MIB  container limits (default 4 / 6144)
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
for tool in docker cargo jq; do
  command -v "$tool" >/dev/null || { echo "motion-render-ci: $tool is required" >&2; exit 2; }
done

port="${MOTION_RENDER_REGISTRY_PORT:-5055}"
registry_image="mirror.gcr.io/library/registry:3@sha256:41d26afe8fcc6a4207477775043700b6a3af939268b9d5b44b8af9bd6aeef2c0"
registry_name="motion-render-ci-registry-$$"
fingerprint="$(sed -n 's/^pub const ENGINE_FINGERPRINT: &str = "\(.*\)";$/\1/p' backend/crates/agents-motion/src/lib.rs)"
[ -n "$fingerprint" ] || { echo "motion-render-ci: ENGINE_FINGERPRINT not found" >&2; exit 2; }
tools="$(mktemp -d)"
cleanup() {
  docker rm -f "$registry_name" >/dev/null 2>&1 || true
  rm -rf "$tools"
}
trap cleanup EXIT

cache_args=()
if [ "${MOTION_RENDER_BUILDX_CACHE:-}" = gha ]; then
  cache_args=(--cache-from type=gha,scope=motion-render --cache-to type=gha,mode=max,scope=motion-render)
fi

echo "motion-render-ci: building the render image ($fingerprint)"
build_start=$SECONDS
docker buildx build -f infra/motion/Dockerfile.render \
  --build-arg "ENGINE_FINGERPRINT=$fingerprint" \
  "${cache_args[@]}" --load -t agents-motion-render:ci backend
build_s=$((SECONDS - build_start))

docker run -d --rm --name "$registry_name" -p "127.0.0.1:$port:5000" "$registry_image" >/dev/null
for _ in $(seq 1 50); do
  curl -fsS "http://127.0.0.1:$port/v2/" >/dev/null 2>&1 && break
  sleep 0.2
done
repo="127.0.0.1:$port/agents-motion-render"
docker tag agents-motion-render:ci "$repo:ci"
digest="$(docker push "$repo:ci" | grep -oE 'sha256:[0-9a-f]{64}' | tail -n 1)"
[ -n "$digest" ] || { echo "motion-render-ci: push reported no digest" >&2; exit 1; }
image="$repo@$digest"
docker pull -q "$image" >/dev/null

# The suite verifies outputs with the image's own ffmpeg; it is static, so it runs on the host.
container="$(docker create "$image")"
docker cp -q "$container:/usr/local/bin/ffmpeg" "$tools/ffmpeg"
docker cp -q "$container:/usr/local/bin/ffprobe" "$tools/ffprobe"
docker rm "$container" >/dev/null
ffmpeg_version="$("$tools/ffmpeg" -hide_banner -version | head -n 1)"

echo "motion-render-ci: building agents-eval"
(cd backend && cargo build --locked -p agents-eval)
eval_bin="${CARGO_TARGET_DIR:-$PWD/backend/target}/debug/agents-eval"

image_map="$(jq -cn --arg fp "$fingerprint" --arg img "$image" '{($fp):$img}')"
neg_tmp="$tools/fail-closed"
mkdir -p "$neg_tmp"
echo "motion-render-ci: checking fail-closed supervisor configuration"
if MOTION_RENDER_IMAGES='{}' MOTION_RENDER_FFMPEG="$tools/ffmpeg" MOTION_RENDER_FFPROBE="$tools/ffprobe" \
  TMPDIR="$neg_tmp" "$eval_bin" --suite motion-render >/dev/null 2>&1; then
  echo "motion-render-ci: missing-image configuration was accepted" >&2
  exit 1
fi
if MOTION_RENDER_IMAGES="$image_map" RANTAI_SANDBOX_DOCKER_BIN="$tools/no-such-docker" \
  MOTION_RENDER_FFMPEG="$tools/ffmpeg" MOTION_RENDER_FFPROBE="$tools/ffprobe" TMPDIR="$neg_tmp" \
  "$eval_bin" --suite motion-render >/dev/null 2>&1; then
  echo "motion-render-ci: unavailable runtime was accepted" >&2
  exit 1
fi
echo "motion-render-ci: fail-closed checks ok"

echo "motion-render-ci: running the motion-render suite against $image"
summary="$tools/summary.json"
suite_start=$SECONDS
status=0
MOTION_RENDER_IMAGE="$image" MOTION_RENDER_IMAGES="$image_map" \
  MOTION_RENDER_FFMPEG="$tools/ffmpeg" MOTION_RENDER_FFPROBE="$tools/ffprobe" \
  "$eval_bin" --suite motion-render > "$summary" || status=$?
suite_s=$((SECONDS - suite_start))

echo "image:        $image"
echo "image id:     $(docker image inspect --format '{{.Id}}' "$image")"
echo "fingerprint:  $fingerprint"
echo "ffmpeg:       $ffmpeg_version"
echo "build:        ${build_s}s   suite: ${suite_s}s"
jq -r '
  def kib: if . == null then "n/a" else "\(. / 1048576 * 100 | round / 100) GiB (\(.) KiB)" end;
  "passed: \(.passed)  failed: \(.failed)",
  if .failed > 0 then "error: \(.details.error)" else
    (.details.report as $r | $r.suite as $s |
      "M12 delivery1080 silent: \($r.frameCount) frames \($r.width)x\($r.height) verified=\($r.verified) minPsnr=\($r.minPsnr) first/last=\($s.firstFramePsnr)/\($s.lastFramePsnr) dB",
      "  child wall \($s.childWallMs) ms (render \($r.timingsMs.render), verify \($r.timingsMs.verify)), child peak RSS \($r.peakRssKiB | kib)",
      "M12 proof720 audio bed: \($s.audioReport.frameCount) frames verified=\($s.audioReport.verified) minPsnr=\($s.audioReport.minPsnr) offset=\($s.audioOffsetSamples) samples, child wall \($s.audioChildWallMs) ms",
      "isolation self-test exit (hardened runs): \($s.isolationSelfTestExit), \($s.audioIsolationSelfTestExit)",
      "E07: \($s.isolationChecks | if type == "array" then map("\(.name)=exit \(.exitCode) \(.code)") | join(", ") else tostring end)",
      "M11 negatives: \($s.negativeChecks | map("\(.name)=\(.actualCode)") | join(", "))",
      "supervisor checks: \($s.supervisorChecks | map("\(.name)=\(.actualCode)") | join(", "))")
  end' "$summary"
if [ "$status" -ne 0 ]; then
  echo "motion-render-ci: FAIL (agents-eval exit $status)" >&2
  exit "$status"
fi
echo "motion-render-ci: PASS"
