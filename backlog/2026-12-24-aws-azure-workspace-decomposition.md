# Support AWS and Azure: common core library and two binaries — decomposition

Parent issue: [#85](https://github.com/tmnd1991/serverless-skills/issues/85)

## Goal

Support both AWS (Lambda, API Gateway, S3) and public Azure (Functions Flex Consumption custom handler, API Management `validate-jwt`, Blob Storage) from a single Cargo workspace with a cloud-agnostic core library and two purpose-built binaries, while keeping all existing AWS environment variables, Terraform variables, and resource addresses unchanged.

**Done when:** AWS and Azure both build and deploy from one Cargo workspace with a cloud-free core library, Azure passes the gateway-bypass, `Host`, cold-start, and client-login checks, both Terraform stacks validate cleanly, CI gates cover both targets, and `docs/`, `ARCHITECTURE.md`, ADRs, and `site/` document both deployments.

## Decomposition rules

- **Source:** developer answer on 2026-12-24 (not saved to `agent-instructions/VERSION_CONTROL.md`)
- **Strategy:** stacked PRs (each slice branches from the previous slice's branch; PRs merge in order into `main`)
- **Slicing axis:** vertical slices
- **Size limit:** none

## Decisions locked for this decomposition

- **Azure compute:** Azure Functions Flex Consumption (custom handler)
- **Azure auth:** Azure API Management (APIM) with `validate-jwt` policy
- **AWS compatibility:** Existing AWS environment variables, Terraform variables, and resource addresses must stay unchanged

## Current state

Today the repository is a single crate (`skills-server`, `Cargo.toml`) structured as a library (`src/lib.rs`) plus a thin binary (`src/main.rs`). AWS coupling lives in four places:

- `src/source.rs` mixes the `SkillSource` and `Discovery` traits and safe tarball unpacking (`unpack`) with `S3Source` and `S3Prefix`; `src/lib.rs` re-exports `S3Source` and `S3Prefix`.
- `src/caller.rs` hardcodes the Lambda Web Adapter header `x-amzn-request-context` and reads `authorizer.jwt.claims`.
- `src/bundle.rs` hardcodes `MAX_BUNDLE_BYTES = 4_500_000` from the Lambda 6 MB buffered proxy response limit.
- `src/main.rs` mixes shared settings parsing (`entra_from_env`, `bundle_from_env`, `archives_from_env`, `parse_list`, `env_u64`, `env_nonempty`, `shutdown_signal`) with Lambda checks (`AWS_LAMBDA_FUNCTION_NAME`, `AWS_LAMBDA_FUNCTION_MEMORY_SIZE`, `/tmp/skills`).

Build, deploy, and CI assume one target:

- `scripts/build.sh` runs `cargo lambda build --release --arm64 --bin skills-server` and bundles `lambda/bootstrap`.
- `scripts/deploy.sh` runs `scripts/build.sh` and `terraform -chdir=terraform apply`.
- `scripts/check-full.sh` runs `scripts/check.sh`, `cargo machete`, `cargo deny check`, and `terraform` fmt/validate on `terraform/` and `terraform/bootstrap/`.
- `.github/workflows/check.yml` watches root `src`, `tests`, `skills`, `schemas`, `scripts`, `terraform`, `lambda`, `build.rs`, `shell.nix`, `*.toml`, `Cargo.lock`, `.github/workflows/check.yml`.
- `.github/workflows/deploy.yml` deploys AWS from `main` via `scripts/deploy.sh --no-skills`.

## Slices

| # | Slice | Depends on | Branch | Base | PR target | Issue | Done |
|---|---|---|---|---|---|---|---|
| 1 | Split crate into core library and AWS binary | — | `refactor/workspace-core-aws` | `main` | `main` | [#88](https://github.com/tmnd1991/serverless-skills/issues/88) | [ ] |
| 2 | Validate Azure Functions Flex and APIM spike | 1 | `docs/azure-spike-facts` | `refactor/workspace-core-aws` | `refactor/workspace-core-aws` | [#89](https://github.com/tmnd1991/serverless-skills/issues/89) | [ ] |
| 3 | Add Azure binary with Blob Storage source | 2 | `feat/azure-binary` | `docs/azure-spike-facts` | `docs/azure-spike-facts` | [#90](https://github.com/tmnd1991/serverless-skills/issues/90) | [ ] |
| 4 | Add Azure Terraform stack with APIM and Flex | 3 | `feat/azure-terraform` | `feat/azure-binary` | `feat/azure-binary` | [#91](https://github.com/tmnd1991/serverless-skills/issues/91) | [ ] |
| 5 | Extend build, deploy scripts, and CI for Azure | 4 | `ci/azure-build-and-deploy` | `feat/azure-terraform` | `feat/azure-terraform` | [#92](https://github.com/tmnd1991/serverless-skills/issues/92) | [ ] |
| 6 | Document multi-cloud AWS and Azure setup | 5 | `docs/multi-cloud-aws-azure` | `ci/azure-build-and-deploy` | `ci/azure-build-and-deploy` | [#93](https://github.com/tmnd1991/serverless-skills/issues/93) | [ ] |

### Slice 1 — Split crate into core library and AWS binary

**Goal:** Convert the repository into a Cargo workspace with a cloud-agnostic core library crate (no AWS SDK dependencies) and an AWS binary crate whose behaviour, binary name, environment variables, and Lambda packaging are unchanged.

**Scope:** `Cargo.toml`, `crates/core/` (new: `src/lib.rs`, `bundle.rs` with configurable max bundle bytes, `caller.rs` with pluggable caller extractor, `catalog.rs`, `entra.rs`, `filter.rs`, `http.rs`, `keys.rs`, `oauth.rs`, `refresh.rs`, `skillset.rs`, `source.rs` traits + `unpack`, `validate.rs`, shared env helpers, `build.rs`, `schemas/`), `crates/aws/` (new: `S3Source`, `S3Prefix`, `x-amzn-request-context` caller extractor, Lambda env checks & `main.rs`), `scripts/build.sh`, `scripts/check.sh`, `scripts/check-full.sh`, `.github/workflows/check.yml`, `tests/`. Public library contract changes (**internal crate split**; AWS CLI/env/HTTP/Terraform contracts unchanged).

**Leaves the target working because:** The AWS binary (`skills-server`) keeps the exact same env vars, routes, headers, `lambda/bootstrap`, `dist/` layout, and Terraform configuration; `scripts/check-full.sh` and `scripts/build.sh` continue to pass.

**Draft acceptance criteria:**

- AC-1.1: **Given** the workspace `Cargo.toml` **When** inspecting the core library crate's dependencies **Then** no `aws-config` or `aws-sdk-s3` dependency is present in the core crate.
- AC-1.2: **Given** existing AWS environment variables and `tests/` suites **When** running `scripts/check-full.sh` **Then** all tests, clippy lints, `cargo machete`, `cargo deny`, and Terraform checks pass.
- AC-1.3: **Given** `scripts/build.sh` runs in `nix-shell` **When** building the AWS binary **Then** `dist/bootstrap` and arm64 `dist/skills-server` are produced with the same layout as before.
- AC-1.4: **Given** `src/caller.rs` and `src/bundle.rs` in core **When** AWS constructs the router **Then** it supplies the `x-amzn-request-context` caller extractor and the 4,500,000-byte Lambda bundle limit explicitly.

### Slice 2 — Validate Azure Functions Flex and APIM spike

**Goal:** Verify the four blocking Azure risks from issue #85 on a real throwaway deployment (gateway bypass, `Host` header preservation, cold-start latency vs the 30 s startup cap, and MCP client login/refresh against APIM `401` responses) and record the findings as verified facts.

**Scope:** Throwaway spike script/config (not merged as production Terraform), verified facts under `docs/facts/azure/` (with `docs/facts/README.md` index update). No runtime behaviour change to AWS.

**Leaves the target working because:** Only verified documentation facts are added; no production code or infrastructure is changed.

**Draft acceptance criteria:**

- AC-2.1: **Given** a Functions Flex Consumption custom handler behind APIM Consumption **When** sending a direct request to the Function App default URL **Then** the tested lockdown mechanism is documented along with whether unauthenticated bypass is blocked.
- AC-2.2: **Given** APIM forwarding to the handler **When** requesting OAuth metadata and `bundle://<name>` **Then** the policy required to preserve the public `Host` and scheme is recorded and verified.
- AC-2.3: **Given** cold instances of APIM Consumption and Flex Consumption **When** measuring cold-start latency **Then** observed startup time is recorded and confirmed against the 30 s custom-handler limit.
- AC-2.4: **Given** Claude Code, GitHub Copilot CLI, and VS Code **When** authenticating and refreshing against APIM `401` responses **Then** each client's result is recorded in `docs/facts/azure/`.

### Slice 3 — Add Azure binary with Blob Storage source

**Goal:** Add the Azure binary crate implementing `SkillSource` and `Discovery` against Azure Blob Storage, APIM caller identity extraction, Azure environment configuration (including Key Vault-injected `BUNDLE_SIGNING_KEY` and `FUNCTIONS_CUSTOMHANDLER_PORT`), and the custom-handler `host.json` entry point.

**Scope:** `Cargo.toml` (workspace member), `crates/azure/` (new: Blob `SkillSource` and `Discovery`, APIM caller extractor, Azure env settings parsing, `main.rs`, unit/integration tests), `host.json` (Azure Functions custom handler config), `deny.toml` (if new licenses/deps require entries).

**Leaves the target working because:** `crates/azure` is an independent workspace member; the AWS binary, scripts, and Terraform are untouched and `scripts/check-full.sh` stays green.

**Draft acceptance criteria:**

- AC-3.1: **Given** a Blob Storage URI or prefix configuration **When** `BlobSource::fetch` or `BlobPrefix::list` runs against a fake/stub HTTP endpoint **Then** it handles conditional `If-None-Match` (`304`), unpacks safely via core `unpack`, enforces `max_bytes`, and lists only `*.tar.gz` directly under the prefix.
- AC-3.2: **Given** APIM request headers configured for caller identity **When** a request enters `/mcp` **Then** the caller extractor populates `Caller` (`sub`, `oid`, `username`) for usage logs and falls back to unknown when headers are missing or malformed.
- AC-3.3: **Given** Azure environment variables (`FUNCTIONS_CUSTOMHANDLER_PORT`, `BUNDLE_SIGNING_KEY`, Entra vars, Blob vars) **When** starting the Azure binary **Then** it refuses to start without a valid auth-guard mode, requires no launcher script, and binds the configured custom-handler port.
- AC-3.4: **Given** the full workspace **When** running `cargo test --workspace`, `cargo clippy --workspace`, `cargo machete`, and `cargo deny check` **Then** all checks pass.

### Slice 4 — Add Azure Terraform stack with APIM and Flex

**Goal:** Add a standalone `terraform-azure/` stack provisioning Blob Storage (private, versioned), Key Vault (bundle signing key), Functions Flex Consumption (running the custom handler), and APIM (`validate-jwt` policy, Entra scope check, `Host` preservation, and the gateway-bypass lockdown validated in Slice 2).

**Scope:** `terraform-azure/` (new: `versions.tf`, `variables.tf`, `main.tf`, `apim.tf`, `outputs.tf`, `terraform.tfvars.example`, `azurerm.tfbackend.example`, APIM policy XML). Existing `terraform/` is untouched.

**Leaves the target working because:** `terraform-azure/` is an isolated root module with its own state and providers; existing AWS Terraform variables and resource addresses are completely unchanged.

**Draft acceptance criteria:**

- AC-4.1: **Given** `terraform-azure/` **When** running `terraform fmt -check -recursive terraform-azure` and `terraform -chdir=terraform-azure init -backend=false && terraform -chdir=terraform-azure validate` **Then** both succeed cleanly.
- AC-4.2: **Given** the APIM policy configuration **When** inspecting the `/mcp` operation policy **Then** it validates JWT signature, `iss`, `aud`, `exp`, `nbf`, and the required Entra `scp` claim before forwarding, and preserves the public `Host` for OAuth/bundle URLs.
- AC-4.3: **Given** the Function App configuration **When** inspecting its network/auth settings **Then** it applies the bypass-prevention mechanism verified in Slice 2 and injects `BUNDLE_SIGNING_KEY` via a Key Vault reference.
- AC-4.4: **Given** the existing `terraform/` directory **When** diffing this PR **Then** zero files under `terraform/` are modified.

### Slice 5 — Extend build, deploy scripts, and CI for Azure

**Goal:** Build the Azure binary for `x86_64`, add an Azure deploy script, and update `scripts/check-full.sh` and GitHub Actions workflows so both AWS and Azure are validated and deployable from CI.

**Scope:** `scripts/build-azure.sh` (or `--target` flag on `scripts/build.sh` preserving default AWS behaviour), `scripts/deploy-azure.sh`, `scripts/check-full.sh` (include `terraform-azure`), `.github/workflows/check.yml` (watch `crates/` and `terraform-azure/`), `.github/workflows/deploy-azure.yml` (gated on a production Azure environment via OIDC), `shell.nix` (if x86_64 target/tooling is needed).

**Leaves the target working because:** Existing AWS `scripts/build.sh`, `scripts/deploy.sh`, and `.github/workflows/deploy.yml` retain their exact interfaces and behaviour.

**Draft acceptance criteria:**

- AC-5.1: **Given** `nix-shell` **When** running the Azure build script **Then** it compiles the Azure binary for `x86_64` and packages it with `host.json` into a deployable artifact without overwriting AWS `dist/` output unintentionally.
- AC-5.2: **Given** `scripts/check-full.sh` **When** run on this branch **Then** it runs workspace Rust checks, `cargo machete`, `cargo deny`, and validates `terraform/`, `terraform/bootstrap/`, and `terraform-azure/`.
- AC-5.3: **Given** `.github/workflows/check.yml` **When** a PR touches `crates/` or `terraform-azure/` **Then** the change filter triggers `check-full`.
- AC-5.4: **Given** `.github/workflows/deploy-azure.yml` **When** inspecting the workflow **Then** it uses OIDC credentials, waits for the Azure environment approval, and never touches AWS state or resources.

### Slice 6 — Document multi-cloud AWS and Azure setup

**Goal:** Update architecture docs, ADRs, operations docs, and the website (including inline SVG diagrams) to reflect the dual AWS/Azure workspace and deployment options, and archive this decomposition doc to `backlog/done/`.

**Scope:** `docs/ARCHITECTURE.md` (multi-cloud Level 1/2/3/Deployment/Security diagrams and text), `docs/documents/architecture/adr/` (ADR for workspace split and ADR for Azure Functions Flex + APIM), `docs/documents/operations/` (Azure deploy & config docs), `README.md`, `site/index.html`, `site/get-started.html`, `site/skillsets.html`, `site/assets/site.js` (inline SVG diagrams per `AGENTS.md`), `backlog/done/2026-12-24-aws-azure-workspace-decomposition.md`.

**Leaves the target working because:** Documentation and website updates only; all code and Terraform remain green and verified.

**Draft acceptance criteria:**

- AC-6.1: **Given** `docs/ARCHITECTURE.md` and new ADRs **When** reviewed **Then** both AWS and Azure architectures, auth/gateway flows, and trade-offs are documented with Mermaid diagrams.
- AC-6.2: **Given** `site/` **When** rendering `index.html`, `get-started.html`, and `skillsets.html` **Then** the AWS and Azure flows match `docs/` and use inline SVG (`figure.diagram`, `.dg-*` classes) with no broken layout.
- AC-6.3: **Given** this decomposition doc **When** Slice 6 merges **Then** all rows are checked and the file lives in `backlog/done/`.

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| `/mcp` left unauthenticated via Function App direct URL bypass on APIM Consumption | Med | High | Spike in Slice 2 verifies lockdown mechanism (managed identity / Easy Auth / network restriction) before Slice 3/4 commit to production design. |
| APIM rewrites `Host`, breaking OAuth discovery and signed bundle URLs | High | High | Spike in Slice 2 verifies the exact APIM policy and custom-domain requirement; Slice 4 enforces it in Terraform. |
| APIM Consumption + Functions Flex cold starts exceed the 30 s startup cap | Med | Med | Measured in Slice 2; if exceeded, pause and switch compute/tier before Slice 3. |
| MCP clients (Claude Code, Copilot CLI, VS Code) fail login or refresh against APIM `401` responses | Med | High | Tested in Slice 2 and recorded in `docs/facts/azure/`. |
| Maintaining two Terraform stacks, auth flows, and deploy pipelines doubles future change cost | High | Med | Keep shared logic in `crates/core` with zero cloud SDK deps; require dual-target checks in `check-full.sh`. |
| APIM Consumption lacks keyless rate limiting equivalent to API Gateway's 50 rps limit | High | Low | Document limitation and mitigation options in `ARCHITECTURE.md` (Slice 6). |

## Out of scope

- Azure Stack Hub (on-premises)
- Container Apps or built-in App Service Easy Auth as the primary target (unless Slice 2 spike disproves Flex + APIM)
- Renaming or migrating existing AWS environment variables, Terraform variables, or Terraform resource addresses
- Changing the MCP protocol contract or `?skills=` / `skillset.yaml` behaviour
