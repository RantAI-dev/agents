-- Motion audit remediation: frozen per-version file grants and exact pilot budget counters.
--
-- 1. `prism_motion_version_files` freezes which actor authorized each scene asset of an immutable
--    version. Artifact rendering, still delivery and later copies revalidate the live file for
--    that actor instead of trusting only the tenant.
-- 2. Pilot histograms gain exact budget-threshold edges, explicit over-budget and slow-frame
--    counters, and each SECURITY DEFINER writer accepts only its own metric/dimension pairs.

CREATE TABLE IF NOT EXISTS prism_motion_version_files (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  asset_id TEXT NOT NULL,
  file_id UUID NOT NULL,
  source_kind TEXT NOT NULL CHECK (source_kind IN ('chat_attachment', 'project_file')),
  authorized_user_id UUID NOT NULL REFERENCES users(id),
  sha256 TEXT NOT NULL,
  mime TEXT NOT NULL,
  byte_size BIGINT NOT NULL CHECK (byte_size >= 0),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, prism_id, version, asset_id),
  CONSTRAINT fk_prism_motion_version_files_version
    FOREIGN KEY (tenant_id, prism_id, version)
    REFERENCES prism_versions (tenant_id, prism_id, version) ON DELETE CASCADE
);

ALTER TABLE prism_motion_version_files ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_version_files FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_version_files_isolation ON prism_motion_version_files;
CREATE POLICY prism_motion_version_files_isolation ON prism_motion_version_files
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_version_files_maintenance ON prism_motion_version_files;
CREATE POLICY prism_motion_version_files_maintenance ON prism_motion_version_files
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_version_files_definer ON prism_motion_version_files;
CREATE POLICY prism_motion_version_files_definer ON prism_motion_version_files
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_version_files TO rantai_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_version_files TO rantai_maintenance;

-- File authorization reads for background Motion work under tenant-scoped RLS.
GRANT SELECT (tenant_id, id, user_id, kind, is_incognito, expires_at,
              filename, mime_type, byte_size, sha256)
  ON TABLE chat_attachments TO rantai_maintenance;
GRANT SELECT ON TABLE projects, tenant_memberships, org_units, org_unit_closure,
  org_unit_members, role_assignments, org_roles TO rantai_maintenance;
GRANT SELECT (tenant_id, id, project_id, filename, content_type, size_bytes, object_key,
              uploaded_by_user_id, source_kind, status)
  ON TABLE project_files TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- Pilot instrumentation: explicit counters and exact budget edges.
-- ---------------------------------------------------------------------------

ALTER TABLE motion_pilot_histograms
  ADD COLUMN IF NOT EXISTS over_budget_count BIGINT NOT NULL DEFAULT 0
    CHECK (over_budget_count >= 0),
  ADD COLUMN IF NOT EXISTS slow_frame_count BIGINT NOT NULL DEFAULT 0
    CHECK (slow_frame_count >= 0);

DROP FUNCTION IF EXISTS motion_pilot_record_batch(DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[]);
DROP FUNCTION IF EXISTS record_motion_pilot_client_samples(DATE, TEXT[], TEXT[], INTEGER[], BIGINT[]);
DROP FUNCTION IF EXISTS record_motion_pilot_client_samples(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[]);
DROP FUNCTION IF EXISTS record_motion_pilot_worker_histograms(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[]);
DROP FUNCTION IF EXISTS record_motion_pilot_worker_histograms(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[], BIGINT[]);
DROP FUNCTION IF EXISTS read_motion_pilot_histograms(DATE, DATE);

CREATE OR REPLACE FUNCTION motion_pilot_record_batch(
  p_day DATE,
  p_metrics TEXT[],
  p_dimensions TEXT[],
  p_buckets INTEGER[],
  p_deltas BIGINT[],
  p_errors BIGINT[],
  p_over_budget BIGINT[],
  p_slow_frames BIGINT[],
  p_source TEXT
) RETURNS VOID
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_count INTEGER := coalesce(array_length(p_metrics, 1), 0);
  v_i INTEGER;
  v_counts BIGINT[];
  v_over BIGINT;
  v_slow BIGINT;
