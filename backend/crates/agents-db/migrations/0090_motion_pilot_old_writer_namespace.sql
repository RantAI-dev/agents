-- Motion pilot re-audit N12 follow-up: the legacy 5-argument client and 6-argument worker
-- overloads still take pre-0079 millisecond bucket indices. Route them to their own old-writer
-- namespace instead of the exact 0079 `current` edge set, and never touch frozen pre-0087 rows.
--
-- Runtime roles can only call their own fixed-namespace wrappers; the namespace-taking helper is
-- owner-only so no caller can forge `current` or `legacy`.

ALTER TABLE public.motion_pilot_histograms
  DROP CONSTRAINT IF EXISTS motion_pilot_histograms_bucket_namespace_check;
ALTER TABLE public.motion_pilot_histograms
  ADD CONSTRAINT motion_pilot_histograms_bucket_namespace_check
    CHECK (bucket_namespace IN ('legacy', 'legacy_writer', 'current'));

COMMENT ON COLUMN public.motion_pilot_histograms.bucket_namespace IS
  'legacy: frozen pre-0087 rows; legacy_writer: post-upgrade old-edge writes; current: exact 0079 edges.';

CREATE OR REPLACE FUNCTION public.motion_pilot_record_batch_into(
  p_namespace TEXT,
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
BEGIN
  IF p_namespace NOT IN ('current', 'legacy_writer') THEN
    RAISE EXCEPTION 'motion pilot namespace is not allowed';
  END IF;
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
      (day, metric, dimension, bucket_namespace, bucket_counts, error_count,
       over_budget_count, slow_frame_count, updated_at)
    VALUES
      (p_day, p_metrics[v_i], p_dimensions[v_i], p_namespace,
       array_fill(0::bigint, ARRAY[24]), 0, 0, 0, now())
    ON CONFLICT (day, metric, dimension, bucket_namespace) DO NOTHING;

    -- One atomic UPDATE per row serializes concurrent writers and preserves every increment.
    UPDATE public.motion_pilot_histograms
    SET bucket_counts[p_buckets[v_i] + 1] =
          coalesce(bucket_counts[p_buckets[v_i] + 1], 0) + coalesce(p_deltas[v_i], 0),
        error_count = error_count + coalesce(p_errors[v_i], 0),
        over_budget_count = over_budget_count + coalesce(p_over_budget[v_i], 0),
        slow_frame_count = slow_frame_count + coalesce(p_slow_frames[v_i], 0),
        updated_at = now()
    WHERE day = p_day
      AND metric = p_metrics[v_i]
      AND dimension = p_dimensions[v_i]
      AND bucket_namespace = p_namespace;
  END LOOP;
END;
$$;

REVOKE ALL ON FUNCTION public.motion_pilot_record_batch_into(
  TEXT, DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[], BIGINT[], TEXT
) FROM PUBLIC, rantai_app, rantai_maintenance;
GRANT EXECUTE ON FUNCTION public.motion_pilot_record_batch_into(
  TEXT, DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[], BIGINT[], TEXT
) TO rantai_migrator;

CREATE OR REPLACE FUNCTION public.motion_pilot_record_batch(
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
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT public.motion_pilot_record_batch_into(
    'current',
    p_day,
    p_metrics,
    p_dimensions,
    p_buckets,
    p_deltas,
    p_errors,
    p_over_budget,
    p_slow_frames,
    p_source
  );
$$;

REVOKE ALL ON FUNCTION public.motion_pilot_record_batch(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[], BIGINT[], TEXT
) FROM PUBLIC, rantai_app, rantai_maintenance;

-- Current-edge 7-argument client and 8-argument worker overloads keep their existing bodies
-- (which call the current-only 9-argument wrapper); reassert their role-only grants.
REVOKE ALL ON FUNCTION public.record_motion_pilot_client_samples(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[]
) FROM PUBLIC, rantai_maintenance;
GRANT EXECUTE ON FUNCTION public.record_motion_pilot_client_samples(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[]
) TO rantai_app;

REVOKE ALL ON FUNCTION public.record_motion_pilot_worker_histograms(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[], BIGINT[]
) FROM PUBLIC, rantai_app;
GRANT EXECUTE ON FUNCTION public.record_motion_pilot_worker_histograms(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[], BIGINT[]
) TO rantai_maintenance;

-- Legacy 5-argument client overload: old-edge indices stay in the isolated old-writer namespace.
CREATE OR REPLACE FUNCTION public.record_motion_pilot_client_samples(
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
  SELECT public.motion_pilot_record_batch_into(
    'legacy_writer',
    p_day,
    p_metrics,
    p_dimensions,
    p_buckets,
    p_deltas,
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)]),
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)]),
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)]),
    'client'
  );
$$;

REVOKE ALL ON FUNCTION public.record_motion_pilot_client_samples(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[]
) FROM PUBLIC, rantai_maintenance;
GRANT EXECUTE ON FUNCTION public.record_motion_pilot_client_samples(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[]
) TO rantai_app;

-- Legacy 6-argument worker overload: errors stay isolated with its old-edge bucket counts.
CREATE OR REPLACE FUNCTION public.record_motion_pilot_worker_histograms(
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
  SELECT public.motion_pilot_record_batch_into(
    'legacy_writer',
    p_day,
    p_metrics,
    p_dimensions,
    p_buckets,
    p_deltas,
    p_errors,
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)]),
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)]),
    'worker'
  );
$$;

REVOKE ALL ON FUNCTION public.record_motion_pilot_worker_histograms(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[]
) FROM PUBLIC, rantai_app;
GRANT EXECUTE ON FUNCTION public.record_motion_pilot_worker_histograms(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[]
) TO rantai_maintenance;

REVOKE ALL ON FUNCTION public.read_motion_pilot_histograms(DATE, DATE)
  FROM PUBLIC, rantai_maintenance;
GRANT EXECUTE ON FUNCTION public.read_motion_pilot_histograms(DATE, DATE) TO rantai_app;
