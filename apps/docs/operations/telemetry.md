---
description: "Anonymous usage telemetry: off by default, what one daily report contains, and how to turn it on or off."
---

# Telemetry

The gateway can send QuCelerate one small, anonymous report a day, so that we can count how many installations run it and which versions are in use. It is **off by default**: nothing is sent unless you turn it on, and the gateway works the same either way.

## Turning it on

Set `GATEWAY_TELEMETRY=true` on the processes that run the worker (`worker`, or `all-in-one`):

```sh
GATEWAY_TELEMETRY=true
```

With the Helm chart, add it to `env`:

```yaml
env:
  GATEWAY_TELEMETRY: "true"
```

The worker logs one line at startup saying that telemetry is on and where reports go. It then checks every hour and sends a report when none was sent in the last 24 hours. With several worker replicas, one of them sends it. A report that fails is retried at the next hourly check; failures are logged at debug level only and never affect the gateway.

To turn it off, remove the setting or set `GATEWAY_TELEMETRY=false` and restart the worker.

## What a report contains

Exactly these fields, and nothing else:

```json
{
  "schema": 1,
  "installation_id": "00000000-0000-4000-8000-000000000001",
  "installed_on": "2026-12-10",
  "version": "2026.12.13",
  "profile": "worker",
  "kubernetes": true,
  "organizations": "1-9",
  "requests_24h": "10k-100k"
}
```

| Field | What it is |
| --- | --- |
| `schema` | The report's format version. |
| `installation_id` | A random UUID the worker creates the first time telemetry is on and stores in the database (`gateway.telemetry_installation`). It is not derived from anything about you; it only tells one day's report from another installation's. |
| `installed_on` | The date (UTC) that id was created. |
| `version` | The gateway's version. |
| `profile` | `worker` or `all-in-one`: the profile of the process sending the report. |
| `kubernetes` | Whether that process runs in Kubernetes (`KUBERNETES_SERVICE_HOST` is set). |
| `organizations` | How many organizations the installation has, as a range: `0`, `1-9`, `10-99`, `100-999`, `1k-10k`, `10k-100k` or `100k+`. |
| `requests_24h` | How many inference requests it recorded in the last 24 hours, as the same ranges. |

A report never contains organization, team, user, end-user or key names or IDs, model or provider names, prompts or answers, prices or spend, host names, URLs or configuration. The gateway sends it over HTTPS, without cookies or credentials. The connection, like every connection over the internet, shows the sender's IP address to the receiving server; the receiver does not store it.

## Where reports go

To `https://telemetry.qucelerate.com/v1/reports` by default. `GATEWAY_TELEMETRY_URL` sends them elsewhere instead, for example to your own collector or through an egress proxy you run; it must be an `https://` URL without credentials, a query or a fragment, and it must resolve to public addresses. Reports are not sent through `HTTPS_PROXY`.

## Resetting the installation id

Delete the row and the worker creates a new id at its next report:

```sql
DELETE FROM gateway.telemetry_installation;
```
