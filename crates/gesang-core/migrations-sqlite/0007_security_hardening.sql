-- Track the previous refresh token hash to detect and revoke replayed device token families.
ALTER TABLE gesang_devices
    ADD COLUMN previous_refresh_token_hash BLOB
    CHECK (previous_refresh_token_hash IS NULL OR length(previous_refresh_token_hash) = 32);

CREATE INDEX idx_gesang_devices_prev_refresh
    ON gesang_devices(previous_refresh_token_hash)
    WHERE previous_refresh_token_hash IS NOT NULL;
