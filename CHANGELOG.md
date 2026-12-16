# Changelog

All notable changes to QuCelerate AI Gateway are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

One tag, `v<version>`, releases everything: the gateway and admin console
images, the Helm chart, the documentation site and the five client
libraries. A client carries the version of the release that last changed it,
and a release publishes only the clients it changed. Versions are calendar versions,
`YYYY.M.PATCH`: the year, the month without a leading zero (`2026.11.0`,
`2027.1.0`), then the number of the release within that month, from 0; a
pre-release appends `-rc.N`. The version says when a
release was made, not what it breaks: a change that needs operators or
client users to act is listed under a `### Breaking` heading. The inference
API's own compatibility promise is in the documentation's
[stability and compatibility](https://gateway.qucelerate.com/reference/compatibility)
page; each client's changes are also in `clients/*/CHANGELOG.md`.

## [Unreleased]

## [2026.12.28] - 2026-12-16

### Security

- Tests no longer format generated onboarding scripts, which contain
  account identifiers, into assertion and panic messages (code scanning
  `rust/cleartext-logging`, alerts 67 to 78). No change to the shipped
  binary.

## [2026.12.27] - 2026-12-15

### Added

- The connection check reports an Azure resource's kind from Resource
  Manager (`resource_kind`: `OpenAI` or `AIServices`) and each
  deployment's model `format`, and the Azure onboarding instructions
  without a `family` grant the role the resource's kind needs, read by the
  scripts themselves, with `roles_by_kind` (D-060). With a `family` they
  are unchanged.

### Changed

- Connecting Azure asks only for the resource: the *Service* choice
  between Azure OpenAI and Azure AI Foundry is gone (D-060). A Foundry
  resource is connected as one connection of two provider accounts with
  the same credential, `azure-openai` for OpenAI's models (with batches)
  and `azure-ai-foundry` for the other providers' models, listed in one
  table with each deployment once, as AWS connects Bedrock and its
  OpenAI-compatible endpoint. A classic Azure OpenAI resource is connected
  as before. Existing connections are unchanged.

## [2026.12.26] - 2026-12-14

### Added

- The OpenAI chat request takes the sampling options `top_p`, `top_k`,
  `stop` (a string or up to 4) and `seed`, which coding agents and OpenAI
  clients send (D-057). `top_p` and `stop` reach every chat provider in its
  own form. `top_k` reaches Claude, Gemini, Bedrock's Claude and Nova models
  and OpenAI-compatible servers; a model alias with a deployment that has
  no such option (OpenAI, Azure OpenAI, Azure AI Foundry, other Bedrock
  models) refuses the request with the new `422 sampling_unsupported`
  before anything is held. `seed` reaches OpenAI, Azure, OpenAI-compatible
  servers and Gemini, and is left out for Claude and Bedrock's Converse,
  which have none. Out-of-bounds values are refused with the new `422
  sampling_invalid` naming the field. The Gemini API's `topP`, `topK`,
  `stopSequences` and `seed` are taken too, and batch lines take the same
  fields. Idempotency keys, the response cache and traces cover the new
  fields; requests without them keep their fingerprints and cache keys
  (#506).

### Fixed

- A provider's definitive refusal of a request before any response
  started, such as a `400` invalid request or a `404` model not found (also
  `401`, `403`, `405`, `413`, `415` and `422`), is released, charging
  nothing, instead of being held as `unknown` with a `provider-unknown`
  reconciliation item; emulated batch lines are counted the same way.
  Failover is unchanged: such a refusal is not tried on another deployment.
  An error a stream ends with after it started, a `5xx`, a timeout and a
  prompt rejected by a content filter still settle as `unknown` (#650).

## [2026.12.25] - 2026-12-13

### Changed

- Connect a provider always lists Amazon Web Services, Microsoft Azure and
  Google Cloud. A cloud the gateway's operator has not set up yet is marked
  *Needs setup by the gateway's operator* and opens a page instead of
  disappearing: deployment admins see the operator's steps (the AWS
  identity to trust and the template to publish, the `az` commands for the
  multi-tenant Entra app with this gateway's consent redirect URI, the
  Google service account and how the gateway authenticates as it, the
  settings to set and that a restart applies them); other administrators
  are told the operator has to enable the cloud first. A configured cloud
  opens the same wizard as before (#608).

### Fixed

- Bedrock chat accepts a conversation that opens with an assistant turn,
  such as an assistant's greeting, and one with consecutive turns of one
  role: Converse refuses both, so they failed as an opaque
  `422 provider_invalid_request`. A minimal user turn now goes before a
  leading assistant turn, and consecutive turns of one role are joined
  (#609).

## [2026.12.24] - 2026-12-13

### Added

- Model access per team, service account, API key and user (D-056): each may
  have a list of the model aliases it may call, exact or with `*` patterns
  (`claude-*`), set with the new admin API
  `/api/admin/v1/organizations/{org}/model-access`
  (`openapi/admin-model-access-v1.json`; `budget_write`, audited as
  `model_access.set` and `model_access.deleted`). A request must match every
  list that applies to its key (the key's, its service account's, that
  account's team's and its owner's), or it is refused with the new
  `403 model_not_permitted` before anything is reserved, on every inference
  surface and for batch lines; `GET /api/inference/v1/models` lists only the
  aliases the key may call. No list means no limit, so nothing changes until
  an administrator sets one. The admin console shows and edits each list on
  the service account's page, the API key's details, the team's members and
  the member's row (aliases from the catalog or `*` patterns; read-only
  without `budget_write`).

## [2026.12.23] - 2026-12-13

### Added

- Connecting AWS ends with accepting the AWS Marketplace agreements the
  models just added need: once the account's first check records which do,
  they are listed with their offers, chosen, ready to accept.

### Changed

- The agreements table shows each acceptance's result in the model's own
  row, instead of in a second results table.
- A release publishes to PyPI, crates.io, Maven Central and the Go module
  proxy only the clients that changed since the previous release. A client
  carries the version of the release that last changed it (`release.py bump`
  moves the changed ones), the documentation and the console's code snippets
  install that version, and the release notes say which version an unchanged
  client is at. `release.py check` refuses a release whose older client has
  changed since its version's tag.

### Fixed

- Connecting a Bedrock account no longer offers a foundation model only an
  inference profile can call (such as `amazon.nova-micro-v1:0` in
  us-east-2): its calls were refused with a validation error. Its
  `us.`/`global.` profiles are offered instead. Verification's models gain
  `availability`.
- The Java client's Maven Central publish waits up to 100 minutes for Central
  to validate and publish (`waitMaxTime` 6000 seconds), up from 50: Central
  took 52 minutes to publish 2026.12.21, so the job gave up on a bundle that
  was about to go out.

## [2026.12.22] - 2026-12-13

### Changed

- Connecting AWS in the console is one connection instead of two steps:
  one *Verify connection* checks the role at Bedrock's Converse and
  OpenAI-compatible (Mantle) endpoints, one list holds both endpoints'
  models (a model both serve once, through Converse), and one *Add* and
  *Save* declare and store the role for both provider accounts (D-055). A
  role that cannot reach Mantle still connects Converse, with a note to
  update its stack.

## [2026.12.21] - 2026-12-13

### Security

- Code scanning alerts 65 and 66 (`rust/cleartext-logging`): the onboarding
  tests no longer print an AWS update command, which holds the account ID,
  in assertion messages. Test code only; no runtime change.

## [2026.12.20] - 2026-12-12

### Added

- Connecting AWS tells an account whose `qucelerate-gateway` stack already
  exists (quick-create answers `AlreadyExistsException`) how to update it
  to the published template: the console's *Already have the stack?* steps
  and an AWS CLI `update-stack` command, the AWS instructions' new
  `update_cli`.

### Changed

- The worker fetches price sources every 6 hours instead of daily, and a
  starting worker fetches each source not attempted in the last 10 minutes,
  so prices a provider publishes reach the gateway without waiting for a
  release or a day. `GATEWAY_PRICE_FETCH_HOURS` (1 to 168) sets the interval.

- Connecting a provider lists what each model supports, and the console
  starts a chosen model with it instead of chat alone: Bedrock's image
  models make images, its embedding models embed, models that read images
  have Images on, and Claude has Tools on. Inference profiles take their
  foundation model's. Verification's models gain `operations`, `images`
  and `tools`.

### Fixed

- Bedrock Mantle: 11 of an account's 50 Mantle models asked for a price.
  A Mantle price spelled differently (`zai.glm-5` is
  `zai.glm5-mantle-standard`) now matches, and a model AWS prices only for
  Converse (GPT-5.4 to 5.6, Claude Haiku 4.5, and dated snapshots such as
  `openai.gpt-5.4-2026-03-05`) takes that price, marked `conservative`.

## [2026.12.19] - 2026-12-12

### Added

- Amazon Bedrock's OpenAI-compatible endpoint (Mantle) as a provider
  family, `bedrock-mantle` (D-055), for models Bedrock serves only there.
  It uses the same AWS role or keys as Bedrock, with two more permissions
  (`bedrock-mantle:ListModels`, `bedrock-mantle:CreateInference`); models
  are discovered and priced from AWS's Mantle prices. Connecting AWS in
  the console offers it as an optional step. `BEDROCK_MANTLE_BASE_URL`
  overrides the endpoint.

### Fixed

- More Bedrock models still asked for a price: `global.` inference profiles
  of models AWS gives no separate global price (`global.amazon.ergo-1.0`,
  GPT-5.4 and 5.5, Embed v4) now take the standard price, marked
  `conservative`; `amazon.titan-embed-text-v2:0` matches the price list's
  `TitanEmbeddingV2-Text`; and Grok 4.6, whose prices AWS publishes in
  another shape, is priced. Models AWS publishes no per-token price for
  (image models, and new models not yet priced) still need one entered.

## [2026.12.18] - 2026-12-12

### Fixed

- Bedrock models AWS prices only at its OpenAI-compatible (Mantle)
  endpoint, such as `amazon.ergo-1.0`, and `Nova 2 Lite` (`Nova2.0Lite` in
  the price list) still asked for a price. They now take the published
  price; a Mantle price is marked `conservative`.
- Console, connect a provider: *Select all* chooses only models with a
  published price, so the whole selection can be added without editing.
  Models without one are marked *no published price* and can be chosen one
  by one.

## [2026.12.17] - 2026-12-11

### Added

- Sign-in, D-054: a member who signs in with a password is linked by
  email the first time they sign in through their organization's own
  identity provider, when the provider vouches for the email
  (`email_verified`, or Entra ID's `xms_edov`) and the organization has
  verified its domain. No invitation is needed; the link is audited as
  `membership.linked_by_email`.

### Fixed

- A failed sign-in in the browser (an invitation link, or the identity
  provider sending the browser back) showed raw JSON such as
  `{"error":"preprovisioned_membership_required"}`. The browser now goes
  to the console's sign-in page, which says what went wrong and what to do.
  Requests that ask for JSON still get JSON.
- Bedrock models other than Anthropic's were not priced automatically
  (verification, automatic offers, price adoption): the AWS Price List
  spells their names its own way (`NovaMicro`, `Llama3-1-70B`,
  `OpenAI GPT-5.4`, `zai.glm-4.7`). A model now takes the one item whose
  name equals its identifier or listing name compared as letters and digits
  only, the vendor's name or a trailing `Instruct` aside; a name that fits
  several items prices none. On a us-east-2 account listing 104 models, 78
  are now priced, up from 23; the rest have no item in the list.

## [2026.12.16] - 2026-12-11

### Fixed

- Adding a Bedrock account's models asked for every price by hand: the
  AWS Price List names models ("Claude Sonnet 5"), not identifiers, so
  *Find its price* found nothing. Verification now returns each listed
  model's published price, found as automatic offers find it
  (`openapi/admin-onboarding-v1.json`, `models[].price`), and the console
  starts each chosen model at that price. Each chosen model is a one-line
  summary, opened to change it or when it needs a price.

### Changed

- Console, connect a provider: *Select all* and *Clear all* choose or clear
  every model the connection listed (every match while searching). The
  AWS account to sign in to is a warning above *Launch in AWS
  CloudFormation*, not a note after it. Explanatory text in the wizard is
  14px instead of 12px.

## [2026.12.15] - 2026-12-11

### Fixed

- A tool definition may carry `function.strict: false`, as opencode 2.x and
  the OpenAI SDKs send it. It was refused with 422
  `request_body_unprocessable`, so opencode 2.x failed on every request
  with tools. `strict: true` is refused with `chat_tools_invalid`, since no
  provider path enforces it.

## [2026.12.14] - 2026-12-10

### Added

- Model status: an owner or admin can mark a catalog model `approved` (the
  default) or `restricted` for the organization, on its model card in the
  console, with `PUT …/catalog/models/{model}/status`, `gwctl model
  status-set` or the MCP tool `set_model_status`; changes are audited. Routing
  never sends a request made with an API key to a restricted model: its
  deployments are skipped in routes and failover, and a request with none
  left is refused with the new `403 model_restricted` error, on every
  inference surface and for batch jobs not yet sent. Model cards and the
  model list show the status (D-052).
- `gateway_route_selections_total` counts `skipped_restricted`.
- Opt-in anonymous telemetry: with `GATEWAY_TELEMETRY=true` the worker
  sends one report a day with a random installation id, the version, the
  profile, whether it runs in Kubernetes, and the number of organizations
  and of requests in the last 24 hours as coarse ranges; nothing else. Off
  by default; the documentation's Telemetry page lists every field (D-050).
- `ADOPTERS.md`, and an issue form to add your organization to it.
- The console's *Create API key* dialog can create a key that generates a
  missing `Idempotency-Key`, and a key's details show which it does.

### Changed

- The public documentation site, gateway.qucelerate.com, now measures its
  use with Google Tag Manager and Google Analytics, behind a cookie banner:
  nothing is measured with cookies until a visitor accepts. Copies of the
  docs served anywhere else, including the docs image, measure nothing and
  show no banner. *Security & privacy* says what is collected.

### Fixed

- An assistant message may carry `reasoning_content`, as OpenAI clients and
  coding agents such as opencode send the reasoning of an earlier turn back
  with the history. It was refused with 422 `request_body_unprocessable`,
  which ended an agent's turn after its first tool call on a reasoning
  model; it is now accepted and dropped (D-049).

### Security

- Post-quantum TLS: every TLS connection the gateway accepts or makes
  (HTTPS and HTTP/3 listeners, provider and webhook calls, PostgreSQL,
  realtime WebSockets, `doctor`) now uses the aws-lc-rs crypto provider and
  offers the hybrid key exchange X25519MLKEM768 first. Peers without it
  negotiate X25519 or a NIST curve as before (D-051).

## [2026.12.13] - 2026-12-10

### Added

- OpenAI-format streaming: `stream: true` on
  `/api/inference/v1/chat/completions` streams OpenAI's
  `chat.completion.chunk` events, with tool call fragments, the model's
  `reasoning_content` where an OpenAI-compatible server streams it, a usage
  chunk on `stream_options.include_usage`, and `data: [DONE]`, over the same
  accounting, limits, traces and failover as the native stream (D-049).
- The chat request takes `max_completion_tokens` in place of `max_tokens`,
  and `stream_options`; the non-streamed answer carries `object` and
  `created`.
- A new quickstart, "OpenAI SDK and coding agents", with an opencode
  provider and plugin, and a section on turning tools on for self-hosted and
  other OpenAI-compatible models.
- API keys that generate a missing `Idempotency-Key` (`idempotency:
  generated`), so OpenAI SDKs and the coding agents built on them work
  without sending the header. Existing keys keep requiring it (D-048).
- `POST …/end-users/{end_user}/revocation` revokes an app's end user for
  good with the app's reason, sends the `end_user.revoked` webhook event and
  ends the user's response-cache entries in the same commit. A trigger keeps
  a revocation and its reason from ever changing. The console's End users
  table gains a *Revoke* action and a *Revoked* marker; `gwctl end-users
  revoke` and the `revoke_end_user` MCP tool do the same (D-046).
- An alias with no batch route of its own batches on its chat or embeddings
  route's deployments that have a batch capability and a batch price.
- A metrics reference page in the documentation: every Prometheus metric,
  its labels, and alerts worth starting from.

### Changed

- `max_tokens` may be up to 1,048,576 (it was 4,096). It stays a ceiling,
  lowered to the deployment's output limit and to what the budget covers.
- A request body that cannot be read names the field in the problem's
  `detail` (an unknown `top_k`, say) instead of only "request body
  invalid".
- `tools_unsupported` for a model whose deployments are not set to take
  tools says where an administrator turns Tool calling on.
- The deprecated `PUT …/end-users/{end_user}` with `revoked: true` revokes
  as the new endpoint does; prefer the `POST`.

### Security

- rustls 0.23.46 -> 0.23.48. Its *ring* provider is now deprecated for
  lacking post-quantum key exchange; the gateway keeps *ring* for now.

### Internal

- Database foundation for forward-only native admission closure
  (migrations 0186-0188): no scope is enrolled and no endpoint is added.

## [2026.12.12] - 2026-12-09

### Added

- Contributor and coding-agent orientation: `AGENTS.md` (imported by
  `CLAUDE.md`) with the repository's commands and rules, and
  `ARCHITECTURE.md`, a map of the code and its invariants.
- A `Makefile` (`make setup`, `make check`, `make help`), `.editorconfig`,
  a pinned Node.js version (`.nvmrc`) and pre-commit hooks for `cargo fmt`
  and gitleaks (`.pre-commit-config.yaml`).
- `docs/api.md`, an index of the OpenAPI contracts and how they are
  generated and checked.
- Admin console CI reports test coverage and checks for dead code with
  knip.

### Fixed

- The admin console declares its `@ibm/plex-sans` font dependency.

## [2026.12.11] - 2026-12-09

### Changed

- Building from source needs Rust 1.94 or newer (sqlx 0.9's minimum); the
  release image builds with Rust 1.100.

### Security

- sqlx 0.8.6 -> 0.9.1, which takes `rsa` out of `Cargo.lock`
  (RUSTSEC-2023-0071, GHSA-c38w-74pg-36hr). No `rsa` code was built
  before: it came only with the MySQL driver, which the gateway does not
  enable. Migrations and stored data are unchanged; a database migrated by
  an earlier release starts with the same migration checksums.

## [2026.12.10] - 2026-12-09

### Added

- Permanent end-user revocation, with the end user's financial history
  retained.
- Opt-in end-user admission constraints: a version and a deadline.
- A pure native request metadata binding frame, accepted end-user admission
  bindings that are retained after accounting purges, and a default-off
  native-bound stream admission.
- The inference key's actual identity is observed without invoking a model.

### Security

- Code scanning alert #63 (`rust/hard-coded-cryptographic-value`): the
  semantic cache key is derived into a default buffer instead of a
  zero-filled array literal. Behavior is unchanged.

## [2026.12.9] - 2026-12-08

### Added

- Response caching of chat (D-045, Phase 16). An organization turns it on in
  the console (*Policies → Caching*) or the admin API
  (`/api/admin/v1/organizations/{org}/cache-policy`, `tracing_write`) and
  lists the aliases it covers. Each alias matches `exact` (the same request)
  or `semantic` (the same request but for its last user message, whose
  embedding through the policy's `embedding_alias` is at least the alias's
  similarity threshold, 0.95 by default), is shared across the organization,
  one service account or one end user, never between organizations, and
  keeps answers for a TTL (one day by default). Only requests with
  `temperature: 0` are cached unless the alias also caches sampled ones;
  requests with images, audio or tool turns never are.
- A hit is admitted, budgeted and rate-limited as the request would be,
  calls no provider and settles at zero. The response says so with
  `Gateway-Cache: hit` and a `cache` object (match, similarity, entry and
  the tokens the answer first cost), and so do the usage record and the
  trace. A streamed hit replays the answer as the usual events.
  `Gateway-Cache: off` keeps a request out of the cache. The inference
  contract gains these fields compatibly.
- Answers are sealed per entry under the credential keyring, as trace
  content is. Entries are never deleted: they end at expiry, when the cache
  or an alias is turned off (in the same commit), on invalidation, or when
  marked wrong, and their content is cleared then. The admin API lists
  entries without content (`cache-entries`), invalidates an alias or all
  (`cache-invalidations`) and marks an entry wrong; each change is audited.
- Metrics `gateway_cache_lookups_total{result}`,
  `gateway_cache_lookup_duration_seconds{kind}` and
  `gateway_cache_writes_total{outcome}`.
- Migration `0178_semantic_cache`.

### Fixed

- The Java client's Maven Central publish waits up to 50 minutes for
  Central to validate and publish (`waitMaxTime` 3000 seconds) instead of
  the plugin's 30, which a slow validation outlasted in the 2026.12.8
  release run.

## [2026.12.8] - 2026-12-07

### Changed

- The README's recording shows traced content: the tour ends on one
  request's system prompt, ticket and drafted reply. Its support app now
  answers 10,000 realistic tickets, so the budgets and dashboard show real
  spend ($4.60 at Claude 3.5 Haiku's prices) rather than fractions of a cent.
  The usage-dashboard screenshot below it is gone. The functional suite's
  stack keeps traced content in its fake AWS's in-memory S3 bucket.

## [2026.12.7] - 2026-12-07

### Changed

- The README's recording tours the budgets, the usage dashboard (totals,
  then spend by service account) and the traces (the list, then one request,
  reserved before the call and settled after it) instead of the Playground:
  `apps/docs/public/images/console-tour.gif`, 1280x800 and about 30 seconds,
  retaken by `tests/functional/readme-media.sh`. The script now records
  Chromium's own frames, so text stays sharp, sets up a budget for the app's
  service account, and with `TOUR_VIDEO_DIR` also writes the tour as MP4
  and WebM.

## [2026.12.6] - 2026-12-07

### Changed

- The README starts with what the gateway is for, a recording of the
  console's Playground and a still of the usage dashboard, six reasons to use
  it, who it fits and who it doesn't, and a quickstart that shows the output
  to expect at each step; the longer feature list moved below it. The
  pictures are taken from the real console with the functional suite's
  stand-in Bedrock by `tests/functional/readme-media.sh`
  (`specs/readme-media.spec.ts`, which runs only when `README_MEDIA` is set).
- The README opens with the logo, a one-line headline, the product page and
  documentation links; a table says what to point each client or SDK at; and
  the feature list is one line per feature, each linked to its page.
- The documentation site wears the company website's theme: its palette in
  light and dark, its font and logo, and the same company bar (QuCelerate,
  Products, a theme toggle, Contact) above the docs navbar, whose title now
  leads to the product page at https://qucelerate.com/ai-gateway/. The
  theme choice is shared with the website through a `qc_theme` cookie. The
  home page is a documentation start page rather than a second product page;
  Clients moved from the navbar to the Guide and Reference sidebars, and
  under 1280px wide the search shows as its icon and the version menu as
  the Reference sidebar's links.
- The documentation's evaluation guide no longer says the gateway has no
  playground or failover, and starts from `scripts/quickstart.sh`.

### Fixed

- `PUT .../catalog/mcp-servers/{server}/policy` answered `201` when it
  replaced a policy in force; it now answers `200`, as the contract says, and
  `201` only when no policy was in force.

## [2026.12.5] - 2026-12-07

### Added

- **MCP server policies, limits and prices** (Phase 15 M2, D-044). Each
  MCP server may have a policy (`GET`/`PUT`/`DELETE
  .../catalog/mcp-servers/{server}/policy`, versioned, idempotent, audited
  `mcp_server.policy_set` and `mcp_server.policy_deleted`; removing one
  marks it deleted). `access` names the service accounts and teams that may
  use the server, and optionally its tools: anyone else gets the new
  `403 mcp_server_not_permitted` from `initialize` on, listings keep only
  permitted tools, and other calls get `tool_not_permitted`. `limits` set
  calls per minute and calls in flight per service account, by default and
  per tool; a call over one gets JSON-RPC `-32053` (`rate_limited` or
  `concurrency_limited`, with `retry_after_seconds`). `prices` set what a
  call of a tool costs: every admitted call is reserved like an inference
  request (deployment `mcp:<server>`, model the tool) against the budgets,
  end-user allowances and rate limits that cover it, refused with `-32054`
  `budget_exceeded` before it is sent when no budget can pay it, and settled
  at its price once sent whatever came back (except a server's `404` for a
  session it no longer knows); unpriced calls cost nothing and need no
  budget, and unsent calls are released at zero, by the worker when the
  gateway could not, even after their reservation expired. Limits and the sweep use the database's clock, and a
  policy whose stored limits or prices no longer read refuses every call
  (`policy_unreadable`). Calls show in
  usage, reports, exports and traces, with their arguments and results only
  where the trace policy keeps content. `GET .../catalog/mcp-calls` lists
  call records by server, tool, outcome and service account; the console
  gains MCP servers (discovery, drift, approval, policy) and MCP calls pages.
  The worker marks idle sessions expired and finishes calls a stopped
  process left in flight (`abandoned`); call records and ended sessions are
  purged with usage, counted in the retention policy's `purged` totals
  (new `mcp_tool_calls` and `mcp_sessions`) and audited. New admin problem code `invalid_mcp_policy`.
  Migrations 0176 and 0177.

### Security

- `serde_json` 1.0.154 -> 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650), in the
  gateway and the Rust client.

## [2026.12.4] - 2026-12-06

### Security

- Cleared code scanning alerts 61 and 62: the MCP gateway's POST body is parsed by the framework's JSON extractor (`rust/unsafe-deserialization`), and a test no longer formats a secret-named variable into a URL (`rust/cleartext-transmission`). No behavior change.

## [2026.12.3] - 2026-12-05

### Added

- **MCP gateway** (Phase 15 M1, D-043). The gateway fronts the
  organization's MCP servers as it fronts model providers: agents connect to
  `/api/mcp/v1/{server}` (MCP streamable HTTP, `2025-06-18`) with a `gw_` key
  holding the new `mcp` scope, and never hold the server's credential.
  Servers are declared in a catalog release's `mcp_servers` (name, URL,
  `none`, `bearer` or a named header, and a credential set like a provider's,
  family `mcp`); the egress guard checks each URL when a release is created
  or activated and on every connection (`GATEWAY_MCP_PRIVATE_ENDPOINTS`
  admits private origins). Administrators discover a server's tools
  (`POST .../catalog/mcp-servers/{server}/discover`), approve a snapshot
  (`.../approve`), and read the drift (`.../tools`); agents list and call
  approved tools only, and a tool whose schema changed is refused until
  approved again, without reaching the server. The gateway mints its own
  session ids, bound to the key, with idle expiry; bounds and timeouts are
  set with `GATEWAY_MCP_*`. Every `tools/call` is recorded (without
  arguments or results), counted in `gateway_mcp_tool_calls_total` and
  `gateway_mcp_tool_call_duration_seconds`, and traced. New problem codes
  `mcp_server_not_found`, `mcp_session_required`, `mcp_session_not_found`,
  `mcp_request_invalid`, `mcp_server_unavailable` and `mcp_server_timeout`.
  Migration 0175. See the MCP servers quickstart.

- **Gemini Live** (Phase 18 M2). `ai.live.connect` from Google's
  `@google/genai` SDK runs against the gateway with only its base URL and
  key changed: a WebSocket at `/api/inference/gemini/ws/google.ai.generativelanguage.{v1beta|v1alpha|v1}.GenerativeService.BidiGenerateContent`
  on any alias with a realtime route, whatever provider it reaches, held and
  charged per response as any realtime session. `setup`, audio (PCM16 at
  16 kHz, resampled), text, client turns, activity signals and function
  responses go in; audio, text, transcripts, function calls, interruptions,
  turn ends, usage and `goAway` come out. The key in the URL must be a
  browser client secret; what has no equivalent (sampling options, session
  resumption, context compression, images, video, non-function tools) closes
  the socket with 1007 and a reason naming the field.
- **Browser client secrets without an origin.** `origin` is optional when
  minting: such a secret is a server's (Gemini Live from Node sends its key
  in the URL) and is taken only from requests that carry no `Origin`; the
  answer's `origin` is null. Migration 0174. The client libraries take no
  origin too: Python `origin=None`, Rust `None`, Java `null`, Go `""`, C
  `NULL`.
- **Browser apps** (Phase 18 M2, D-042). `POST /api/inference/v1/client_secrets`
  mints a browser client secret (`gwbs_...`) on the app's server: a page
  sends it in place of a key to call one model alias through the Gemini API
  shape, from one origin only, until it expires (60 to 3,600 seconds). The
  Gemini API endpoints answer CORS preflights; a request carrying `Origin`
  is taken only with a secret for that origin and alias, and a gateway key
  sent from a page is refused (`403 browser_credential_refused`). Revoking
  the minting key ends its secrets at once. Migration 0173. Every client
  library mints them: Rust and Python `browser_client_secret`, Go
  `BrowserClientSecret`, Java `browserClientSecret`, C
  `gw_browser_client_secret` (C++ `Client::browser_client_secret`).
  Conformance cases 39 to 41.
- **Gemini API image output** (Phase 18 M2). `generateContent` asking for
  `IMAGE` in `responseModalities` is served by the alias's image generation
  route: `imageConfig.aspectRatio` and `imageSize` pick the route's size and
  quality, `candidateCount` the number of images, returned as `inlineData`.
  An image size written as an aspect ratio (`3:2`) now also matches a route
  option in pixels of that ratio (`1536x1024`), on the gateway's own images
  API too.
- **Model listing and `countTokens`** (Phase 18 M2). `GET
  /api/inference/v1/models` and `/models/{alias}` list the aliases a key may
  call, in OpenAI's list shape with each alias's operations; the Gemini API
  shape serves `GET models` and `models/{alias}`, so Google's SDKs can list
  models. `models/{alias}:countTokens` answers `totalTokens` as the gateway
  would reserve the request (the provider's exact count where the route
  counts with the provider, otherwise its upper bound), holding and charging
  nothing.
- An architecture diagram at the top of the README (also at
  `/images/architecture.svg` on the documentation site), drawn for light and
  dark themes.
- `scripts/quickstart.sh`: one command that writes `.env` with fresh
  secrets, starts the published release images (`compose.release.yaml`;
  `--build` builds them from the checkout instead) and prints the first-run
  setup link. The README and the documentation home page now start from it,
  end with a first request, and show a table of what each provider family
  serves.
- **Reasoning effort** (D-041). Chat requests, single, streamed or in a
  batch, take `reasoning_effort`: `none`, `minimal`, `low`, `medium`,
  `high`, `xhigh` or `max`. Each provider gets its own form: OpenAI, Azure
  and OpenAI-compatible `reasoning_effort`, Claude's `output_config.effort`
  (Anthropic, Foundry, Agent Platform and Bedrock), Amazon Nova's
  `reasoningConfig` on Bedrock, Gemini's `thinkingConfig.thinkingLevel`.
  A new chat capability list, `reasoning_efforts`, says which levels a
  deployment takes. It is empty until an administrator checks levels
  (catalog editor, **Reasoning effort**), and an alias that does not take
  the level asked for refuses the request with
  `reasoning_effort_unsupported`; an unknown level is
  `reasoning_effort_invalid`. Without the field nothing changes. The Gemini
  API takes `thinkingConfig.thinkingLevel` the same way (`thinkingBudget`
  and `includeThoughts: true` stay refused). Migration 0172 adds the column;
  existing releases keep their digests. All five client libraries take it.

### Fixed

- The admin catalog contract (`openapi/admin-catalog-v1.json`) lists a
  capability's `structured_output` flag, which the API has returned since
  2026.12.2; a test now fails when a capability field is left out.
- Releases: `scripts/registry-tag.sh` checks again for up to 25 seconds when a
  just-pushed tag still reads back its old digest (the registry's
  read-after-write lag), instead of failing the image publish job.
- A catalog manifest the gateway refuses for breaking a catalog rule now
  says which entry broke which rule and what to change (`invalid_manifest`'s
  `detail` in the admin API, and `gateway catalog apply`), instead of only
  "catalog graph is invalid". For example: "the price for deployment
  `image-a` operation `image_generation` lists `image_prices` and also
  charges `output_minor_per_token`; output tokens on top of per-image prices
  need `output_tokens` on every image option ...". An unknown provider
  family or operation is named with the values that are known, an
  operation a provider cannot serve names the deployment and what the
  provider does serve, and a blank or too-long name says which field.

## [2026.12.2] - 2026-12-04

### Added

- **The Gemini API's shape** (Phase 18). `POST
  /api/inference/gemini/v1beta/models/{alias}:generateContent`,
  `:streamGenerateContent` (server-sent events), `:embedContent` and
  `:batchEmbedContents` take and return Google's Gemini API shapes, so an
  app built in Google AI Studio or on `@google/genai` runs through the
  gateway with only its base URL and key changed (the gateway key in
  `x-goog-api-key`). Requests are translated to the gateway's own and served
  by any route, Gemini or not, with the same bounds, routing, budgets,
  limits and traces; text, inline images and audio, system instructions,
  function calling (thought signatures round-trip) and temperature and
  output limits are supported, and structured output (`responseSchema`
  or `responseJsonSchema`, below). What the gateway cannot pass on
  (thinking settings, other sampling options, safety
  settings, cached content, Google's built-in tools, image or speech
  output, embedding options) is refused with the field named, before
  anything is held. Errors are Google's shape with the gateway's problem
  code in an `ErrorInfo` detail. `countTokens`, model listing and Live are
  not served yet.
- **Structured output** (D-040). Chat requests, single, streamed or in a
  batch, take OpenAI's `response_format` with a JSON Schema
  (`{"type": "json_schema", "json_schema": {"name", "schema", ...}}`), and
  the answer's text follows the schema. Each provider gets its own form:
  OpenAI, Azure and OpenAI-compatible `response_format`, Claude's
  `output_config.format`, Bedrock Converse's `outputConfig.textFormat`,
  Gemini's `responseJsonSchema`. A new chat capability flag,
  `structured_output`, says which deployments take it. It is off until an
  administrator sets it (catalog editor, **Structured output**), and an
  alias without it refuses such a request with
  `structured_output_unsupported`. `json_object` and malformed formats are
  refused with `response_format_invalid`. Migration 0171 adds the column;
  existing releases keep their digests.

### Security

- Code scanning alerts on the public repository (`rust/uncontrolled-allocation-size`
  in the request-bound code, `rust/cleartext-logging` and
  `rust/hard-coded-cryptographic-value` in tests) are fixed in code: vectors
  grow as items are read, and tests print only a problem's code and use a
  per-run signing secret.

### Changed

- Admin console build tooling: vite 8.4.0; docs end-to-end tests:
  `@axe-core/playwright` 4.14.1.
- Releases are cut automatically when `main` has published changes since the
  last release; new public files are listed in `release/new-files.txt`.

## [2026.12.1] - 2026-12-03

### Added

- **Realtime voice on Gemini Live and Amazon Nova Sonic** (D-039).
  Realtime routes may now point at Gemini deployments (Agent Platform or
  the Gemini API, `BidiGenerateContent`) and Bedrock deployments (Nova
  Sonic, `InvokeModelWithBidirectionalStream`). Clients still speak
  OpenAI's Realtime events: the adapters translate them both ways, resample
  24 kHz PCM16 to and from the provider's rate, and map each turn's usage
  to OpenAI's `response.done` usage. Settings a provider cannot honour
  (G.711, other voices, text-only output, a change after the conversation
  started, and for Nova manual turns) are refused with an `error` event
  `realtime_option_unsupported`. A Bedrock deployment whose model is a
  foundation-model ARN in another region is served from that region. New
  migration 0170 (shared with Amazon and Gemini audio).

- **Amazon and Gemini audio** (D-038). A Bedrock connection now speaks
  with Amazon Polly (`polly.standard`, `polly.neural`, `polly.long-form`,
  `polly.generative`, priced by the character and settled on the characters
  Polly bills) and transcribes with Amazon Transcribe's synchronous
  `TranscribeAudio` API (`transcribe.standard`, priced by the second of
  audio, $0.007 a minute list); discovery lists them with the connection's
  models (Transcribe only in the regions that offer it). Polly returns MP3,
  Ogg Opus, WAV and PCM; Transcribe takes every container the gateway
  reads, identifies the language when none is given, and times its words
  into `verbose_json` segments. Gemini chat models transcribe too, with a
  fixed instruction a client's `prompt` cannot replace. Bedrock's Nova 2
  Omni hears audio in chat; other Bedrock models refuse it. Options a deployment cannot serve are refused
  with `audio_options_unsupported` before anything is held. The duration
  of an MP4 (M4A) AAC or WebM Opus clip is now counted from its frames
  (its timestamps can only lengthen it) rather than bounded by its size;
  other codecs stay bounded by size. So Whisper and the other per-second routes hold and
  charge what it lasts; Transcribe refuses a clip whose duration cannot be
  read. Transcriptions
  take `response_format` `verbose_json` (language, duration and, from
  Transcribe, timed segments). New settings: `BEDROCK_POLLY_BASE_URL` and
  `BEDROCK_TRANSCRIBE_BASE_URL`.

- **A Bedrock connection can call another AWS region.** A role
  credential may name a `region` (`{"role_arn": "...", "region":
  "us-east-1"}`); the connection then calls Bedrock, Polly and Transcribe
  at that region's public endpoints, so one AWS account can have a
  connection per region for models or Polly engines the gateway's region
  lacks. The console's IAM role form has an optional Region field.

### Changed

- **AWS onboarding role, template version 2.** The `QucelerateGateway`
  role's policy (CloudFormation `aws-bedrock-role-v2.yaml`, AWS CLI and
  Terraform) adds `polly:SynthesizeSpeech` and
  `transcribe:TranscribeAudio`. Nova Sonic's bidirectional stream needs no
  new action (`bedrock:InvokeModel` authorizes it). Roles made from
  version 1 keep working for everything else; update the stack (or add the
  actions) to use Polly and Transcribe.

### Fixed

Found by live tests of the voice operations on dev (2026-12-02):

- **Azure OpenAI text to speech answered 404.** No stable Azure OpenAI
  data-plane version has `audio/speech`, so speech is now always called
  at `2025-04-01-preview`, whatever `AZURE_OPENAI_API_VERSION` says.
- **Azure OpenAI audio in chat was charged at the text price.** The Azure
  adapter now reads the audio tokens in `prompt_tokens_details` and
  `completion_tokens_details`, as the OpenAI adapter does.
- **Token-priced transcriptions and speech failed to settle** (`503
  inference_unavailable`, a `settlement-failed` reconciliation item) when
  the deployment's price set a cached-input rate, as automatic offers do.
  Their usage now counts cached, reasoning and other tokens as zero.
- **Nova Sonic answers were split in two.** Nova counts an answer's first
  tokens before the answer starts; the gateway settled them at once as an
  empty response, and the speech then came as a second response. Output
  reported with no response under way now waits for the next one.

## [2026.12.0] - 2026-12-02

### Added

- **Images in chat** (D-036). A user message's `content` may be an array
  of text and image parts in OpenAI's shape; images are base64 `data:` URLs
  (PNG, JPEG, GIF or WebP, up to 3.75 MB and 8,000 pixels a side, 20 per
  request), never fetched. A deployment's chat capability says whether it
  takes images (`images` in the catalog manifest, **Images** in the
  console, offered by default for models known to read them); a model name
  takes them only if all its deployments do, and refuses them otherwise
  with `422 images_unsupported`. OpenAI, Azure OpenAI, Foundry,
  OpenAI-compatible, Anthropic, Bedrock and Gemini map the parts to their
  own image blocks. Each image is checked whole (a truncated file is
  refused), reserved at the most any provider counts for its size (up to
  48,169 tokens, `gpt-4o-mini`'s tiles) and settled at reported usage;
  traces keep its type, size and SHA-256, not its bytes.
  New problem codes `chat_content_invalid` and `images_unsupported`.

- **Image generation** (D-037). `POST /api/inference/v1/images/generations`
  takes `model`, `prompt` (up to 32,000 characters), `n` (1 to 4), `size`,
  `quality`, `output_format` (`png`, `jpeg` or `webp`) and `user`, and
  returns `{created, model, data: [{b64_json, revised_prompt}], usage}`,
  never URLs. A new operation, `image_generation`, served with an
  `inference` key on OpenAI and Azure OpenAI (`gpt-image-1`, DALL·E),
  Gemini (Imagen and Gemini image models, on the Gemini API and Agent
  Platform) and Bedrock (Nova Canvas, Titan Image Generator v2). Its
  capability lists the sizes and qualities a deployment takes
  (`image_options`, the first the default); its price is per image for
  each of them (`image_prices`) or by tokens, with each option's output
  token bound. The reservation holds the prompt's input bound and `n`
  images at their price, or `n` times the option's output bound in full;
  settlement charges the images returned and the tokens reported. Usage
  gains `images`. Traces keep the request and each image's type, size,
  dimensions and SHA-256, never its data. Image models are no longer
  offered as chat by default, and image generation is never offered
  automatically. On Azure a deployment is called as DALL·E 3 when its
  quality is `standard` or `hd`, whatever it is named. Price overrides
  cannot replace per-image prices, and
  price sync leaves them alone. New problem codes `image_request_invalid`
  and `image_options_unsupported`.

- **Audio** (D-038). `POST /api/inference/v1/audio/transcriptions` takes a
  multipart form (`file` of FLAC, MP3, MP4/M4A, Ogg, WAV or WebM up to
  25 MB, recognised by its bytes; `model`, `language`, `prompt`,
  `temperature`, `response_format` `json` or `text`, `user`) and returns
  `{text, usage}` or the transcript as `text/plain`; OpenAI and Azure
  OpenAI. `POST /api/inference/v1/audio/speech` takes `model`, `input` (up
  to 4,096 characters), `voice`, `instructions`, `speed` (0.25 to 4) and
  `response_format` (`mp3`, `opus`, `aac`, `flac`, `wav`, `pcm`) and
  returns the audio, its usage in `X-Gateway-Usage-*` headers; OpenAI,
  Azure OpenAI and Gemini speech models (their 24 kHz PCM returned raw or
  as WAV). A user message may carry `input_audio` parts (base64 WAV or
  MP3, up to 25 MB and 4 a request) where every deployment of the model
  name takes audio (`audio_input` on the chat capability, offered by
  default for OpenAI's audio models and Gemini), else
  `422 audio_input_unsupported`; OpenAI-shaped families get the part as
  sent, Gemini `inlineData`, and Anthropic and Bedrock never take it. New
  operations `transcription` and `speech`. Prices gain
  `audio_input_minor_per_token`, `audio_output_minor_per_token` (zero
  falls back to the plain input or output price), `minor_per_second` and
  `minor_per_character`; usage gains `audio_input_tokens`,
  `audio_output_tokens`, `audio_seconds` and `characters`. The gateway
  reads each clip's duration from the file (WAV, MP3, FLAC and Ogg
  exactly; MP4 and WebM bounded by size at 16 kbit/s) and holds 64 tokens
  a second, a transcript of 32 tokens a second plus 256, and speech of 16
  audio tokens a character plus 256. Traces keep each clip's format, size,
  duration and SHA-256, the transcript and the text spoken, never audio.
  Speech models priced by tokens are asked for OpenAI's event stream to
  learn their tokens (the client still gets one body); on Azure, a
  deployment priced by the character is taken for `tts-1` and sent the
  plain request, whatever it is named.
  Price overrides cannot replace prices with audio dimensions, and price
  sync leaves transcription and speech prices alone. New problem codes
  `audio_request_invalid`, `audio_options_unsupported` and
  `audio_input_unsupported`.

- **Realtime voice** (D-039). `GET /api/inference/v1/realtime?model=<alias>`
  upgrades to a WebSocket (HTTP/1.1, or HTTP/2 extended CONNECT; HTTP/3
  carries no WebSockets) relaying OpenAI's Realtime events to OpenAI and
  Azure OpenAI realtime deployments. Authenticate with an `inference` key
  as a bearer or, from a browser, with a single-use client secret from
  `POST /api/inference/v1/realtime/client_secrets` (`model`, `expires_in`
  10 to 600 seconds, `user`; returns `{value, expires_at, model}`) offered
  as the subprotocol `gateway-client-secret.<secret>` beside `realtime`.
  Secrets are stored as their SHA-256, bound to the key, alias and end
  user, and invalid once the key is revoked. A session is one request
  and one concurrent request against rate limits from open to close; each
  response is held before it starts (the output cap and the
  conversation's input so far, the hold growing by only what the
  conversation adds) and settled at the usage its `response.done`
  reports, audio tokens at their own prices. The
  gateway holds the session's `max_output_tokens` to the route's cap and
  refuses events that ask for more, tools where the route takes none,
  non-JSON events and events over 1 MiB with an `error` event; a budget
  that cannot hold the next response ends the session with an `error`
  event and close code 1008, and the route's longest session
  (`max_session_seconds`, default 30 minutes) with 1000; a peer that
  takes no frame for 5 seconds ends it. A response cut off by a disconnect
  settles as unknown. Traces keep transcripts and
  usage, never audio. New operation `realtime`, with the capability's
  `realtime` limits (`max_session_seconds`, `max_input_tokens`) and audio
  prices; realtime models are never offered automatically. New problem
  codes `realtime_unsupported`, `realtime_secret_invalid` and
  `realtime_request_invalid`.

- Every client library takes content parts: Rust `Message::user_parts`,
  Python `TextContentPart`/`ImageContentPart`, Go `UserParts`, Java
  `Message.userParts`, C `gw_chat_request_add_image_part` (and C++
  `Message::user_parts`), each with a helper that encodes image bytes; and image generation:
  Rust and Python `image_generations`, Go `ImageGenerations`, Java
  `imageGenerations`, C `gw_image_generations` (C++
  `Client::image_generations`), each decoding the returned images.
- Every client library speaks audio: Rust and Python
  `audio_transcriptions`/`audio_speech`, Go `AudioTranscriptions`/
  `AudioSpeech`, Java `audioTranscriptions`/`audioSpeech` (and async), C
  `gw_audio_transcriptions`/`gw_audio_speech` (C++
  `Client::audio_transcriptions`/`audio_speech`), with an `input_audio`
  chat part and the audio usage counters; conformance cases 30 to 35.
- Console: a deployment's `audio_input` setting and audio prices (per
  audio token, second or character) are edited on the catalog and shown
  on model cards; prices with audio dimensions cannot be overridden. The
  playground attaches WAV and MP3 clips to chat and has **Transcribe** and
  **Speak** modes, each with *Continue in code*; traces show audio
  metadata, transcripts and speech input, never audio.
- Every client library mints realtime client secrets and builds the
  connection: Rust and Python `realtime_client_secret`/`realtime_url`, Go
  `RealtimeClientSecret`/`RealtimeURL`, Java `realtimeClientSecret`/
  `realtimeUri`, C `gw_realtime_client_secret`/`gw_realtime_url` (C++
  `Client::realtime_client_secret`), with the subprotocols for a secret;
  each README shows a session with a common WebSocket library. Conformance
  cases 36 to 38.
- Console: realtime deployments' session length and per-response input
  bound are edited on the catalog and shown on deployment details and
  model cards. The playground has a **Voice** mode: it mints a client
  secret, talks over the microphone with server turn detection (or typed
  text), plays the replies and shows both sides' transcripts and each
  response's usage, with *Continue in code*. Traces show each realtime
  response's transcripts and usage.
- Console: a deployment's image generation sizes, qualities and prices
  are edited on the catalog and shown on model cards (which also show
  whether chat takes images). The playground attaches images to chat
  messages and has an **Images** mode, both with *Continue in code* in
  every language. Traces show image metadata.

### Breaking

- Rust client: `Message` has a new public field, `content_parts`. Code that
  builds `Message` with a struct literal, or destructures it without `..`,
  must add it; the constructors are unaffected.
- Java client: record patterns that list every component of `Usage` or
  `Message` must add the new `images` and `contentParts` components, and
  those of `Usage` and `ContentPart` the audio ones (`audioInputTokens`,
  `audioOutputTokens`, `audioSeconds`, `characters`, `inputAudio`).
- Python client: `Usage.quality` and `Usage.completeness` are typed
  `Optional[str]`, as a speech response may carry no usage headers.

### Changed

- `GATEWAY_INFERENCE_MAX_BODY_BYTES` defaults to 20 MiB (was 4 MiB), room
  for images. The bundled nginx proxy and the Helm chart's ingress accept
  bodies up to 65 MiB and leave the limits to the gateway.
- The bundled nginx proxy passes WebSocket upgrades on `/api/` and gives
  `/api/inference/v1/realtime` hour-long timeouts; the Helm chart's values
  note when to raise the ingress's. The gateway's TLS listener accepts
  HTTP/2 extended CONNECT.

## [2026.11.2] - 2026-11-30

### Security

- Updated `url` 2.5.8 to 2.5.9 in the Rust client's lockfile (RUSTSEC-2026-0592).

## [2026.11.1] - 2026-11-29

### Changed

- **Provider credentials are soft-deleted.** Deleting a stored provider
  credential now marks it deleted instead of removing the row (migration
  0160, applied on upgrade). A deleted credential is hidden from the admin API
  and the console and is never used for inference; the sealed secret is kept,
  so revoke the key with the provider as well. Setting the credential again
  brings it back with the new secret.

### Fixed

- `gwctl mcp` caps each message read from standard input at 8 MiB; before,
  a client that never sent a newline could grow the line without bound. An
  over-long line is answered with JSON-RPC error -32600 and a line that isn't
  UTF-8 with -32700; the next message is still read. (The HTTP `/api/mcp`
  route already refused bodies over 256 KiB.)
- Release workflow: the publish jobs use their environments without creating
  deployment records.

## [2026.11.0] - 2026-11-25

The first public release.

### Added

- **Inference API** (`/api/inference/v1/`, stable): chat completions,
  streaming chat (server-sent events with one terminal event), tool calling,
  embeddings, and batches (native Bedrock and Gemini batch jobs, or emulated
  for any deployment). Idempotency keys on every call, RFC 9457 problem
  details, and usage that says how it was counted (`exact`, `estimated`,
  `unknown`).
- **Providers**: Anthropic, OpenAI, Azure OpenAI and Azure AI Foundry, Google
  Gemini (Gemini API and Vertex AI / Agent Platform), AWS Bedrock, and
  OpenAI-compatible endpoints (on-premises or hosted). Keyless cloud
  connections (AWS role assumption, Azure app consent, Google service-account
  impersonation), encrypted stored API keys, optional AWS KMS envelope
  encryption, Bedrock model agreements accepted from the console, and model
  access guidance for all three clouds.
- **Routing**: an alias routed across weighted, prioritized deployments, with
  failover to the next deployment when one refuses a request, deployment
  health in the route editor, and a routing policy for the providers and
  locations an organization's requests may go to.
- **Budgets** for organizations, teams, service accounts, API keys and the
  end users of an app (monthly plans and purchased credits), with
  reservation-based accounting: each request reserves its largest expected
  cost before it is sent and settles at its actual cost (prompt-cache and
  cached-input prices included), with reconciliation items for outcomes the
  gateway cannot know. Budgets bound spend as it is settled; they are not a
  hard ceiling on what a provider can charge.
- **Rate limits** at every budget level (requests and tokens per minute,
  concurrency per plan), with optional leases for high request rates.
- **Catalog**: models, aliases and deployments in versioned releases with
  prices; master model records across providers with route proposals;
  discovery of what each provider account can call; daily price comparison
  with the Azure Retail Prices and AWS Price List APIs; model cards and
  provider data-handling facts with sources.
- **Tracing**: per-request timing, and encrypted request and response content
  (chat and embeddings) in an S3-compatible store when an organization turns
  it on. An optional ClickHouse analytics sink, off unless configured.
- **Admin console**: organizations, teams, members and invitations, local
  accounts and OIDC sign-in, service accounts and API keys, connections,
  catalog and models across providers, budgets and rate limits, end users,
  usage dashboard and batches, reports and exports to object storage,
  webhooks, notifications and audit, and a playground for chat and
  embeddings that compares models and continues in code for every client.
- **Operations**: `all-in-one`, `api`, `worker` and `data-plane` process
  profiles; PostgreSQL migrations; Prometheus metrics; TLS, HTTP/2 and HTTP/3
  listeners; IPv6; retention; backup and restore drill; `gateway doctor`;
  container images, a Helm chart (`oci://ghcr.io/qucelerate/charts/ai-gateway`)
  and a Docker Compose stack; the `gwctl` command-line tool and its MCP
  server; a load and resilience test harness.
- **Client libraries** for Rust, Python, Go, Java and C/C++, at the
  gateway's version (see `clients/*/CHANGELOG.md`): chat, streaming chat,
  tool calling, embeddings and batches.
- **Documentation** at <https://gateway.qucelerate.com>.
- **Releases**: container images and the chart signed with cosign
  (keyless), client artifacts signed with the project's key and carrying
  SLSA provenance; one tag publishes everything.

[Unreleased]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.28...main
[2026.12.28]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.27...v2026.12.28
[2026.12.27]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.26...v2026.12.27
[2026.12.26]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.25...v2026.12.26
[2026.12.25]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.24...v2026.12.25
[2026.12.24]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.23...v2026.12.24
[2026.12.23]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.22...v2026.12.23
[2026.12.22]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.21...v2026.12.22
[2026.12.21]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.20...v2026.12.21
[2026.12.20]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.19...v2026.12.20
[2026.12.19]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.18...v2026.12.19
[2026.12.18]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.17...v2026.12.18
[2026.12.17]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.16...v2026.12.17
[2026.12.16]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.15...v2026.12.16
[2026.12.15]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.14...v2026.12.15
[2026.12.14]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.13...v2026.12.14
[2026.12.13]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.12...v2026.12.13
[2026.12.12]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.11...v2026.12.12
[2026.12.11]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.10...v2026.12.11
[2026.12.10]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.9...v2026.12.10
[2026.12.9]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.8...v2026.12.9
[2026.12.8]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.7...v2026.12.8
[2026.12.7]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.6...v2026.12.7
[2026.12.6]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.5...v2026.12.6
[2026.12.5]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.4...v2026.12.5
[2026.12.4]: https://github.com/qucelerate/ai-gateway/compare/v2026.12.3...v2026.12.4
[2026.12.3]: https://github.com/qucelerate/ai-gateway/releases/tag/v2026.12.3
[2026.12.2]: https://github.com/qucelerate/ai-gateway/releases/tag/v2026.12.2
[2026.12.1]: https://github.com/qucelerate/ai-gateway/releases/tag/v2026.12.1
[2026.12.0]: https://github.com/qucelerate/ai-gateway/releases/tag/v2026.12.0
[2026.11.2]: https://github.com/qucelerate/ai-gateway/releases/tag/v2026.11.2
[2026.11.1]: https://github.com/qucelerate/ai-gateway/releases/tag/v2026.11.1
[2026.11.0]: https://github.com/qucelerate/ai-gateway/releases/tag/v2026.11.0