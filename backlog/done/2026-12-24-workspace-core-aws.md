# Split crate into core library and AWS binary

Issue: [#88](https://github.com/tmnd1991/serverless-skills/issues/88) (parent [#85](https://github.com/tmnd1991/serverless-skills/issues/85), Slice 1 of 6 in [2026-12-24-aws-azure-workspace-decomposition.md](2026-12-24-aws-azure-workspace-decomposition.md))
Branch: `refactor/workspace-core-aws` (base `main`, PR target `main`)

## Goal

Convert the repository into a Cargo workspace with a cloud-agnostic core library crate (`crates/core`, no AWS SDK dependencies) and an AWS binary crate (`crates/aws`, binary `skills-server`). Existing AWS environment variables, HTTP routes, headers, `lambda/bootstrap`, `dist/` layout, and Terraform configuration remain unchanged.

## Current state

The repository is a single crate (`skills-server`, root `Cargo.toml`) with a library (`src/lib.rs`) and binary (`src/main.rs`). Four places couple core logic to AWS:

- `src/source.rs` mixes `SkillSource`, `Discovery`, `Fetched`, `BoxFuture`, and safe tarball `unpack` with `S3Source` and `S3Prefix`; `src/lib.rs` re-exports the S3 types.
- `src/caller.rs` hardcodes `x-amzn-request-context` and reads `authorizer.jwt.claims`.
- `src/bundle.rs` hardcodes `MAX_BUNDLE_BYTES = 4_500_000` (Lambda 6 MB buffered proxy response limit).
- `src/main.rs` mixes shared env parsing (`entra_from_env`, `bundle_from_env`, `parse_list`, `env_u64`, `shutdown_signal`) with Lambda checks (`AWS_LAMBDA_FUNCTION_NAME`, `AWS_LAMBDA_FUNCTION_MEMORY_SIZE`, `/tmp/skills`, `SKILLS_S3_*`).

Build and CI assume a single root crate:

- `scripts/check.sh` runs `cargo clippy --all-targets -- -D warnings` and `cargo test` without `--workspace`.
- `scripts/build.sh` runs `cargo lambda build --release --arm64 --bin skills-server`.
- `.github/workflows/check.yml` watches `src`, `tests`, `build.rs`, `schemas` at the repo root, not `crates/`.

## Approach

Create a Cargo workspace at the repo root (`resolver = "3"`) with two members:

1. **`crates/core` (`skills-server-core`)**:
   - Moves `catalog.rs`, `entra.rs`, `filter.rs`, `http.rs`, `keys.rs`, `oauth.rs`, `refresh.rs`, `skillset.rs`, `validate.rs`, `lib.rs`, `build.rs`, and `schemas/skillset.v1.schema.json`.
   - `source.rs` keeps `BoxFuture`, `Fetched`, `SkillSource`, `Discovery`, `is_archive_key`, and `pub fn unpack` (removes `S3Source` and `S3Prefix`).
   - `caller.rs` defines public `Caller` and `pub trait CallerExtractor: Send + Sync + 'static` (`fn extract(&self, headers: &HeaderMap) -> Caller`); `record_caller` middleware takes the extractor from router state.
   - `bundle.rs` removes the hardcoded `MAX_BUNDLE_BYTES` constant; `oversized(set, max_bytes)` takes `max_bytes: u64`. `max_bundle_bytes: u64` is passed through `Limits`, `ArchiveConfig`, and `load_catalog`/`load_catalogs`.
   - New `env.rs` holds pure parsing helpers taking `var: impl Fn(&str) -> Option<String>` (`entra_from_env`, `bundle_from_env`, `parse_list`, `env_u64`, `DEFAULT_BUNDLE_URL_TTL_SECS`) plus `shutdown_signal`. It never calls `std::env::var`, keeping `RUST_GUIDELINES.md` intact.
   - Zero `aws-config` or `aws-sdk-s3` dependencies.

2. **`crates/aws` (`skills-server`)**:
   - Keeps package and binary name `skills-server` so `scripts/build.sh` and `target/lambda/skills-server/bootstrap` keep working unchanged.
   - `crates/aws/src/s3.rs` owns `S3Source` and `S3Prefix` (moved from `src/source.rs`, calling `skills_server_core::unpack`).
   - `crates/aws/src/caller.rs` owns `LambdaCallerExtractor` (reads `x-amzn-request-context` → `authorizer.jwt.claims`).
   - `crates/aws/src/main.rs` defines `const MAX_BUNDLE_BYTES: u64 = 4_500_000`, `Listen`, `Archives`, `max_skills_bytes`, and `env_nonempty`, and supplies `LambdaCallerExtractor` and `MAX_BUNDLE_BYTES` explicitly to `skills-server-core`.

3. **Tests**:
   - `tests/http.rs`, `tests/bundle.rs`, `tests/common/`, and `tests/fixtures/` move to `crates/core/tests/`.
   - `tests/usage_log.rs`, `tests/bootstrap.rs`, and `tests/deploy.rs` move to `crates/aws/tests/` (adjusting repo-root paths from `CARGO_MANIFEST_DIR` to `join("../..")`).

4. **Scripts and CI**:
   - `scripts/check.sh` passes `--workspace` to `cargo clippy` and `cargo test`.
   - `.github/workflows/check.yml` watches `crates` instead of `src`, `tests`, `schemas`, `build.rs`.
   - `scripts/build.sh` keeps producing `dist/bootstrap`, arm64 `dist/skills-server`, and optional `dist/skills/`.
   - `scripts/check-full.sh` stays unchanged (`cargo machete` and `cargo deny check` run at workspace root).

### Alternatives rejected

- **Keep a single crate with Cargo features (`aws`, `azure`)**: rejected in decomposition (#85) because it keeps cloud SDK deps in one manifest and tangles feature flags across `main.rs`, tests, and CI.
- **Put `CallerExtractor` as `Option` defaulting to no-op in `AppConfig`**: rejected because `RUST_GUIDELINES.md` avoids `Option` when absence is not a domain state, and AC-1.4 requires AWS to supply the extractor explicitly.
- **Keep `MAX_BUNDLE_BYTES` default inside core `bundle.rs`**: rejected because the 4,500,000-byte limit is Lambda-specific (6 MB buffered proxy response after base64 overhead); core should not encode AWS platform limits.
- **Rename `crates/aws` package to `skills-server-aws`**: rejected because it changes `target/lambda/<bin>` and breaks the assumption that AWS packaging stays identical.

## Impact

| Component | Impact | Files |
|---|---|---|
| Workspace manifest | Convert root `Cargo.toml` to `[workspace]` with shared `[workspace.package]` and `[workspace.lints]` | `Cargo.toml` |
| Core library (`skills-server-core`) | **New internal crate boundary**; removes `S3Source`/`S3Prefix`, `x-amzn-request-context`, and hardcoded `MAX_BUNDLE_BYTES`; adds `CallerExtractor` trait, `unpack`, and `env.rs` helpers | `crates/core/Cargo.toml`, `crates/core/build.rs`, `crates/core/schemas/skillset.v1.schema.json`, `crates/core/src/*.rs` |
| AWS binary (`skills-server`) | Moves `S3Source`/`S3Prefix`, `LambdaCallerExtractor`, `MAX_BUNDLE_BYTES = 4_500_000`, and Lambda `main.rs` into `crates/aws` | `crates/aws/Cargo.toml`, `crates/aws/src/lib.rs`, `crates/aws/src/s3.rs`, `crates/aws/src/caller.rs`, `crates/aws/src/main.rs` |
| Tests | Move core router/bundle tests to `crates/core/tests/`; move AWS usage-log, bootstrap, and deploy tests to `crates/aws/tests/` | `crates/core/tests/**`, `crates/aws/tests/**` |
| Build, check, and CI | Add `--workspace` to `scripts/check.sh`; update watched paths in `.github/workflows/check.yml` | `scripts/check.sh`, `.github/workflows/check.yml` |

Public AWS contracts (environment variables, HTTP routes, headers, `lambda/bootstrap`, `dist/` layout, `terraform/`) are **not** changed. Only the internal Rust library API changes.

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| `cargo-machete` or `cargo-deny` flags moved deps or `build.rs` generated deps (`json-serde`, `regress`, `serde`) | Med | Low | Keep `[package.metadata.cargo-machete]` in `crates/core/Cargo.toml` and verify with `scripts/check-full.sh`. |
| Relative paths in `bootstrap.rs`, `deploy.rs`, or `usage_log.rs` break after moving under `crates/aws/tests/` | Med | Low | Resolve repo root via `Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")` and run all tests via `cargo test --workspace`. |
| `crates/core` accidentally pulls in an AWS crate transitively | Low | Med | Verify `crates/core/Cargo.toml` and `cargo tree -p skills-server-core` contain no `aws-config` or `aws-sdk-s3`. |
| `scripts/build.sh` fails to locate `target/lambda/skills-server/bootstrap` or embed `GIT_SHA` in workspace layout | Low | Med | Run `scripts/build.sh` inside `nix-shell` and inspect `dist/` output directly. |

## Dependencies

- **Blocking**: none.
- **External**: Nix toolchain (`shell.nix`), `cargo-lambda`, `cargo-deny`, `cargo-machete`, `terraform` (for `scripts/check-full.sh`).
- **Internal**: Slice 2 (#89) and Slice 3 (#90) branch on top of this slice (`refactor/workspace-core-aws`).

## Acceptance criteria

### AC-1.1: Core crate has no AWS SDK dependencies
**Given** the workspace `Cargo.toml` and `crates/core/Cargo.toml`
**When** inspecting `crates/core/Cargo.toml` and running `cargo tree -p skills-server-core`
**Then** neither `aws-config` nor `aws-sdk-s3` appears as a direct or transitive dependency.

### AC-1.2: AWS caller extractor and bundle limit are injected explicitly
**Given** `crates/core/src/caller.rs` and `crates/core/src/bundle.rs`
**When** `crates/aws` builds the catalog/refresher and router
**Then** `crates/core` contains no `"x-amzn-request-context"` string and no `4_500_000` constant, and `crates/aws` passes `LambdaCallerExtractor` and `4_500_000` explicitly.

### AC-1.3: All workspace quality gates pass
**Given** the split workspace on branch `refactor/workspace-core-aws`
**When** running `nix-shell --run scripts/check-full.sh`
**Then** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo machete`, `cargo deny check`, and `terraform` fmt/validate on `terraform/` and `terraform/bootstrap/` all exit 0.

### AC-1.4: AWS Lambda build produces the same `dist/` layout
**Given** `scripts/build.sh` runs in `nix-shell`
**When** building the AWS binary
**Then** `dist/bootstrap`, arm64 `dist/skills-server`, and (without `--no-skills`) `dist/skills/` are produced with the same paths and permissions (`755` for `bootstrap` and `skills-server`) as before.

### AC-1.5: CI triggers `check-full` on workspace changes
**Given** `.github/workflows/check.yml`
**When** inspecting the `git diff --quiet HEAD^1 HEAD -- ...` path list
**Then** `crates` is included so changes under `crates/core/` or `crates/aws/` run `scripts/check-full.sh`.

### AC-1.6: Existing AWS runtime contracts and Terraform are unchanged
**Given** the git diff against `main`
**When** inspecting `terraform/`, `lambda/bootstrap`, and AWS env var names in `crates/aws/src/main.rs`
**Then** zero files under `terraform/` or `lambda/` are modified, and all existing AWS env var names (`MCP_ALLOWED_HOSTS`, `MCP_AUTH_DISABLED`, `AWS_LAMBDA_FUNCTION_NAME`, `AWS_LAMBDA_FUNCTION_MEMORY_SIZE`, `BUNDLE_SIGNING_KEY`, `BUNDLE_URL_TTL_SECS`, `ENTRA_TENANT_ID`, `ENTRA_SCOPE`, `SKILLS_S3_URI`, `SKILLS_S3_URIS`, `SKILLS_S3_PREFIX`, `SKILLS_DIR`, `SKILLS_DIRS`, `SKILLS_FETCH_TIMEOUT_SECS`, `SKILLS_REFRESH_SECS`, `SKILLS_REFRESH_WAIT_MS`, `SKILLS_START_TIMEOUT_SECS`, `SKILLS_MAX_MB`, `PORT`) are preserved.

## Tasks

- [x] T1 — Convert root `Cargo.toml` to a workspace (`members = ["crates/core", "crates/aws"]`) with `[workspace.package]` and `[workspace.lints]`, and create `crates/core/Cargo.toml` (no AWS SDK deps, preserving `[package.metadata.cargo-machete]` for `build.rs` generated crates) and `crates/aws/Cargo.toml` (`name = "skills-server"`). — satisfies AC-1.1
- [x] T2 — Move `build.rs`, `schemas/skillset.v1.schema.json`, and core modules (`catalog.rs`, `entra.rs`, `filter.rs`, `http.rs`, `keys.rs`, `oauth.rs`, `refresh.rs`, `skillset.rs`, `validate.rs`, `lib.rs`, `bundle.rs`, `caller.rs`, `source.rs`) into `crates/core/`; generalize `caller.rs` with `CallerExtractor`, remove hardcoded `4_500_000` from `bundle.rs` (threading `max_bundle_bytes: u64` through `oversized`, `Limits`, `ArchiveConfig`, and `load_catalog`/`load_catalogs`), strip `S3Source`/`S3Prefix` from `source.rs` (exposing `unpack` and `is_archive_key`), and extract pure env helpers + `shutdown_signal` into `crates/core/src/env.rs`. (depends on T1) — satisfies AC-1.1, AC-1.2
- [x] T3 — Move AWS-specific code into `crates/aws/src/`: `s3.rs` (`S3Source`, `S3Prefix` using `skills_server_core::unpack` and `is_archive_key`), `caller.rs` (`LambdaCallerExtractor` reading `x-amzn-request-context`), `lib.rs` (re-exporting `LambdaCallerExtractor` for `crates/aws/tests/usage_log.rs`), and `main.rs` (defining `MAX_BUNDLE_BYTES = 4_500_000`, `Listen`, `Archives`, `max_skills_bytes`, `env_nonempty`, and passing them explicitly). (depends on T2) — satisfies AC-1.2, AC-1.6
- [x] T4 — Move integration tests and fixtures: `tests/http.rs`, `tests/bundle.rs`, `tests/common/`, and `tests/fixtures/` to `crates/core/tests/` (passing a test caller extractor and bundle byte limit); `tests/usage_log.rs`, `tests/bootstrap.rs`, and `tests/deploy.rs` to `crates/aws/tests/` (updating repo-root paths to `join("../..")`). (depends on T3) — satisfies AC-1.3
- [x] T5 — Update `scripts/check.sh` to run `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`, and update `.github/workflows/check.yml` to watch `crates` instead of `src`, `tests`, `schemas`, `build.rs`. (depends on T1) — satisfies AC-1.3, AC-1.5
- [x] T6 — Verify all gates: run `nix-shell --run scripts/check-full.sh`, `cargo tree -p skills-server-core`, and `scripts/build.sh`, and confirm zero changes under `terraform/` and `lambda/`. (depends on T4, T5) — satisfies AC-1.1, AC-1.3, AC-1.4, AC-1.6

## Out of scope

- Any Azure crate, Blob Storage source, APIM policy, or Azure Terraform stack (Slices 2–5).
- Updating `docs/ARCHITECTURE.md`, ADRs, or `site/` for Azure (Slice 6).
- Changing AWS environment variable names, HTTP routes, Terraform variables, or `lambda/bootstrap`.
- Changing `skills/` content or MCP protocol behavior.
