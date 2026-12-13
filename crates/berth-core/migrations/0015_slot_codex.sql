-- A slot's model and effort for Codex conversations (ADR 0038), apart from
-- `model` and `effort`: Codex's models and efforts are its own. NULL is
-- Codex's default.
ALTER TABLE slots ADD COLUMN codex_model TEXT;
ALTER TABLE slots ADD COLUMN codex_effort TEXT;
