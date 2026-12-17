//! N08: the production Docker boundary streams a private size-limited `/out` tmpfs through a
//! bounded allowlisted transfer. These tests exercise the supervisor side without Docker by
//! emulating the container boundary and framing protocol.

use super::*;

const BOUND_CHILD: &str = "MOTION_N08_BOUND_CHILD";

fn fake_docker_script() -> &'static str {
    r#"#!/bin/sh
set -eu
DIR="$MOTION_OUTPUT_BOUND_DIR"
printf '%s\n' "$*" >> "$DIR/docker.log"
signal_brk=1
# shellcheck disable=SC2064
trap 'true' INT TERM
if [ "$1" != "run" ]; then exit 0; fi
shift
name=""
in_dir=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --name) name="$2"; shift 2 ;;
    -v)
      case "$2" in
        *:/in:ro) in_dir="${2%:/in:ro}" ;;
      esac
      shift 2
      ;;
    -e) shift 2 ;;
    --rm|--read-only|--cap-drop=ALL|--security-opt=no-new-privileges) shift ;;
    --network=*|--user=*|--tmpfs=*|--ulimit|--memory=*|--cpus=*|--pids-limit=*) shift ;;
    *) shift ;;
  esac
done
fake_out="$DIR/fake-out-$name"
mkdir -p "$fake_out"
if [ -f "$DIR/burst" ]; then
  printf '%s\n' "$$" > "$DIR/burst_pid"
  printf '%s\n' 'motion-output-v1 {"entries":[{"name":"film.mp4","size":1610612736,"kind":"file"},{"name":"report.json","size":1073741824,"kind":"file"}]}' 
  exec sleep 5
fi
MOTION_RENDER_IN="$in_dir" MOTION_RENDER_OUT="$fake_out" \
  "$DIR/stub-render.sh"
