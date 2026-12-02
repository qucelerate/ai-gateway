-- Audio (D-038), step 3 of 3: a usage row counts the audio part of its
-- input and output tokens, the seconds a transcription heard and the
-- characters speech spoke, which settlement charges at the reservation's
-- audio prices. NULL where not reported.
--
-- `accounting_usage` only, the one busy table this migration locks (see
-- 0150). Nullable columns without a default change only the catalog.
SET LOCAL lock_timeout = '3s';

ALTER TABLE gateway.accounting_usage
    ADD COLUMN audio_input_tokens BIGINT
        CONSTRAINT accounting_usage_audio_input_ck
        CHECK (audio_input_tokens IS NULL OR audio_input_tokens >= 0),
    ADD COLUMN audio_output_tokens BIGINT
        CONSTRAINT accounting_usage_audio_output_ck
        CHECK (audio_output_tokens IS NULL OR audio_output_tokens >= 0),
    ADD COLUMN audio_seconds BIGINT
        CONSTRAINT accounting_usage_audio_seconds_ck
        CHECK (audio_seconds IS NULL OR audio_seconds >= 0),
    ADD COLUMN characters BIGINT
        CONSTRAINT accounting_usage_characters_ck
        CHECK (characters IS NULL OR characters >= 0);
