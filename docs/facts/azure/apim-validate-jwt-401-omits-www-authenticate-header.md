---
name: APIM validate-jwt answers 401 without WWW-Authenticate and Claude Code and Copilot CLI still log in
description: What clients receive from APIM on /mcp before login, and which MCP clients completed Entra discovery and auth against it.
type: gotcha
verified: 2026-12-25
---

## The fact

APIM Consumption's `<validate-jwt>` policy answers `401` itself before calling the Function App, and omits `WWW-Authenticate` entirely:

- No token (`POST /mcp`): `HTTP/1.1 401 Unauthorized`, `Content-Type: application/json`, body `{ "statusCode": 401, "message": "Unauthorized" }`, **no `WWW-Authenticate` header**.
- Malformed token (`Authorization: Bearer abc.def.ghi` on `POST /mcp`): same `401` status, headers, and body, **no `WWW-Authenticate` header**.
- Unlisted path (`GET /nope`): `HTTP/1.1 404 Resource Not Found`, `Content-Type: application/json`, body `{ "statusCode": 404, "message": "Resource not found" }`.

*(Unlike AWS API Gateway's JWT authorizer, which sends `www-authenticate: Bearer` — see [the AWS fact](../aws-lambda/api-gateway-jwt-authorizer-401-sends-www-authenticate-without-resource-metadata.md).)*

MCP client results against the live APIM endpoint (`https://apim-skills-spike-8om902.azure-api.net/mcp`, public client ID `6e47a2ff-c6a1-4b45-b52d-4a74d29b3bdc`, echo stub returning JSON rather than MCP JSON-RPC):

- **Claude Code `2.1.358` — PASS (login discovery & auth):** Discovered `/.well-known/oauth-protected-resource` with no `WWW-Authenticate` header on `401`, completed browser login and `/oauth/token`, and passed APIM `<validate-jwt>` + `<authentication-managed-identity>` to reach the stub. Reported: `"Got new credentials, but couldn't reconnect to azure-spike: [ { code : invalid_union , ... expected \"2.0\" ... path : [ jsonrpc ] ... }]"`.
- **GitHub Copilot CLI `1.0.112` — PASS (login discovery & auth):** Authenticated past APIM and failed only on the echo stub's non-JSON-RPC response. Reported: `"authenticated but failed to reconnect: Error: MPC server \"azure-skills\" failed to reconnect: failed to initialize MCP client: connection closed: initialize response"`.
- **VS Code `1.149.0` — Skipped / not verified:** Hung after inserting configuration; not verified during the spike.
- **Token refresh:** Not exercised during the spike (access tokens expire in ~1 h and the echo stub does not serve MCP).

## Why it matters

APIM's default `validate-jwt` response sends no `WWW-Authenticate` header, yet Claude Code and GitHub Copilot CLI still discover login through `/.well-known/oauth-protected-resource`. Both VS Code `1.149.0` login and token refresh still need verification against the real MCP server in Slice 3/4.

## How this was verified

2026-12-25, against `https://apim-skills-spike-8om902.azure-api.net`:

```bash
curl -sS -D - -X POST "https://apim-skills-spike-8om902.azure-api.net/mcp"
curl -sS -D - -X POST "https://apim-skills-spike-8om902.azure-api.net/mcp" -H "Authorization: Bearer abc.def.ghi"
curl -sS -D - "https://apim-skills-spike-8om902.azure-api.net/nope"
```

Interactive browser logins for Claude Code (`2.1.358`, callback port `33418`) and GitHub Copilot CLI (`1.0.112`) run by the user against the same live endpoint.
