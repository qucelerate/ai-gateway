-- Image generation (D-037), step 3 of 3: a usage row counts the images the
-- call returned, which settlement charges at the reservation's per-image
-- price. NULL for every other operation.
--
-- `accounting_usage` only, the one busy table this migration locks (see
-- 0150). A nullable column without a default changes only the catalog.
SET LOCAL lock_timeout = '3s';

ALTER TABLE gateway.accounting_usage
    ADD COLUMN images BIGINT
        CONSTRAINT accounting_usage_images_ck CHECK (images IS NULL OR images >= 0);
