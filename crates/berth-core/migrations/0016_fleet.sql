-- Fleets (ADR 0043): a slot may be a stack owner, whose agent starts and
-- manages other slots, and a slot may be managed by one. Never both.
ALTER TABLE slots ADD COLUMN fleet INTEGER NOT NULL DEFAULT 0;
ALTER TABLE slots ADD COLUMN owner_slot_id TEXT;
-- What the workflow's conversation was last told of its slot's part in a
-- fleet: Claude Code keeps the system prompt a conversation began with.
ALTER TABLE workflows ADD COLUMN fleet_told TEXT;
