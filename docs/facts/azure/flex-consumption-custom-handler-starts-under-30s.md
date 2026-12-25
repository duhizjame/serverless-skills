---
name: Flex Consumption custom handler starts well under the 30 s limit behind APIM Consumption
description: Observed warm, post-deploy, and idle cold-start timings for a static Go custom handler on Flex Consumption behind APIM Consumption.
type: reference
verified: 2026-12-25
---

## The fact

A minimal static Linux `amd64` Go custom handler (`2.9 MB` zip, `512 MB` instance memory, `enableForwardingHttpRequest: true`) on Azure Functions Flex Consumption behind APIM Consumption in `northeurope` passed the 30 s custom-handler startup cap:

| Scenario | Observed latency | `uptime_ms` / PID |
|---|---|---|
| Warm request (`GET /healthz`) | `0.278 s` (`time_total`) | `10106 ms`, PID `487` |
| First request post-deploy #1 (`GET /healthz`) | `1.063 s` (`time_starttransfer=1.061 s`) | `9717 ms`, PID `487` |
| First request post-deploy #2 (`GET /.well-known/oauth-protected-resource`) | `0.855 s` (`time_starttransfer=0.855 s`) | new instance |
| Idle cold start (`GET /healthz` at `18:55:35Z`) | `< 10 s` (command timeout; exact `time_total` not captured) | `865 ms`, PID `409` (`started_at: 2026-12-25T18:55:34.945Z`) |

## Why it matters

Startup time is not a blocker for running a compiled custom handler on Flex Consumption behind APIM Consumption. The production Rust binary (`crates/azure`) should still be re-measured once built if its size or initialization work differs significantly from the stub.

## How this was verified

2026-12-25, using `curl -w "time_starttransfer=%{time_starttransfer} time_total=%{time_total} http_code=%{http_code}\n"` against `https://apim-skills-spike-8om902.azure-api.net/healthz` and `/.well-known/oauth-protected-resource`.
