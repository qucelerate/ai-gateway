-- A browser client secret may be minted without an origin (D-042, Gemini
-- Live): a server with no `Origin` header (the Node SDK's Live socket, whose
-- key goes in the URL) sends it, and such a secret is taken only from
-- requests that carry no `Origin`. One minted with an origin is taken only
-- from that origin, as before.
ALTER TABLE gateway.browser_client_secret ALTER COLUMN origin DROP NOT NULL;
ALTER TABLE gateway.browser_client_secret DROP CONSTRAINT browser_client_secret_origin_check;
ALTER TABLE gateway.browser_client_secret ADD CONSTRAINT browser_client_secret_origin_check
    CHECK (origin IS NULL OR octet_length(origin) BETWEEN 8 AND 512);
