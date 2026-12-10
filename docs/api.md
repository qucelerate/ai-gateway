# API contracts

The gateway's HTTP APIs are described by OpenAPI 3.1 documents in
[`openapi/`](../openapi/):

- `openapi/inference-v1.json`: the inference API (`/api/inference/v1/*`),
  generated from `inference-v1.source.json` by `openapi/generate.py`; its
  examples and SSE transcripts are checked by `apps/docs` (`npm run
  check:contract`) and its compatibility by the `inference-contract`
  workflow.
- `openapi/admin-*-v1.json`: the admin API, one document per area.

The reference pages built from them are in the documentation site
(`apps/docs/reference/`). Change a contract in the same pull request as the
code, and keep the version: a breaking change needs a new version (see
`apps/docs/reference/compatibility.md`).
