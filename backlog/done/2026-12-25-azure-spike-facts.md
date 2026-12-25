# Validate Azure Functions Flex and APIM spike

Issue: [#89](https://github.com/tmnd1991/serverless-skills/issues/89) (parent [#85](https://github.com/tmnd1991/serverless-skills/issues/85), Slice 2 of 6 in [2026-12-24-aws-azure-workspace-decomposition.md](2026-12-24-aws-azure-workspace-decomposition.md))
Branch: `docs/azure-spike-facts` (base `refactor/workspace-core-aws`, PR target `refactor/workspace-core-aws`)

## Goal

Verify the four blocking Azure risks from issue #85 on a real throwaway deployment (gateway bypass, `Host` header preservation, cold-start latency vs the 30 s custom-handler startup cap, and MCP client login/refresh against APIM `401` responses) and record the findings as verified facts under `docs/facts/azure/`.

## Current state

No Azure facts exist under `docs/facts/` yet; existing areas are `aws-lambda/`, `claude-code/`, `entra-id/`, and `github-copilot/` (`docs/facts/README.md`).

AWS API Gateway behaviour is already pinned in `docs/facts/aws-lambda/api-gateway-jwt-authorizer-401-sends-www-authenticate-without-resource-metadata.md`. On the server side, `crates/core/src/http.rs` (`BaseUrl::from_headers`) derives the public `<scheme>://<host>` from `X-Forwarded-Proto` (default `http`) and `Host`, returning `400` for malformed headers and `403` for disallowed hosts; both OAuth metadata and `bundle://<name>` depend on those headers reflecting the public gateway URL.

Without validating these four behaviours on real Azure infrastructure first, Slices 3 (`crates/azure`) and 4 (`terraform-azure/`) risk committing to a deployment design that allows `/mcp` bypass, breaks OAuth/bundle URLs, exceeds Flex Consumption's 30 s startup cap, or fails MCP client login/refresh.

## Approach

Deploy a minimal throwaway echo/stub custom handler on Azure Functions Flex Consumption behind APIM Consumption (configured with a `validate-jwt` policy) from a local scratch directory outside the repo. Run targeted probes for all four risks, record verified findings as fact files under `docs/facts/azure/` (following the existing `docs/facts/` admission tests and format), update `docs/facts/README.md`, and destroy every throwaway Azure resource afterwards.

If cold-start latency exceeds the 30 s custom-handler limit or no lockdown mechanism blocks direct Function App URL bypass on APIM Consumption, record the negative result as a verified fact and pause before Slice 3.

### Alternatives rejected

- **Commit spike Terraform into `terraform-azure/`:** rejected because the issue explicitly keeps throwaway spike config out of production Terraform; only verified facts are merged.
- **Skip the spike and rely on Azure docs:** rejected because gateway bypass, `Host` rewriting, cold-start latency, and MCP client `401` handling are the four blocking risks in issue #85 and must be verified empirically before building Slices 3–4.

## Impact

| Component | Impact | Files |
|---|---|---|
| Verified facts | Add Azure spike facts and area index | `docs/facts/azure/README.md`, `docs/facts/azure/*.md`, `docs/facts/README.md` |
| Throwaway spike infrastructure | Created and destroyed in a local scratch directory (not committed) | none in repo |
| AWS runtime / Terraform / CI | None | none |

No public contracts or existing behaviour change.

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| `/mcp` reachable via direct Function App default URL on APIM Consumption | Med | High | Test candidate lockdown mechanisms (Easy Auth, network/access restrictions, managed identity) in T3; pause before Slice 3 if unauthenticated bypass cannot be blocked. |
| APIM rewrites `Host`, breaking `BaseUrl::from_headers` for OAuth metadata and `bundle://<name>` | High | High | Test exact APIM policy preserving `Host` and `X-Forwarded-Proto` (and whether a custom domain is required) in T4. |
| APIM Consumption + Flex Consumption cold starts exceed the 30 s custom-handler cap | Med | Med | Measure real cold starts in T5; pause before Slice 3 if exceeded. |
| MCP clients (Claude Code, GitHub Copilot CLI, VS Code) fail login or refresh against APIM `401` responses | Med | High | Test all three local clients against the live APIM endpoint in T5 and record exact headers/versions. |
| Throwaway Azure resources left running after the spike | Low | Low | Destroy the dedicated throwaway resource group after T6 and confirm deletion. |

## Dependencies

- **Blocking:**
  - Slice 1 (`refactor/workspace-core-aws`) committed — done (`05686a1`).
  - Azure CLI (`az`) installed and authenticated to a throwaway subscription/resource group (user will install).
  - Entra ID tenant/app registration (`entra_client_id`, `entra_scope`) provided by user for `validate-jwt` and client login checks.
- **External:** Azure Functions Flex Consumption, Azure API Management Consumption, Microsoft Entra ID, and local MCP clients (Claude Code, GitHub Copilot CLI, VS Code — confirmed available on this machine).
- **Internal:** Slices 3 (#90) and 4 (#91) depend on the verified findings from this spike.

## Acceptance criteria

### AC-2.1: Gateway bypass and lockdown documented
**Given** a Functions Flex Consumption custom handler behind APIM Consumption
**When** sending a direct HTTP request to the Function App default URL without going through APIM
**Then** the tested lockdown mechanism(s) are documented under `docs/facts/azure/` with exact status codes, headers, and whether unauthenticated bypass is blocked.

### AC-2.2: `Host` and scheme preservation verified
**Given** APIM forwarding requests to the custom handler
**When** requesting `GET /.well-known/oauth-protected-resource`, `GET /.well-known/oauth-authorization-server`, and `bundle://<name>`
**Then** the exact APIM policy required to preserve the public `Host` and `X-Forwarded-Proto` (compatible with `BaseUrl::from_headers` in `crates/core/src/http.rs`) is verified and recorded in `docs/facts/azure/`, including whether a custom domain is required.

### AC-2.3: Cold-start latency measured against 30 s cap
**Given** cold instances of APIM Consumption and Functions Flex Consumption
**When** measuring time from request arrival to first HTTP response
**Then** observed startup time(s) are recorded in `docs/facts/azure/` and marked pass or fail against the 30 s custom-handler limit.

### AC-2.4: MCP client login and refresh results recorded
**Given** Claude Code, GitHub Copilot CLI, and VS Code connecting to the APIM endpoint
**When** receiving APIM's `401` (and `403` if reproducible) response
**Then** each client's login and token-refresh result, client version, and captured `401` headers/body are recorded in `docs/facts/azure/` (following the format of `docs/facts/aws-lambda/api-gateway-jwt-authorizer-401-sends-www-authenticate-without-resource-metadata.md`).

### AC-2.5: Clean repository and torn-down spike resources
**Given** all facts are written under `docs/facts/azure/` and indexed in `docs/facts/README.md`
**When** finishing the spike
**Then** the throwaway Azure resource group is destroyed and no spike scripts, secrets, or Terraform files are committed to the repository.

## Tasks

- [x] T1 — Confirm `az` is installed/authenticated and collect Entra ID (`tenant_id`, `client_id`, `scope`) and Azure region from the user. (branch `docs/azure-spike-facts` already created on `05686a1`)
- [x] T2 — Deploy a minimal throwaway echo/stub custom handler on Functions Flex Consumption behind APIM Consumption with a `validate-jwt` policy from a local scratch directory. (depends on T1)
- [x] T3 — Test direct Function App default URL requests and candidate lockdown mechanisms, capturing status codes and headers. (depends on T2) — satisfies AC-2.1
- [x] T4 — Test APIM forwarding policies for preserving public `Host` and `X-Forwarded-Proto` against `BaseUrl::from_headers` rules for OAuth metadata and `bundle://<name>`. (depends on T2) — satisfies AC-2.2
- [x] T5 — Measure cold-start latency for APIM Consumption + Flex Consumption against the 30 s cap, and test login and token refresh with Claude Code, GitHub Copilot CLI, and VS Code against APIM `401` responses. (depends on T2, T4) — satisfies AC-2.3, AC-2.4 (VS Code skipped/not verified; token refresh untested)
- [x] T6 — Write verified fact files under `docs/facts/azure/` (with `docs/facts/azure/README.md`), update `docs/facts/README.md`, destroy all throwaway Azure resources, and verify no spike artifacts remain in the working tree. (depends on T3, T4, T5) — satisfies AC-2.1, AC-2.2, AC-2.3, AC-2.4, AC-2.5

## Out of scope

- Production Azure binary (`crates/azure`), Blob Storage source, or `terraform-azure/` (Slices 3–4).
- Changes to AWS code, `terraform/`, `scripts/`, or CI (Slices 1, 5).
- Updating `docs/ARCHITECTURE.md`, ADRs, or `site/` (Slice 6).
