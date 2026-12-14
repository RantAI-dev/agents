-- The model that wrote each Prism version, recorded beside its body so a later chat edit of
-- that version can reuse the same model. Nullable on purpose: versions a person wrote in
-- Studio (and rows written before this migration) keep NULL and stay on the turn's default.

ALTER TABLE prism_versions
  ADD COLUMN IF NOT EXISTS model TEXT;