BEGIN
  IF v_count <> coalesce(array_length(p_dimensions, 1), 0)
     OR v_count <> coalesce(array_length(p_buckets, 1), 0)
     OR v_count <> coalesce(array_length(p_deltas, 1), 0)
     OR v_count <> coalesce(array_length(p_errors, 1), 0)
     OR v_count <> coalesce(array_length(p_over_budget, 1), 0)
     OR v_count <> coalesce(array_length(p_slow_frames, 1), 0) THEN
    RAISE EXCEPTION 'motion pilot batch arrays must have matching lengths';
  END IF;
  IF p_source NOT IN ('client', 'worker') THEN
    RAISE EXCEPTION 'motion pilot source is not allowed';
  END IF;
  FOR v_i IN 1..v_count LOOP
    IF p_metrics[v_i] IS NULL OR p_dimensions[v_i] IS NULL THEN
      RAISE EXCEPTION 'motion pilot metric and dimension are required';
    END IF;
    IF p_source = 'client' THEN
      IF NOT (p_metrics[v_i] IN (
          'first_preview', 'warm_seek', 'live_frame', 'pin_visible',
          'comment_ack', 'compare_toggle')
        AND p_dimensions[v_i] IN ('desktop', 'phone')) THEN
        RAISE EXCEPTION 'motion pilot client metric/dimension pair is not allowed';
      END IF;
    ELSE
      IF NOT (p_metrics[v_i] IN (
          'export_queue_ms', 'export_render_ms', 'export_peak_rss_bytes')
        AND p_dimensions[v_i] IN ('proof720', 'delivery1080')) THEN
        RAISE EXCEPTION 'motion pilot worker metric/dimension pair is not allowed';
      END IF;
    END IF;
    IF p_buckets[v_i] IS NULL OR p_buckets[v_i] < 0 OR p_buckets[v_i] >= 24 THEN
      RAISE EXCEPTION 'motion pilot bucket out of range';
    END IF;
    IF coalesce(p_deltas[v_i], 0) < 0
       OR coalesce(p_errors[v_i], 0) < 0
       OR coalesce(p_over_budget[v_i], 0) < 0
       OR coalesce(p_slow_frames[v_i], 0) < 0 THEN
      RAISE EXCEPTION 'motion pilot counters must be non-negative';
    END IF;
    IF coalesce(p_slow_frames[v_i], 0) > 0 AND p_metrics[v_i] <> 'live_frame' THEN
      RAISE EXCEPTION 'motion pilot slow-frame counter is only allowed for live_frame';
    END IF;
    IF coalesce(p_deltas[v_i], 0) = 0
       AND coalesce(p_errors[v_i], 0) = 0
       AND coalesce(p_over_budget[v_i], 0) = 0
       AND coalesce(p_slow_frames[v_i], 0) = 0 THEN
      CONTINUE;
    END IF;
    INSERT INTO public.motion_pilot_histograms
      (day, metric, dimension, bucket_counts, error_count, over_budget_count,
       slow_frame_count, updated_at)
    VALUES
      (p_day, p_metrics[v_i], p_dimensions[v_i], array_fill(0::bigint, ARRAY[24]),
       0, 0, 0, now())
    ON CONFLICT (day, metric, dimension) DO UPDATE SET updated_at = now()
    RETURNING bucket_counts, over_budget_count, slow_frame_count
      INTO v_counts, v_over, v_slow;

    v_counts[p_buckets[v_i] + 1] := v_counts[p_buckets[v_i] + 1]
      + coalesce(p_deltas[v_i], 0);
    v_over := v_over + coalesce(p_over_budget[v_i], 0);
    v_slow := v_slow + coalesce(p_slow_frames[v_i], 0);
    UPDATE public.motion_pilot_histograms
    SET bucket_counts = v_counts,
        error_count = error_count + coalesce(p_errors[v_i], 0),
        over_budget_count = v_over,
        slow_frame_count = v_slow,
        updated_at = now()
    WHERE day = p_day AND metric = p_metrics[v_i] AND dimension = p_dimensions[v_i];
  END LOOP;
