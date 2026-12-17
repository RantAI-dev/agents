-- Motion pilot re-audit N12: keep pre-existing histogram rows out of the exact 0079 edge set.
--
-- Migration 0079 added over-budget/slow counters and changed the latency bucket edges in place,
-- while its writer upserted into rows keyed only by (day, metric, dimension). Rows written before
-- 0087 therefore cannot be proven to use the current edges; they may also already mix old bucket
-- counts with new-edge increments and counters. Preserve every existing row unchanged in the
-- `legacy` namespace, never read it as current-edge data, and write/read new observations only in
-- the separate `current` namespace.

ALTER TABLE public.motion_pilot_histograms
  ADD COLUMN bucket_namespace TEXT NOT NULL DEFAULT 'legacy'
    CHECK (bucket_namespace IN ('legacy', 'current'));

COMMENT ON COLUMN public.motion_pilot_histograms.bucket_namespace IS
  'Existing rows are preserved as legacy; writers and reads use only current (exact 0079 edges).';

ALTER TABLE public.motion_pilot_histograms
  DROP CONSTRAINT motion_pilot_histograms_pkey;
ALTER TABLE public.motion_pilot_histograms
  ADD CONSTRAINT motion_pilot_histograms_pkey
  PRIMARY KEY (day, metric, dimension, bucket_namespace);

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
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_count INTEGER := coalesce(array_length(p_metrics, 1), 0);
  v_i INTEGER;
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
      (day, metric, dimension, bucket_namespace, bucket_counts, error_count,
       over_budget_count, slow_frame_count, updated_at)
    VALUES
      (p_day, p_metrics[v_i], p_dimensions[v_i], 'current',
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
      AND bucket_namespace = 'current';
  END LOOP;
END;
$$;

REVOKE ALL ON FUNCTION public.motion_pilot_record_batch(
  DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[], BIGINT[], BIGINT[], TEXT
) FROM PUBLIC;

CREATE OR REPLACE FUNCTION public.read_motion_pilot_histograms(p_from DATE, p_to DATE)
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
    AND h.bucket_namespace = 'current'
  ORDER BY h.day, h.metric, h.dimension;
$$;

REVOKE ALL ON FUNCTION public.read_motion_pilot_histograms(DATE, DATE) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.read_motion_pilot_histograms(DATE, DATE) TO rantai_app;
