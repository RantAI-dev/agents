-- P1 image-generation catalog, append-only placeholder rates, workspace enable/default/fallback
-- settings and per-workspace caps. The catalog itself is server-owned global data; every tenant
-- setting is FORCE RLS isolated.

CREATE TABLE IF NOT EXISTS image_models (
  key TEXT PRIMARY KEY,
  revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
  display_name TEXT NOT NULL,
  strength_note TEXT NOT NULL,
  provider_family TEXT NOT NULL CHECK (provider_family IN ('tokenhub', 'openrouter')),
  adapter TEXT NOT NULL CHECK (adapter IN (
    'tokenhub_seedream', 'tokenhub_hunyuan', 'tokenhub_kling', 'openrouter_chat_completions'
  )),
  capabilities_json JSONB NOT NULL,
  price_basis TEXT NOT NULL CHECK (price_basis IN ('per_image_size_tier', 'per_output_token')),
  allows_user_references BOOLEAN NOT NULL DEFAULT false,
  is_enabled BOOLEAN NOT NULL DEFAULT true,
  release_state TEXT NOT NULL DEFAULT 'pilot' CHECK (release_state IN ('pilot', 'general')),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO image_models
  (key, revision, display_name, strength_note, provider_family, adapter, capabilities_json,
   price_basis, allows_user_references, is_enabled, release_state)
VALUES
  (
    'tokenhub/seedream-image-v5.5', 1, 'Seedream Image 5.5',
    'Default for quality. Hero images and illustrations.', 'tokenhub', 'tokenhub_seedream',
    '{"supportsTextToImage":true,"supportsReferenceInput":true,"maxReferences":1,"supportsTransparentBackground":false,"aspectRatios":["1:1","4:3","3:4","16:9","9:16","21:9"],"sizeTiers":["1K","2K","4K"],"supportsSeed":true,"supportsNegativePrompt":true,"maxPromptLength":4000}'::jsonb,
    'per_image_size_tier', true, true, 'pilot'
  ),
  (
    'tokenhub/seedream-image-v5.0-flash', 1, 'Seedream Image 5.0 Flash',
    'Fast and cheap drafts. Transparent background.', 'tokenhub', 'tokenhub_seedream',
    '{"supportsTextToImage":true,"supportsReferenceInput":false,"maxReferences":0,"supportsTransparentBackground":true,"aspectRatios":["1:1","4:3","3:4","16:9","9:16","21:9"],"sizeTiers":["1K","2K"],"supportsSeed":true,"supportsNegativePrompt":true,"maxPromptLength":4000}'::jsonb,
    'per_image_size_tier', false, true, 'pilot'
  ),
  (
    'tokenhub/hy-image-v3.5', 1, 'Hunyuan Image 3.5',
    'Strong with Chinese and Indonesian text prompts.', 'tokenhub', 'tokenhub_hunyuan',
    '{"supportsTextToImage":true,"supportsReferenceInput":false,"maxReferences":0,"supportsTransparentBackground":false,"aspectRatios":["1:1","4:3","3:4","16:9","9:16"],"sizeTiers":["1K","2K"],"supportsSeed":true,"supportsNegativePrompt":true,"maxPromptLength":2000}'::jsonb,
    'per_image_size_tier', false, true, 'pilot'
  ),
  (
    'tokenhub/kling-image-v4', 1, 'Kling Image v4',
    'Photographic style. Asynchronous task polling.', 'tokenhub', 'tokenhub_kling',
    '{"supportsTextToImage":true,"supportsReferenceInput":false,"maxReferences":0,"supportsTransparentBackground":false,"aspectRatios":["16:9","9:16","1:1"],"sizeTiers":["1K","2K"],"supportsSeed":true,"supportsNegativePrompt":true,"maxPromptLength":2500}'::jsonb,
    'per_image_size_tier', false, true, 'pilot'
  ),
  (
    'tokenhub/hidream-image-o1-1.5-edit', 1, 'HiDream O1 1.5 Edit',
    'Editing an uploaded image the user chose as a reference.', 'tokenhub', 'tokenhub_hunyuan',
    '{"supportsTextToImage":true,"supportsReferenceInput":true,"maxReferences":1,"supportsTransparentBackground":false,"aspectRatios":["1:1","4:3","3:4","16:9","9:16"],"sizeTiers":["1K","2K"],"supportsSeed":true,"supportsNegativePrompt":true,"maxPromptLength":2000}'::jsonb,
    'per_image_size_tier', true, true, 'pilot'
  ),
  (
    'openrouter/google/gemini-3.1-flash-image', 1, 'Gemini 3.1 Flash Image',
    'Edits and multi-image references at low cost.', 'openrouter', 'openrouter_chat_completions',
    '{"supportsTextToImage":true,"supportsReferenceInput":true,"maxReferences":4,"supportsTransparentBackground":true,"aspectRatios":["1:1","4:3","3:4","16:9","9:16","21:9"],"sizeTiers":["1K","2K"],"supportsSeed":true,"supportsNegativePrompt":false,"maxPromptLength":4000}'::jsonb,
    'per_output_token', true, true, 'pilot'
  ),
  (
    'openrouter/openai/gpt-5.4-image-2', 1, 'GPT 5.4 Image 2',
    'Layouts that need legible text inside the image.', 'openrouter', 'openrouter_chat_completions',
    '{"supportsTextToImage":true,"supportsReferenceInput":true,"maxReferences":3,"supportsTransparentBackground":true,"aspectRatios":["1:1","4:3","3:4","16:9","9:16"],"sizeTiers":["1K","2K"],"supportsSeed":false,"supportsNegativePrompt":false,"maxPromptLength":4000}'::jsonb,
    'per_output_token', true, true, 'pilot'
  )
ON CONFLICT (key) DO NOTHING;

GRANT SELECT ON TABLE image_models TO rantai_app, rantai_maintenance;

-- Append-only rate rows, mirroring model_pricing_rates. Every seeded row is a placeholder; the
-- owner replaces them by appending a revision after a priced test.
CREATE TABLE IF NOT EXISTS image_model_rates (
  id UUID PRIMARY KEY,
  model_key TEXT NOT NULL REFERENCES image_models(key),
  revision BIGINT NOT NULL CHECK (revision > 0),
  price_basis TEXT NOT NULL CHECK (price_basis IN ('per_image_size_tier', 'per_output_token')),
  per_image_credits_json JSONB,
  per_output_token_micro_credits BIGINT CHECK (
    per_output_token_micro_credits IS NULL OR per_output_token_micro_credits >= 0
  ),
  worst_case_output_tokens BIGINT CHECK (
    worst_case_output_tokens IS NULL OR worst_case_output_tokens >= 0
  ),
  is_placeholder BOOLEAN NOT NULL DEFAULT true,
  note TEXT NOT NULL DEFAULT 'PLACEHOLDER rate: set the real rate after a priced test.',
  effective_from TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (model_key, revision),
  CHECK (
    (price_basis = 'per_image_size_tier' AND per_image_credits_json IS NOT NULL)
    OR (price_basis = 'per_output_token'
        AND per_output_token_micro_credits IS NOT NULL
        AND worst_case_output_tokens IS NOT NULL)
  )
);

DROP TRIGGER IF EXISTS trg_image_model_rates_immutable ON image_model_rates;
CREATE TRIGGER trg_image_model_rates_immutable
  BEFORE UPDATE OR DELETE ON image_model_rates
  FOR EACH ROW EXECUTE FUNCTION forbid_append_only_mutation();

INSERT INTO image_model_rates
  (id, model_key, revision, price_basis, per_image_credits_json,
   per_output_token_micro_credits, worst_case_output_tokens, is_placeholder, note)
VALUES
  ('01900000-0000-7000-8000-000000009401', 'tokenhub/seedream-image-v5.5', 1,
   'per_image_size_tier', '{"1K":20,"2K":30,"4K":50}'::jsonb, NULL, NULL, true,
   'PLACEHOLDER rate: set the real rate after a priced test.'),
  ('01900000-0000-7000-8000-000000009402', 'tokenhub/seedream-image-v5.0-flash', 1,
   'per_image_size_tier', '{"1K":8,"2K":12}'::jsonb, NULL, NULL, true,
   'PLACEHOLDER rate: set the real rate after a priced test.'),
  ('01900000-0000-7000-8000-000000009403', 'tokenhub/hy-image-v3.5', 1,
   'per_image_size_tier', '{"1K":10,"2K":18}'::jsonb, NULL, NULL, true,
   'PLACEHOLDER rate: set the real rate after a priced test.'),
  ('01900000-0000-7000-8000-000000009404', 'tokenhub/kling-image-v4', 1,
   'per_image_size_tier', '{"1K":15,"2K":25}'::jsonb, NULL, NULL, true,
   'PLACEHOLDER rate: set the real rate after a priced test.'),
  ('01900000-0000-7000-8000-000000009405', 'tokenhub/hidream-image-o1-1.5-edit', 1,
   'per_image_size_tier', '{"1K":12,"2K":20}'::jsonb, NULL, NULL, true,
   'PLACEHOLDER rate: set the real rate after a priced test.'),
  ('01900000-0000-7000-8000-000000009406', 'openrouter/google/gemini-3.1-flash-image', 1,
   'per_output_token', NULL, 1500, 4096, true,
   'PLACEHOLDER rate: set the real rate after a priced test.'),
  ('01900000-0000-7000-8000-000000009407', 'openrouter/openai/gpt-5.4-image-2', 1,
   'per_output_token', NULL, 2500, 4096, true,
   'PLACEHOLDER rate: set the real rate after a priced test.')
ON CONFLICT (model_key, revision) DO NOTHING;

GRANT SELECT ON TABLE image_model_rates TO rantai_app, rantai_maintenance;

CREATE TABLE IF NOT EXISTS image_model_workspace_settings (
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  model_key TEXT NOT NULL REFERENCES image_models(key),
  is_enabled BOOLEAN NOT NULL DEFAULT false,
  is_default BOOLEAN NOT NULL DEFAULT false,
  fallback_order INTEGER,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, model_key)
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_image_model_workspace_settings_default
  ON image_model_workspace_settings (tenant_id) WHERE is_default;

CREATE INDEX IF NOT EXISTS idx_image_model_workspace_settings_tenant_enabled
  ON image_model_workspace_settings (tenant_id, fallback_order, model_key)
  WHERE is_enabled;

ALTER TABLE image_model_workspace_settings ENABLE ROW LEVEL SECURITY;
ALTER TABLE image_model_workspace_settings FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS image_model_workspace_settings_isolation
  ON image_model_workspace_settings;
CREATE POLICY image_model_workspace_settings_isolation
  ON image_model_workspace_settings
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS image_model_workspace_settings_maintenance
  ON image_model_workspace_settings;
CREATE POLICY image_model_workspace_settings_maintenance
  ON image_model_workspace_settings
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS image_model_workspace_settings_definer
  ON image_model_workspace_settings;
CREATE POLICY image_model_workspace_settings_definer
  ON image_model_workspace_settings
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE image_model_workspace_settings
  TO rantai_app;
GRANT SELECT ON TABLE image_model_workspace_settings TO rantai_maintenance;

CREATE TABLE IF NOT EXISTS image_generation_workspace_settings (
  tenant_id UUID PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
  per_job_credit_cap BIGINT CHECK (per_job_credit_cap IS NULL OR per_job_credit_cap >= 0),
  monthly_credit_cap BIGINT CHECK (monthly_credit_cap IS NULL OR monthly_credit_cap >= 0),
  default_settings_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  fallback_order_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE image_generation_workspace_settings ENABLE ROW LEVEL SECURITY;
ALTER TABLE image_generation_workspace_settings FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS image_generation_workspace_settings_isolation
  ON image_generation_workspace_settings;
CREATE POLICY image_generation_workspace_settings_isolation
  ON image_generation_workspace_settings
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS image_generation_workspace_settings_maintenance
  ON image_generation_workspace_settings;
CREATE POLICY image_generation_workspace_settings_maintenance
  ON image_generation_workspace_settings
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS image_generation_workspace_settings_definer
  ON image_generation_workspace_settings;
CREATE POLICY image_generation_workspace_settings_definer
  ON image_generation_workspace_settings
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE image_generation_workspace_settings
  TO rantai_app;
GRANT SELECT ON TABLE image_generation_workspace_settings TO rantai_maintenance;