END;
$$;

REVOKE ALL ON FUNCTION motion_pilot_record_batch(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[], BIGINT[], TEXT
) FROM PUBLIC;

CREATE OR REPLACE FUNCTION record_motion_pilot_client_samples(
  p_day DATE,
  p_metrics TEXT[],
  p_dimensions TEXT[],
  p_buckets INTEGER[],
  p_deltas BIGINT[],
  p_over_budget BIGINT[],
  p_slow_frames BIGINT[]
) RETURNS VOID
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT public.motion_pilot_record_batch(
    p_day,
    p_metrics,
    p_dimensions,
    p_buckets,
    p_deltas,
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)]),
    p_over_budget,
    p_slow_frames,
    'client'
  );
$$;

REVOKE ALL ON FUNCTION record_motion_pilot_client_samples(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[]
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION record_motion_pilot_client_samples(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[]
) TO rantai_app;

-- Legacy five-argument entry point remains callable but cannot bypass the pair restriction.
CREATE OR REPLACE FUNCTION record_motion_pilot_client_samples(
  p_day DATE,
  p_metrics TEXT[],
  p_dimensions TEXT[],
  p_buckets INTEGER[],
  p_deltas BIGINT[]
) RETURNS VOID
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT public.record_motion_pilot_client_samples(
    p_day,
    p_metrics,
    p_dimensions,
    p_buckets,
    p_deltas,
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)]),
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)])
  );
$$;

REVOKE ALL ON FUNCTION record_motion_pilot_client_samples(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[]
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION record_motion_pilot_client_samples(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[]
) TO rantai_app;

CREATE OR REPLACE FUNCTION record_motion_pilot_worker_histograms(
  p_day DATE,
  p_metrics TEXT[],
  p_dimensions TEXT[],
  p_buckets INTEGER[],
  p_deltas BIGINT[],
  p_errors BIGINT[],
  p_over_budget BIGINT[],
  p_slow_frames BIGINT[]
) RETURNS VOID
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT public.motion_pilot_record_batch(
    p_day,
    p_metrics,
    p_dimensions,
    p_buckets,
    p_deltas,
    p_errors,
    p_over_budget,
    p_slow_frames,
    'worker'
  );
$$;

REVOKE ALL ON FUNCTION record_motion_pilot_worker_histograms(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[], BIGINT[]
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION record_motion_pilot_worker_histograms(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[], BIGINT[]
) TO rantai_maintenance;

CREATE OR REPLACE FUNCTION record_motion_pilot_worker_histograms(
  p_day DATE,
  p_metrics TEXT[],
  p_dimensions TEXT[],
  p_buckets INTEGER[],
  p_deltas BIGINT[],
  p_errors BIGINT[]
) RETURNS VOID
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT public.record_motion_pilot_worker_histograms(
    p_day,
    p_metrics,
    p_dimensions,
    p_buckets,
    p_deltas,
    p_errors,
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)]),
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)])
  );
$$;

REVOKE ALL ON FUNCTION record_motion_pilot_worker_histograms(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[]
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION record_motion_pilot_worker_histograms(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[]
) TO rantai_maintenance;

CREATE OR REPLACE FUNCTION read_motion_pilot_histograms(p_from DATE, p_to DATE)
RETURNS TABLE(
  day DATE,
  metric TEXT,
  dimension TEXT,
  bucket_counts BIGINT[],
  error_count BIGINT,
  over_budget_count BIGINT,
  slow_frame_count BIGINT
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT h.day, h.metric, h.dimension, h.bucket_counts, h.error_count,
         h.over_budget_count, h.slow_frame_count
  FROM public.motion_pilot_histograms h
  WHERE h.day BETWEEN p_from AND p_to
  ORDER BY h.day, h.metric, h.dimension;
$$;

REVOKE ALL ON FUNCTION read_motion_pilot_histograms(DATE, DATE) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION read_motion_pilot_histograms(DATE, DATE) TO rantai_app;
