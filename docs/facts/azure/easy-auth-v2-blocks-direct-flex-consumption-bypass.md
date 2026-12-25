---
name: Easy Auth v2 with APIM managed identity blocks direct Flex Consumption bypass
description: Service-tag IP restrictions failed with APIM Consumption, whereas Easy Auth v2 blocked direct requests with 401 before the custom handler ran.
type: gotcha
verified: 2026-12-25
---

## The fact

On Azure Functions Flex Consumption behind APIM Consumption, direct requests to the Function App default URL (`https://<func>.azurewebsites.net/mcp`) return `200 OK` unless locked down.

Candidate lockdown mechanisms tested on `northeurope`:

1. **IP / service-tag access restrictions:** APIM Consumption exposes no static outbound IP (`publicIpAddresses: null`, `outboundPublicIpAddresses: null`). Setting `default-action: Deny` with an `Allow` rule for the `ApiManagement.NorthEurope` service tag blocked direct requests (`403 Ip Forbidden`) **and also blocked APIM Consumption itself** (`403 Ip Forbidden`, `x-ms-forbidden-ip: 20.105.119.106`).
2. **Easy Auth v2 (`authsettingsV2`) + APIM `<authentication-managed-identity>` (works):**
   - Function App `authsettingsV2`: `platform.enabled: true`, `globalValidation.requireAuthentication: true`, `unauthenticatedClientAction: Return401`, Entra ID v2 issuer (`https://login.microsoftonline.com/<tenant>/v2.0`), `allowedAudiences: ["<apiAppId>", "api://<apiAppId>"]`, and `defaultAuthorizationPolicy.allowedApplications: ["<apimMiAppId>"]`.
   - APIM policy: `<authentication-managed-identity resource="api://<apiAppId>" ignore-error="false" />`.
   - Direct `POST /mcp` and `GET /healthz` return `HTTP/1.1 401 Unauthorized`, `Content-Length: 0`, `WWW-Authenticate: Bearer realm="<func>.azurewebsites.net"`, `x-ms-middleware-request-id: ...`, blocking unauthenticated bypass before the custom handler runs.
   - Requests through APIM return `200 OK` with `X-Ms-Client-Principal` and `X-Ms-Client-Principal-Id` populated.

Two ordering/propagation gotchas apply when pairing this with `<validate-jwt>`:

- On `/mcp`, `<validate-jwt>` must run **before** `<authentication-managed-identity>` in `<inbound>`, or the managed identity token overwrites the caller's `Authorization` header before JWT validation runs.
- When `appRoleAssignmentRequired: true` is set on the target Enterprise App, assigning the APIM managed identity service principal to the default role (`00000000-0000-0000-0000-000000000000`) initially returned `AADSTS501051` and succeeded after Entra propagation with no custom app role needed.

## Why it matters

IP-based access restrictions cannot reliably lock down a Flex Consumption Function App behind APIM Consumption because Consumption has no dedicated outbound IP and the regional `ApiManagement` service tag blocked the gateway's observed IP. Easy Auth v2 with `allowedApplications` isolates the backend to the specific APIM managed identity.

## How this was verified

2026-12-25, on a throwaway Flex Consumption Function App (`func-skills-spike-8om902`, `northeurope`) behind APIM Consumption (`apim-skills-spike-8om902`):

```bash
curl -sS -D - -X POST "https://func-skills-spike-8om902.azurewebsites.net/mcp"
# Baseline: HTTP/1.1 200 OK
# After access restriction Deny + ApiManagement.NorthEurope:
#   direct: HTTP/1.1 403 Ip Forbidden (x-ms-forbidden-ip: 87.116.164.225)
#   via APIM /healthz: HTTP/1.1 403 Ip Forbidden (x-ms-forbidden-ip: 20.105.119.106)
# After authsettingsV2 Return401 + APIM managed identity:
#   direct POST /mcp: HTTP/1.1 401 Unauthorized (Content-Length: 0, x-ms-middleware-request-id: ...)
#   direct GET /healthz: HTTP/1.1 401 Unauthorized
#   via APIM /healthz: HTTP/1.1 200 OK
```

`Microsoft.Network` had to be registered before adding the service-tag rule (`SubscriptionNotRegistered` otherwise).
