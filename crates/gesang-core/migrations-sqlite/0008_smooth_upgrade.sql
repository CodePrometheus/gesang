-- Additive schema fields for zero-downtime OTA upgrades.
-- Existing nodes remain compatible with NULL values.
ALTER TABLE gesang_nodes ADD COLUMN target_triple TEXT;
ALTER TABLE gesang_nodes ADD COLUMN upgrade_status TEXT;
