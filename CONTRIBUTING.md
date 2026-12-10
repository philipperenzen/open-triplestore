# Contributing to Open Triplestore

Thanks for your interest in improving Open Triplestore! This project is run by its
founder and maintainer, **Philippe Renzen**. Contributions are welcome through
**pull requests**.

## How contributions work

- **Outside contributors do not get push access.** The way to contribute is to
  **fork** the repository, push to a branch on your fork, and open a **pull
  request** against **`develop`** (the active development branch — see
  [Branching, promotion & releases](#branching-promotion--releases)).
- Direct pushes to `develop` and `main` are blocked. Every change lands through a PR
  that is **reviewed and merged by the maintainer** (`CODEOWNERS` review is required).
- Write access / collaborator invitations are granted by the maintainer alone, at
  their discretion.

If you are planning a non-trivial change, please **open an issue first** to discuss
it — it saves everyone time and avoids duplicated effort.

## Developer Certificate of Origin (DCO)

By contributing, you certify the [Developer Certificate of Origin](https://developercertificate.org/)
(that you wrote the patch or otherwise have the right to submit it under the
project's license). To acknowledge this, **sign off every commit**:

```bash
git commit -s -m "Your message"
```

This appends a `Signed-off-by: Your Name <you@example.com>` line. Commits without a
sign-off may be asked to amend.

## Branching, promotion & releases

Open Triplestore uses a development-trunk model. The short version:

- **`develop`** is the active development branch and the repository default. **Open
  your PRs against `develop`, not `main`.** Full CI and the performance-regression
  gate run here.
- **`main`** is the latest **stable release**. It only advances when `develop` is
  merged in at release time, and every release is an annotated `vX.Y.Z` tag on `main`.
  The Docker `latest` image tracks it.
- **`release/X.Y`** branches carry maintenance/patch releases for older supported
  lines (security and critical fixes).

Name your branch `<area>/<topic>`, for example:

- `fix/refresh-token-collision` — a bug fix
- `security/oidc-https-pin` — a security fix
- `frontend/dataset-filters` — a web-UI change

**Releases are tag-driven and maintainer-only.** The maintainer runs the *Prepare
release* workflow with a `patch`, `minor` or `major` bump. It opens a PR that bumps
`Cargo.toml` and turns `[Unreleased]` in `CHANGELOG.md` into the new version's section.
Merging that PR opens the `develop` → `main` PR. Merging that one tags `vX.Y.Z` and
publishes a GitHub Release and a GHCR Docker image. Contributors don't cut
releases — the full process is in
[`docs/release-process.md`](docs/release-process.md).

Remember the **DCO**: sign off **every** commit with `-s`, including version-bump and
changelog commits.

## Licensing of contributions

Open Triplestore is **source-available** under the **GNU AGPL-3.0 with the Commons
Clause** (see [`LICENSE`](LICENSE)). By submitting a contribution you agree that it
is licensed under those same terms.

## Development setup

This is a Cargo workspace: the Rust backend at the repo root and the `opengraph`
engine in [`opengraph/`](opengraph), plus a Svelte frontend in [`frontend/`](frontend).

### Backend (Rust 1.94.1+)

System libraries (Debian/Ubuntu names; the "backend" job in
[`.github/workflows/ci.yml`](.github/workflows/ci.yml) is the source): `libgeos-dev`
(GeoSPARQL), `libsfcgal-dev`, `cmake`, `pkg-config`, `libclang-dev`, `libssl-dev`, `lld`,
and `libxmlsec1-dev` if you build the optional `saml` feature.

CI builds one explicit feature set, not `--all-features`: that would also turn on
`sfcgal3d`, which needs the native SFCGAL ≥ 2.0 library (see
[`docs/build-features.md`](docs/build-features.md)). Use the same set locally:

```bash
FEATURES=full,saml,test-utils,backup-encrypt,alerting,plugin-hello,plugin-accounts-dashboard,plugin-postgres,plugin-mysql,plugin-mssql

# Fast compile check (no binary)
cargo check --features "$FEATURES"

# Build & run the server (the default features are `full`)
cargo build
./target/debug/open-triplestore --bind 127.0.0.1 --port 7878 --data-dir ./data

# Format, lint, test — what CI runs; clippy warnings fail the build
cargo fmt --all --check
cargo clippy --workspace --all-targets --features "$FEATURES" -- -D warnings
cargo build --features "$FEATURES" --locked
scripts/no-ignored-tests.sh
cargo test --workspace --features "$FEATURES" --locked
```

Drop `saml` from the set if you have no `libxmlsec1`.

CI also runs these gates, which you can run locally:

```bash
# Minimal configuration still compiles
cargo build --no-default-features --locked

# Plugin crates on their own, at their default features
cargo clippy -p ots-plugin-api -p ots-plugin-hello -p ots-plugin-accounts-dashboard -p ots-plugin-postgres -p ots-plugin-mysql -p ots-plugin-mssql --all-targets -- -D warnings
cargo test -p ots-plugin-api -p ots-plugin-hello -p ots-plugin-accounts-dashboard -p ots-plugin-postgres -p ots-plugin-mysql -p ots-plugin-mssql --locked

# Docs stay in step with the code
python3 scripts/conformance_table.py --check
python3 scripts/check_compose_env.py
python3 scripts/check_env_drift.py
```

> The optimised release build (`cargo build --release`) uses fat LTO and is slow.
> For day-to-day work use `cargo check` / a debug build; use
> `cargo build --profile release-dev` for a fast release-like binary.

For a hot-reloading loop, install [`cargo-watch`](https://crates.io/crates/cargo-watch)
and [`cargo-nextest`](https://nexte.st) and use the `make` shortcuts:

```bash
cargo install cargo-watch cargo-nextest
make watch        # rebuild + restart the server on every change
make watch-check  # type-check only — the fastest feedback
make nextest      # run tests in parallel (faster than cargo test)
```

The full build-performance guide — profiles, linker, Docker cache mounts, and
rust-analyzer tuning — is in [`docs/development.md`](docs/development.md).

### Frontend (Node 24+)

```bash
cd frontend
npm ci
npm run dev      # dev server on :5173, proxies /api, /sparql, /store to :7878
npm run lint
npm run typecheck
npm run test
npm run build
npm run e2e      # Playwright end-to-end (boots backend + frontend)
```

### Optional graph-viewer integration

The "Open in graph viewer" deep-links are **off by default**. Set
`VITE_GRAPH_VIEWER_URL` at build time to point at a compatible viewer to enable them.

## Extending Open Triplestore (plugins)

Customizing a deployment — seed data, backend URLs/branding, or a new HTTP
endpoint — doesn't require patching upstream source. See
[`docs/plugins.md`](docs/plugins.md) for the three extension tiers (seed
bundles, runtime config, compile-time plugins) and, if you've built a
compile-time plugin worth sharing, that doc's **"Plugin promotion"** section
covers the acceptance criteria for landing it under `plugins/` as an
off-by-default feature — a normal PR against `develop`, same as any other
change.

## Pull-request checklist

Before opening a PR, please make sure:

- [ ] `cargo fmt --all` is clean and the clippy command above passes with `-D warnings`.
- [ ] `cargo test --workspace` with the CI feature set passes (add/adjust tests for your change).
- [ ] Frontend changes pass `npm run lint`, `npm run typecheck`, `npm run test`, and `npm run build`.
- [ ] Docs are updated when behaviour or APIs change.
- [ ] Commits are signed off (`-s`) for the DCO.
- [ ] No secrets, `.env` files, or local data are committed (CI runs a secret scan).

## Reporting bugs & requesting features

Use the GitHub **issue templates**. For **security** problems, do **not** open a
public issue — see [`SECURITY.md`](SECURITY.md).

## Code of Conduct

Participation is governed by our [Code of Conduct](CODE_OF_CONDUCT.md).
