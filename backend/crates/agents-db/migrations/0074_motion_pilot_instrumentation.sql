-- Content-free Motion pilot aggregates (§9): fixed histogram buckets per UTC day, metric and
-- device-or-profile, plus an error count. No tenant, user or content column exists.
-- Runtime roles reach the table only through narrow SECURITY DEFINER functions; direct table
-- access is revoked and the migration role owns the definer path.

CREATE TABLE IF NOT EXISTS motion_pilot_histograms (
  day DATE NOT NULL,
  metric TEXT NOT NULL CHECK (metric IN (
    'first_preview', 'warm_seek', 'live_frame', 'pin_visible', 'comment_ack',
    'compare_toggle', 'export_queue_ms', 'export_render_ms', 'export_peak_rss_bytes'
  )),
  dimension TEXT NOT NULL CHECK (dimension IN ('desktop', 'phone', 'proof720', 'delivery1080')),
  bucket_counts BIGINT[] NOT NULL DEFAULT array_fill(0::bigint, ARRAY[24]),
  error_count BIGINT NOT NULL DEFAULT 0 CHECK (error_count >= 0),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (day, metric, dimension),
  CONSTRAINT ck_motion_pilot_histograms_buckets
    CHECK (cardinality(bucket_counts) = 24)
);

CREATE INDEX IF NOT EXISTS idx_motion_pilot_histograms_day
  ON motion_pilot_histograms (day, metric, dimension);

ALTER TABLE motion_pilot_histograms ENABLE ROW LEVEL SECURITY;
ALTER TABLE motion_pilot_histograms FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS motion_pilot_histograms_definer ON motion_pilot_histograms;
CREATE POLICY motion_pilot_histograms_definer ON motion_pilot_histograms
  FOR ALL TO rantai_migrator
  USING (true)
  WITH CHECK (true);

REVOKE ALL ON TABLE motion_pilot_histograms FROM PUBLIC, rantai_app, rantai_maintenance;

CREATE OR REPLACE FUNCTION motion_pilot_record_batch(
  p_day DATE,
  p_metrics TEXT[],
  p_dimensions TEXT[],
  p_buckets INTEGER[],
  p_deltas BIGINT[],
  p_errors BIGINT[]
) RETURNS VOID
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_count INTEGER := coalesce(array_length(p_metrics, 1), 0);
  v_i INTEGER;
  v_counts BIGINT[];
BEGIN
  IF v_count <> coalesce(array_length(p_dimensions, 1), 0)
     OR v_count <> coalesce(array_length(p_buckets, 1), 0)
     OR v_count <> coalesce(array_length(p_deltas, 1), 0)
     OR v_count <> coalesce(array_length(p_errors, 1), 0) THEN
    RAISE EXCEPTION 'motion pilot batch arrays must have matching lengths';
  END IF;
  FOR v_i IN 1..v_count LOOP
    IF p_buckets[v_i] IS NULL OR p_buckets[v_i] < 0 OR p_buckets[v_i] >= 24 THEN
      RAISE EXCEPTION 'motion pilot bucket out of range';
    END IF;
    IF coalesce(p_deltas[v_i], 0) <= 0 THEN
      CONTINUE;
    END IF;
    INSERT INTO public.motion_pilot_histograms
      (day, metric, dimension, bucket_counts, error_count, updated_at)
    VALUES
      (p_day, p_metrics[v_i], p_dimensions[v_i], array_fill(0::bigint, ARRAY[24]), 0, now())
    ON CONFLICT (day, metric, dimension) DO UPDATE SET updated_at = now()
    RETURNING bucket_counts INTO v_counts;

    v_counts[p_buckets[v_i] + 1] := v_counts[p_buckets[v_i] + 1] + p_deltas[v_i];
    UPDATE public.motion_pilot_histograms
    SET bucket_counts = v_counts,
        error_count = error_count + coalesce(p_errors[v_i], 0),
        updated_at = now()
    WHERE day = p_day AND metric = p_metrics[v_i] AND dimension = p_dimensions[v_i];
  END LOOP;
END;
$$;

REVOKE ALL ON FUNCTION motion_pilot_record_batch(DATE, TEXT[], TEXT[], INTEGER[], BIGINT[], BIGINT[])
  FROM PUBLIC;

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
  SELECT public.motion_pilot_record_batch(
    p_day,
    p_metrics,
    p_dimensions,
    p_buckets,
    p_deltas,
    array_fill(0::bigint, ARRAY[coalesce(array_length(p_metrics, 1), 0)])
  );
$$;

REVOKE ALL ON FUNCTION record_motion_pilot_client_samples(DATE, TEXT[], TEXT[], INTEGER[], BIGINT[])
  FROM PUBLIC;
GRANT EXECUTE ON FUNCTION record_motion_pilot_client_samples(DATE, TEXT[], TEXT[], INTEGER[], BIGINT[])
  TO rantai_app;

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
  SELECT public.motion_pilot_record_batch(
    p_day,
    p_metrics,
    p_dimensions,
    p_buckets,
    p_deltas,
    p_errors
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
  error_count BIGINT
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT h.day, h.metric, h.dimension, h.bucket_counts, h.error_count
  FROM public.motion_pilot_histograms h
  WHERE h.day BETWEEN p_from AND p_to
  ORDER BY h.day, h.metric, h.dimension;
$$;

REVOKE ALL ON FUNCTION read_motion_pilot_histograms(DATE, DATE) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION read_motion_pilot_histograms(DATE, DATE) TO rantai_app;
