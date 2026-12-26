# Add Azure binary with Blob Storage source

Issue: [#90](https://github.com/tmnd1991/serverless-skills/issues/90) (parent [#85](https://github.com/tmnd1991/serverless-skills/issues/85), Slice 3 of 6 in [2026-12-24-aws-azure-workspace-decomposition.md](2026-12-24-aws-azure-workspace-decomposition.md))
Branch: `feat/azure-binary` (base `docs/azure-spike-facts`, PR target `docs/azure-spike-facts`)

## Goal

Add the `crates/azure` workspace member (`skills-server-azure`) implementing Azure Blob Storage `SkillSource` and `Discovery`, APIM caller identity extraction, `X-Forwarded-Host` handling verified in the Slice 2 spike, Azure Functions custom-handler environment parsing and auth guard, and custom-handler `host.json` configuration. Existing AWS code, scripts, and Terraform remain untouched.

## Current state

Slice 1 split the repository into a Cargo workspace (`Cargo.toml`, `resolver = "3"`) with two members:

- `crates/core` (`skills-server-core`): cloud-agnostic router, MCP handler, catalog, filter, skill set manifest, bundle signing, OAuth pass-through, `SkillSource`/`Discovery` traits, `CallerExtractor` trait, safe `unpack`, and pure `env` helpers (`bundle_from_env`, `entra_from_env`, `parse_list`, `env_u64`, `shutdown_signal`). It has no cloud SDK dependencies.
- `crates/aws` (`skills-server`): `S3Source`, `S3Prefix`, `LambdaCallerExtractor` (reading `x-amzn-request-context`), `MAX_BUNDLE_BYTES = 4_500_000`, and Lambda `main.rs` (`AWS_LAMBDA_FUNCTION_NAME`, `AWS_LAMBDA_FUNCTION_MEMORY_SIZE`, `/tmp/skills`).

Slice 2 verified the live Azure Functions Flex Consumption + APIM Consumption behaviour in `docs/facts/azure/`:

1. **Direct bypass lockdown** ([easy-auth-v2-blocks-direct-flex-consumption-bypass.md](../docs/facts/azure/easy-auth-v2-blocks-direct-flex-consumption-bypass.md)):
   Service-tag IP restrictions blocked APIM Consumption itself (`403 Ip Forbidden`). Easy Auth v2 (`authsettingsV2`, `Return401`, `allowedApplications: ["<apimMiAppId>"]`) paired with APIM `<authentication-managed-identity>` blocks direct `*.azurewebsites.net` requests with `401`. Crucially, `<validate-jwt>` must run before `<authentication-managed-identity>`, which **overwrites** the caller's `Authorization` header with the APIM managed identity token. As a result, `Authorization` and Easy Auth's `X-Ms-Client-Principal` represent APIM's managed identity, not the end user.
2. **Public `Host` preservation** ([apim-host-override-returns-404-from-flex-consumption.md](../docs/facts/azure/apim-host-override-returns-404-from-flex-consumption.md)):
   APIM rewrites `Host` to `<func>.azurewebsites.net`. Overriding `Host` to `<apim>.azure-api.net` returns `404 Site Not Found` without a custom domain. Setting `X-Forwarded-Host` and `X-Forwarded-Proto` with `exists-action="override"` keeps `Host` as `<func>.azurewebsites.net`, returns `200 OK`, and delivers the public host and scheme to the custom handler. `crates/core/src/http.rs` (`BaseUrl::from_headers`) reads only `X-Forwarded-Proto` and `Host`, and `rmcp` also checks `Host` on `/mcp`.
3. **Cold-start latency** ([flex-consumption-custom-handler-starts-under-30s.md](../docs/facts/azure/flex-consumption-custom-handler-starts-under-30s.md)):
   A `2.9 MB` static Go stub started well under the 30 s custom-handler cap (`0.278 s` warm, `0.855–1.063 s` post-deploy, `< 10 s` idle cold start). The production Rust binary should stay lean and be re-measured once deployed.
4. **APIM `401` responses** ([apim-validate-jwt-401-omits-www-authenticate-header.md](../docs/facts/azure/apim-validate-jwt-401-omits-www-authenticate-header.md)):
   APIM `<validate-jwt>` returns `401` with no `WWW-Authenticate` header. Claude Code `2.1.358` and GitHub Copilot CLI `1.0.112` both pass discovery via `/.well-known/oauth-protected-resource`. VS Code `1.149.0` login and ~1 h token refresh were not verified in the spike and remain to be tested against the real server in Slice 4.
5. **Regional availability** ([apim-consumption-westeurope-disallowed-for-new-customers.md](../docs/facts/azure/apim-consumption-westeurope-disallowed-for-new-customers.md)):
   APIM Consumption creation failed in `westeurope` and succeeded in `northeurope`. This affects Slice 4 (`terraform-azure/`), not Slice 3.

## Approach

Add `crates/azure` (`name = "skills-server-azure"`) to the workspace root `Cargo.toml` with focused modules (`lib.rs`, `blob.rs`, `caller.rs`, `forwarded_host.rs`, `main.rs`) and Azure Functions custom-handler config under `azure/` (`azure/host.json` and `azure/catchall/function.json`, mirroring `lambda/`). Leave `crates/core`, `crates/aws`, `scripts/`, and `terraform/` unchanged.

### 1. Blob Storage `SkillSource` and `Discovery` (`crates/azure/src/blob.rs`)

Use the official Azure SDK for Rust crates: `azure_storage_blob = "1.1.0"`, `azure_identity = "1.0.0"`, and `azure_core = "1.1.0"` (plus `futures` for pager iteration).

- **Auth (`BlobAuth` enum):**
  - `ManagedIdentity { client_id: Option<String> }` for Azure Functions: constructs `azure_identity::ManagedIdentityCredential` (supporting both system-assigned and user-assigned via `AZURE_CLIENT_ID`). `main.rs` verifies `IDENTITY_ENDPOINT` and `IDENTITY_HEADER` are present before constructing the credential, failing fast at startup instead of falling back or failing on first request.
  - `Anonymous` for local stub HTTP tests (`credential: None`). Never used in `Listen::AzureFunctions`; no SAS or shared-key auth mode.
- **`BlobSource`:** parses `https://<account>.blob.core.windows.net/<container>/<blob>` (and `http://` for local stub HTTP tests). Builds `BlobClient` with the chosen `BlobAuth`. Calls `download` with `BlobClientDownloadOptions { if_none_match: etag.map(Etag::from), .. }`. Maps HTTP `304` to `Fetched::Unchanged`. On `200`, reads the required `ETag` header and streams the response body through a blocking `BodyReader` into `tokio::task::spawn_blocking(|| unpack(reader, &dest, max_bytes))` (same streaming unpack pattern as `crates/aws/src/s3.rs`, no tarball buffered in memory).
- **`BlobPrefix`:** parses `https://<account>.blob.core.windows.net/<container>/<prefix>/` (appends trailing `/` if omitted, rejects empty or `/` prefix). Builds `BlobContainerClient` and lists blobs directly under the prefix with `delimiter="/"` via the SDK's hierarchy/list pager, filters entries with `skills_server_core::is_archive_key`, stops once `keys.len() > limit`, and returns sorted `BlobSource`s sharing the same endpoint and `BlobAuth`.
- Rejects non-2xx responses with context naming the blob URI and status code (never logging tokens or `IDENTITY_HEADER`).

### 2. APIM caller extractor (`crates/azure/src/caller.rs`)

Because `<authentication-managed-identity>` overwrites `Authorization` before the request reaches the custom handler, `ApimCallerExtractor` does **not** read `Authorization` or Easy Auth's `X-Ms-Client-Principal`. Instead it implements `CallerExtractor` by reading dedicated headers that APIM Slice 4 will inject after `<validate-jwt>` using `exists-action="override"`:

- `x-caller-sub` -> `Caller.sub`
- `x-caller-oid` -> `Caller.oid`
- `x-caller-username` -> `Caller.username`

Empty, missing, or non-UTF-8 values yield `None` (unknown caller), matching `LambdaCallerExtractor`.

### 3. `X-Forwarded-Host` middleware (`crates/azure/src/forwarded_host.rs`)

Wrap the router returned by `build_router` with an outer axum middleware **only** in `Listen::AzureFunctions` mode (not in `LoopbackUnauthenticated`):

- If `x-forwarded-host` appears more than once, return `400 Bad Request`.
- If a single `x-forwarded-host` header is present, overwrite `header::HOST` with its value before calling `next.run(req)`.
- If absent, leave `header::HOST` untouched (on `/mcp` and `/.well-known/*`, `Host` remains `<func>.azurewebsites.net`, which fails `MCP_ALLOWED_HOSTS=<apim>.azure-api.net` with `403` — fail closed; `/healthz` skips `require_base_url`).

Both `crates/core`'s `require_base_url` middleware (strict plain-host validation and `MCP_ALLOWED_HOSTS`) and `rmcp`'s own `Host` check on `/mcp` then validate the public APIM hostname, while `crates/core` stays untouched and AWS cannot be affected by a spoofed `X-Forwarded-Host`.

### 4. Binary entry point and configuration (`crates/azure/src/main.rs`)

Reuse `skills_server_core::env::{bundle_from_env, entra_from_env, env_u64, parse_list, shutdown_signal}` and pass `env_nonempty` (no `std::env::var` in library code).

- **Auth guard (`Listen` enum):**
  - `MCP_AUTH_DISABLED` (`1` or `true`): allowed only when `FUNCTIONS_CUSTOMHANDLER_PORT` is unset and `MCP_ALLOWED_HOSTS` is unset (`AllowedHosts::Loopback`). Binds `127.0.0.1:$PORT` (default `8080`).
  - `FUNCTIONS_CUSTOMHANDLER_PORT` set: `Listen::AzureFunctions`. Refuses `MCP_AUTH_DISABLED`. Parses port as `u16`. Binds `0.0.0.0:<port>`. Mounts `apply_forwarded_host`.
  - Neither set: refuses to start, naming `FUNCTIONS_CUSTOMHANDLER_PORT` and `MCP_AUTH_DISABLED`.
- **Signing key:** `bundle_from_env` reads `BUNDLE_SIGNING_KEY` (injected via Key Vault reference in Slice 4; no launcher script needed) and `BUNDLE_URL_TTL_SECS`.
- **Archives (`Archives` enum):**
  - Mutually exclusive blob vars: `SKILLS_BLOB_URI`, `SKILLS_BLOB_URIS`, `SKILLS_BLOB_PREFIX`.
  - Mutually exclusive dir vars: `SKILLS_DIR`, `SKILLS_DIRS` (default `./skills`).
  - Blob vars win over dir vars, mirroring `crates/aws/src/main.rs`.
  - `SKILLS_FETCH_TIMEOUT_SECS` (default `5`), `SKILLS_REFRESH_SECS` (default `60`), `SKILLS_REFRESH_WAIT_MS` (default `300`), `SKILLS_START_TIMEOUT_SECS` (default `8`).
  - In `Listen::AzureFunctions`, blob mode requires `IDENTITY_ENDPOINT` and `IDENTITY_HEADER` (fails fast at startup if absent — no silent anonymous fallback). `AZURE_CLIENT_ID` is optional for user-assigned managed identity.
  - `work_root`: `/tmp/skills` (writable on Linux Flex Consumption).
  - `refresh_secs == 0 && skills.pending_count() > 0` fails startup, matching AWS.
- **Limits (checked against global app maximums):**
  - App/core limits: `MAX_ARCHIVES = 16` (`crates/core/src/refresh.rs`), `TOKEN_BODY_LIMIT = 16 KiB` (`crates/core/src/oauth.rs`), and `rmcp` `skills-fs` per-skill limit of **16 MiB / 512 files** (`docs/documents/operations/skills-from-s3.md`). AWS sets `MAX_BUNDLE_BYTES = 4_500_000` solely because Lambda's buffered proxy response limit is 6 MB.
  - Azure platform caps: Flex Consumption HTTP response max is 100 MB, and APIM Consumption has no hard passthrough response cap (2 MiB applies only to policies that buffer/modify response bodies, which `/bundle/{name}` does not). Neither is lower than `rmcp`'s 16 MiB cap.
  - `MAX_BUNDLE_BYTES`: `16 * 1024 * 1024` (16 MiB), matching the app's `rmcp` per-skill limit (a gzipped tarball of a ≤16 MiB skill stays ≤16 MiB, well under Azure's 100 MB cap). AWS stays at `4_500_000`.
  - `max_skills_bytes`: `SKILLS_MAX_MB` if set; otherwise in `Listen::AzureFunctions`, 30% of 512 MiB (`153 MiB`, smallest Flex Consumption instance, matching AWS's 30% memory rule); unlimited locally.
- **Logging:** JSON on stdout via `tracing_subscriber` with `RUST_LOG` default `info,rmcp=warn`. Never log bearer tokens or `IDENTITY_HEADER`.

### 5. Custom handler config (`azure/host.json` and `azure/catchall/function.json`)

Placed under `azure/` to mirror `lambda/bootstrap`. Configures HTTP forwarding without the `/api` prefix so `/healthz`, `/version`, `/mcp`, `/bundle/{name}`, `/.well-known/*`, and `/oauth/*` route directly to `skills-server-azure`:

- `azure/host.json`: `"version": "2.0"`, `"extensions": { "http": { "routePrefix": "" } }`, `"customHandler": { "description": { "defaultExecutablePath": "skills-server-azure" }, "enableForwardingHttpRequest": true }`.
- `azure/catchall/function.json`: anonymous `httpTrigger` (auth is enforced by APIM + Easy Auth v2) with `"route": "{*route}"` and methods `get`, `post`, `put`, `delete`, `patch`, `options`, `head`.

### Alternatives rejected

- **Hand-rolled REST client (`reqwest` + `roxmltree` + manual `IDENTITY_ENDPOINT` token cache):** smaller binary and zero Azure SDK transitive deps, but rejected because the maintainer prefers the official `azure_storage_blob` + `azure_identity` crates (matching how `crates/aws` uses `aws-sdk-s3`).
- **Read `X-Forwarded-Host` directly in `crates/core/src/http.rs`:** risks allowing client-spoofed `X-Forwarded-Host` on AWS API Gateway (which does not strip/override it) unless gated by a new `AppConfig` flag. Putting `apply_forwarded_host` in `crates/azure` keeps `crates/core` unchanged and isolates the APIM behaviour to Azure.
- **Require `PUBLIC_BASE_URL` instead of `X-Forwarded-Host`:** adds a static config variable that must be pinned per deploy/custom domain, whereas APIM's `X-Forwarded-Host` override (verified in Slice 2) works with both `*.azure-api.net` and future custom domains.
- **Read caller claims from `Authorization` or `X-Ms-Client-Principal`:** both belong to APIM's managed identity after `<authentication-managed-identity>` runs, not the end user.

## Decisions locked

Locked (2026-12-25):

1. **Official Azure SDK:** use `azure_storage_blob = "1.1.0"`, `azure_identity = "1.0.0"`, and `azure_core = "1.1.0"`.
2. **Caller header contract for Slice 4:** `x-caller-sub`, `x-caller-oid`, `x-caller-username` (APIM sets them with `exists-action="override"` from validated JWT claims after `<validate-jwt>`).
3. **Config path:** place `host.json` and `catchall/function.json` under `azure/` (mirroring `lambda/bootstrap`).
4. **Limits:** checked against global app maximums (`MAX_ARCHIVES = 16`, `TOKEN_BODY_LIMIT = 16 KiB`, `rmcp` per-skill cap `16 MiB / 512 files`). Azure caps (100 MB Flex HTTP response, unlimited APIM passthrough) are above 16 MiB, so `MAX_BUNDLE_BYTES = 16 * 1024 * 1024` matches `rmcp` and `SKILLS_MAX_MB` defaults to `153` (30% of 512 MiB Flex minimum). AWS stays unchanged (`MAX_BUNDLE_BYTES = 4_500_000`, 30% of `AWS_LAMBDA_FUNCTION_MEMORY_SIZE`).
5. **Fail-fast managed identity:** missing `IDENTITY_ENDPOINT`/`IDENTITY_HEADER` fails startup in `Listen::AzureFunctions` blob mode; `BlobAuth::Anonymous` is for stub tests only (no SAS/key auth mode).

## Impact

| Component | Impact | Files |
|---|---|---|
| Workspace manifest | Add `"crates/azure"` to `[workspace].members` | `Cargo.toml`, `Cargo.lock` |
| Azure crate (`skills-server-azure`) | New workspace member: Blob `SkillSource`/`Discovery` (`azure_storage_blob` + `azure_identity`), `ApimCallerExtractor`, `apply_forwarded_host`, Azure `main.rs`, unit and integration tests | `crates/azure/Cargo.toml`, `crates/azure/src/{lib,blob,caller,forwarded_host,main}.rs`, `crates/azure/tests/{blob,usage_log}.rs` |
| Custom handler config | New Azure Functions custom handler config | `azure/host.json`, `azure/catchall/function.json` |
| Dependency policy | Only if `cargo deny check` flags a license/advisory/source on the Azure SDK transitive tree | `deny.toml` (only if needed) |
| AWS / core / Terraform / scripts | None | none |

Zero existing AWS contracts, env vars, HTTP routes, or Terraform files change.

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| APIM caller headers spoofed if Slice 4 omits `exists-action="override"` | Low | Med | Document `exists-action="override"` contract explicitly for Slice 4; headers affect usage logs only, not authorization. |
| Official Azure SDK (`azure_storage_blob`, `azure_identity`, `azure_core`) increases binary size, cold start, or triggers `cargo deny` warnings | Med | Med | Run `cargo deny check` and `cargo machete` in T7; re-measure real binary cold start once Slice 4 deploys (cap is 30 s). |
| `azure_storage_blob` 1.1.0 `list_blobs` / `download` options differ slightly from REST (e.g., delimiter handling or `304` error mapping) | Med | Low | Verify exact crate API and status-code mapping against stub HTTP tests in T2/T6. |
| VS Code `1.149.0` login and ~1 h token refresh remain unverified (skipped in Slice 2) | Med | Med | Track as an explicit verification gate in Slice 4 once APIM + real Rust MCP server are live. |

## Dependencies

- **Blocking:** Slice 1 (`refactor/workspace-core-aws`) and Slice 2 (`docs/azure-spike-facts`) — both committed on `docs/azure-spike-facts` (`332b4c6`).
- **External:** Nix toolchain (`shell.nix`), `cargo-deny`, `cargo-machete`, `terraform` (for `scripts/check-full.sh`).
- **Internal:** Slice 4 (`feat/azure-terraform`, #91) consumes the binary name (`skills-server-azure`), `host.json`/`catchall/function.json`, `x-caller-*` headers, `X-Forwarded-Host` policy, and `SKILLS_BLOB_*` / `BUNDLE_SIGNING_KEY` env vars defined here.

## Acceptance criteria

### AC-3.1: Blob `SkillSource` and `Discovery` work against a stub HTTP endpoint
**Given** `BlobSource` and `BlobPrefix` configured with `BlobAuth::Anonymous` against a local `axum` stub server
**When** running `fetch` and `list`
**Then** `fetch` sends `If-None-Match`, returns `Fetched::Unchanged` on `304`, unpacks safely via `skills_server_core::unpack` on `200`, enforces `max_bytes`, errors on missing `ETag` or non-2xx status, and `list` paginates across pages, returns only `*.tar.gz` directly under the prefix sorted ascending, and stops after `limit`.

### AC-3.2: Managed identity credential is wired explicitly and fails fast
**Given** `Listen::AzureFunctions` and a Blob URI/prefix configuration
**When** `IDENTITY_ENDPOINT` or `IDENTITY_HEADER` is missing
**Then** startup fails immediately with an error naming the missing variable (never falling back to anonymous access), and when present, `ManagedIdentityCredential` is configured (passing `AZURE_CLIENT_ID` when set).

### AC-3.3: APIM caller extractor populates `Caller` and falls back to unknown
**Given** requests entering `/mcp` on the router built with `ApimCallerExtractor`
**When** `x-caller-sub`, `x-caller-oid`, and `x-caller-username` are present, absent, or empty
**Then** `skill used` logs record the present values and omit absent/empty values (falling back to `Caller::default()`).

### AC-3.4: `X-Forwarded-Host` rewriting preserves public host only in Azure mode
**Given** the router wrapped with `apply_forwarded_host`
**When** APIM sends `Host: <func>.azurewebsites.net`, `X-Forwarded-Host: <apim>.azure-api.net`, and `X-Forwarded-Proto: https`
**Then** `/.well-known/oauth-protected-resource`, `/.well-known/oauth-authorization-server`, `bundle://<name>`, and `/mcp` all use `https://<apim>.azure-api.net`, multiple `X-Forwarded-Host` headers return `400`, disallowed hosts return `403`, and an absent `X-Forwarded-Host` with `Host: <func>.azurewebsites.net` fails `MCP_ALLOWED_HOSTS=<apim>.azure-api.net` with `403`.

### AC-3.5: Azure env guard, port binding, and `host.json` require no launcher script
**Given** Azure environment variables (`FUNCTIONS_CUSTOMHANDLER_PORT`, `BUNDLE_SIGNING_KEY`, `ENTRA_*`, `SKILLS_BLOB_*`, `IDENTITY_ENDPOINT`, `IDENTITY_HEADER`)
**When** parsing configuration in `main.rs`
**Then** it refuses to start without `FUNCTIONS_CUSTOMHANDLER_PORT` or `MCP_AUTH_DISABLED`, refuses `MCP_AUTH_DISABLED` when `FUNCTIONS_CUSTOMHANDLER_PORT` is set or `MCP_ALLOWED_HOSTS` is non-loopback, refuses blob mode on Azure without `IDENTITY_ENDPOINT`/`IDENTITY_HEADER`, enforces mutually exclusive `SKILLS_BLOB_*` / `SKILLS_DIR*` variables, reads `BUNDLE_SIGNING_KEY` directly, and binds `FUNCTIONS_CUSTOMHANDLER_PORT`. `host.json` sets `routePrefix: ""` and `enableForwardingHttpRequest: true` for `skills-server-azure`.

### AC-3.6: Full workspace gates pass with AWS untouched
**Given** the updated workspace on `feat/azure-binary`
**When** running `nix-shell --run scripts/check-full.sh`
**Then** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo machete`, `cargo deny check`, and Terraform fmt/validate all exit 0, and `git diff docs/azure-spike-facts -- crates/aws crates/core scripts terraform lambda` is empty.

## Tasks

- [x] T1 — Add `"crates/azure"` to workspace `Cargo.toml` and create `crates/azure/Cargo.toml` (`name = "skills-server-azure"`, depending on `skills-server-core`, `anyhow`, `axum`, `azure_core`, `azure_identity`, `azure_storage_blob`, `futures`, `serde_json`, `tokio`, `tracing`, `tracing-subscriber`; dev-deps `flate2`, `reqwest`, `tar`, `tempfile`). — satisfies AC-3.6
- [x] T2 — Implement `crates/azure/src/blob.rs` (`BlobAuth`, `BlobSource`, `BlobPrefix`, `BodyReader`, URI parsing) using `azure_storage_blob` and `azure_identity` with unit tests covering URI validation and `304`/error mapping. (depends on T1) — satisfies AC-3.1, AC-3.2
- [x] T3 — Implement `crates/azure/src/caller.rs` (`ApimCallerExtractor` reading `x-caller-sub`, `x-caller-oid`, `x-caller-username`) and `crates/azure/src/forwarded_host.rs` (`apply_forwarded_host` middleware), re-exported from `crates/azure/src/lib.rs`, with unit tests. (depends on T1) — satisfies AC-3.3, AC-3.4
- [x] T4 — Implement `crates/azure/src/main.rs` (`Listen`, `Archives`, `max_skills_bytes`, `MAX_BUNDLE_BYTES = 16 * 1024 * 1024`, `env_nonempty`, fail-fast `IDENTITY_ENDPOINT`/`IDENTITY_HEADER` check, router wiring with `apply_forwarded_host` only in `Listen::AzureFunctions`) with unit tests covering env parsing, auth guard, and mutual exclusion. (depends on T2, T3) — satisfies AC-3.2, AC-3.5
- [x] T5 — Add `azure/host.json` and `azure/catchall/function.json`. (depends on T1) — satisfies AC-3.5
- [x] T6 — Add integration tests: `crates/azure/tests/blob.rs` (stub `axum` Blob Storage testing `304`, `200` stream unpack, `max_bytes`, missing `ETag`, pagination, `is_archive_key`, `limit`) and `crates/azure/tests/usage_log.rs` (own binary, testing `skill used` log with `x-caller-*` headers plus `apply_forwarded_host` behaviour on OAuth metadata and `/mcp`). (depends on T2, T3, T4) — satisfies AC-3.1, AC-3.3, AC-3.4
- [x] T7 — Run `nix-shell --run scripts/check-full.sh`, update `deny.toml` only if required, and verify zero changes under `crates/core`, `crates/aws`, `scripts/`, `terraform/`, and `lambda/`. (depends on T4, T5, T6) — satisfies AC-3.6

## Out of scope

- Azure Terraform stack (`terraform-azure/`, APIM policies, Easy Auth v2, Key Vault references, `northeurope` default) — Slice 4 (#91).
- `x86_64` Azure build/deploy scripts and CI workflow updates — Slice 5 (#92).
- `docs/ARCHITECTURE.md`, ADRs, operations docs, and `site/` updates — Slice 6 (#93).
- Changes to `crates/core`, `crates/aws`, AWS env vars, AWS Terraform, or `lambda/bootstrap`.
- Re-testing VS Code `1.149.0` login and token refresh (deferred to Slice 4 live deployment).