PROFILE=$(sed -n 's/.*"profile":"\([^"]*\)".*/\1/p' "$in_dir/job.json")
entries=""
bytes=""
add_file() {
  rel="$1"; path="$2"
  size=$(wc -c < "$path" | tr -d ' ')
  [ -n "$entries" ] && entries="$entries,"
  entries="$entries{\"name\":\"$rel\",\"size\":$size,\"kind\":\"file\"}"
  bytes="$bytes $path"
}
add_dir() {
  rel="$1"
  [ -n "$entries" ] && entries="$entries,"
  entries="$entries{\"name\":\"$rel\",\"size\":0,\"kind\":\"dir\"}"
}
if [ "$PROFILE" = "prepare" ]; then
  add_file "poster.png" "$fake_out/poster.png"
  if [ -d "$fake_out/stills" ]; then
    add_dir "stills"
    for path in "$fake_out"/stills/*; do
      [ -f "$path" ] || continue
      base=$(basename "$path")
      add_file "stills/$base" "$path"
    done
  fi
else
  for rel in film.mp4 report.json; do
    [ -f "$fake_out/$rel" ] && add_file "$rel" "$fake_out/$rel"
  done
fi
printf 'motion-output-v1 {"entries":[%s]}\n' "$entries"
for path in $bytes; do cat "$path"; done
exit 0
"#
}

fn write_fake_docker(dir: &Path) -> Result<PathBuf, BoxError> {
    let path = dir.join("fake-docker.sh");
    std::fs::write(&path, fake_docker_script())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(path)
}

#[tokio::test]
async fn aggregate_output_is_bounded_by_production_transfer_boundary() -> Result<(), BoxError> {
    if std::env::var(BOUND_CHILD).ok().as_deref() != Some("1") {
        if test_urls()?.is_none() {
            return Ok(());
        }
        let dir = std::env::temp_dir().join(format!(
            "motion-n08-bound-{}-{}",
            Uuid::now_v7().simple(),
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join("tmp");
        std::fs::create_dir_all(&tmp)?;
        let golden = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../agents-motion/tests/golden/sola-f000.png");
        std::fs::copy(golden, dir.join("poster.png"))?;
        build_stub(&dir)?;
        let fake = write_fake_docker(&dir)?;
        let image = format!("repo/render@sha256:{}", "a".repeat(64));
        let exe = std::env::current_exe()?;
        let output = tokio::process::Command::new(exe)
            .args([
                "aggregate_output_is_bounded_by_production_transfer_boundary",
                "--nocapture",
            ])
            .env(BOUND_CHILD, "1")
            .env(STUB_DIR, &dir)
            .env("MOTION_OUTPUT_BOUND_DIR", &dir)
            .env("MOTION_RENDER_IMAGE", &image)
            .env_remove("MOTION_RENDER_IMAGES")
            .env_remove("MOTION_RENDER_BIN")
            .env_remove("MOTION_RENDER_SKIP_SELFTEST")
            .env("RANTAI_SANDBOX_DOCKER_BIN", &fake)
            .env("MOTION_RENDER_TIMEOUT_MS", "5000")
            .env("TMPDIR", &tmp)
            .env("MOTION_ENCODER_FAKE", ENGINE_FINGERPRINT)
            .output()
            .await?;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "N08 boundary child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let stub_dir = PathBuf::from(std::env::var(STUB_DIR)?);
    let tmp = PathBuf::from(std::env::var("TMPDIR")?);
    let Some(fx) = Fx::new("n08-bound", stub_dir.clone()).await? else {
        return Ok(());
    };

    // Positive transfer: prepare and export both traverse the framed stdout protocol.
    let (prism_id, _, _) = fx.create_prism(90).await?;
    fx.reset_artifact_for_render(prism_id).await?;
    assert_eq!(
        render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, prism_id, 1).await,
        Ok(RenderOutcome::Rendered)
    );
    assert!(assert_no_render_roots(&tmp).is_ok());
    let log = std::fs::read_to_string(stub_dir.join("docker.log"))?;
    assert!(
        log.contains("--tmpfs=/out:rw,nosuid,nodev,size=2147483648,mode=0700,uid="),
        "production boundary must mount a bounded private /out tmpfs: {log}"
    );
    assert!(log.contains("MOTION_RENDER_STDOUT_TRANSFER=1"));
    assert!(log.contains("MOTION_REQUIRE_OUT_TMPFS=1"));
    assert!(
        !log.contains(":/out:"),
        "supervisor must not bind-mount /out read-write: {log}"
    );

    let (positive, manifest, build) = fx.create_prism(90).await?;
    let positive_job = fx
        .seed_export(
            positive, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    assert_eq!(
        process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?,
        Some(ExportOutcome::Succeeded)
    );
    assert_eq!(
        fx.export(positive_job).await?.map(|row| row.status),
        Some("succeeded".to_owned())
    );
    assert!(assert_no_render_roots(&tmp).is_ok());

    // Short burst of two individually legal files summing over 2 GiB, with no sleep before the
    // supervisor rejects the aggregate manifest; the child and container are torn down at once.
    std::fs::write(stub_dir.join("burst"), b"1")?;
    let (burst_prism, burst_manifest, burst_build) = fx.create_prism(90).await?;
    let burst_job = fx
        .seed_export(
            burst_prism,
            &burst_manifest,
            &burst_build,
            "proof720",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    let started = std::time::Instant::now();
    assert_eq!(
        process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?,
        Some(ExportOutcome::Failed)
    );
    assert!(
        started.elapsed() < Duration::from_millis(700),
        "burst was not rejected promptly: {:?}",
        started.elapsed()
    );
    let burst_row = fx
        .export(burst_job)
        .await?
        .ok_or("burst failure row missing")?;
    assert_eq!(burst_row.error_reason.as_deref(), Some("verify_failed"));
    let pid: u32 = std::fs::read_to_string(stub_dir.join("burst_pid"))?
        .trim()
        .parse()?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "over-quota child {pid} was not torn down"
    );
    let log = std::fs::read_to_string(stub_dir.join("docker.log"))?;
    assert!(
        log.lines().any(|line| line.starts_with("rm -f ")),
        "container cleanup missing after transfer rejection: {log}"
    );
    assert_no_render_roots(&tmp)?;
    std::fs::remove_file(stub_dir.join("burst"))?;
    Ok(())
}
