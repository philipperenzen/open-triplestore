.PHONY: up down restart dev watch watch-check check dev-release build release nextest ci logs bench bench-baseline perf-check perf-check-selftest install-hooks

PORT ?= 7878

# These targets assume a Unix-like shell (make, lsof, a POSIX shell). On Windows,
# run them inside WSL or Git Bash. Docker Compose v2 (`docker compose`) is the
# default; override to the legacy v1 binary with `make DOCKER_COMPOSE=docker-compose`.
DOCKER_COMPOSE ?= docker compose

# Every standard (RDF 1.2, OWL 2 RL/EL/QL/DL, LDP, ShEx, SWRL, full-text search)
# is behind a Cargo feature; `full` turns them all on so the running server
# matches the documented capabilities. SAML 2.0 sign-in is the `saml` feature:
# in the Docker image but not in `full`, because it needs libxml2 + xmlsec1 +
# openssl, pkg-config and libclang (macOS: `brew install libxml2 libxmlsec1
# openssl`, then see the libxml2 note in docs/development.md). Build it with
# `make dev FEATURES=full,saml`.
FEATURES ?= full

# The feature set CI's clippy and test steps use (.github/workflows/ci.yml).
# Not `--all-features`: that also turns on `sfcgal3d`, which needs the native
# SFCGAL library. It includes `saml`, so it needs the system libraries
# described above, and `test-utils`, so it compiles every test target.
CI_FEATURES ?= full,saml,test-utils,backup-encrypt,alerting,plugin-hello,plugin-accounts-dashboard,plugin-postgres,plugin-mysql,plugin-mssql

## Start containers in the background
up:
	$(DOCKER_COMPOSE) up -d

## Stop and remove containers
down:
	$(DOCKER_COMPOSE) down

## Rebuild image and restart containers (stops old container first)
restart:
	$(DOCKER_COMPOSE) down
	$(DOCKER_COMPOSE) up -d --build

## Build the Docker image without starting
build:
	$(DOCKER_COMPOSE) build

## Tail container logs
logs:
	$(DOCKER_COMPOSE) logs -f

## Kill anything on PORT (default 7878) then run locally with cargo
dev:
	@echo "Checking for processes on port $(PORT)…"
	@lsof -ti :$(PORT) | xargs -r kill -9 2>/dev/null || true
	cargo run --features "$(FEATURES)"

## Hot reload: rebuild + restart the server on every source change.
## Needs cargo-watch (`cargo install cargo-watch`). Frees PORT first.
watch:
	@command -v cargo-watch >/dev/null 2>&1 || { echo "cargo-watch not found — run: cargo install cargo-watch"; exit 1; }
	@lsof -ti :$(PORT) | xargs -r kill -9 2>/dev/null || true
	cargo watch -x 'run --features $(FEATURES)'

## Fastest inner loop: type-check (no codegen) on every source change.
## Needs cargo-watch. Use this while editing; it reports errors in ~seconds.
watch-check:
	@command -v cargo-watch >/dev/null 2>&1 || { echo "cargo-watch not found — run: cargo install cargo-watch"; exit 1; }
	cargo watch -x 'check --features $(FEATURES)'

## One-shot fast compile check (no binary produced)
check:
	cargo check --features "$(FEATURES)"

## Run with the fast thin-LTO release profile (optimised, ~Nx quicker to link
## than --release). Realistic performance without the fat-LTO wait.
dev-release:
	@lsof -ti :$(PORT) | xargs -r kill -9 2>/dev/null || true
	cargo run --profile release-dev --features "$(FEATURES)"

## Build the optimised release binary with all standards enabled
release:
	cargo build --release --features "$(FEATURES)"

## Run the test suite with cargo-nextest — faster, better parallelism + output.
## Needs cargo-nextest (`cargo install cargo-nextest`). Note: nextest does not run
## doctests; run those with `cargo test --doc --features full` when needed.
## With the default FEATURES=full the test targets that require `test-utils` are
## skipped; include them with `make nextest FEATURES='$(CI_FEATURES)'`.
nextest:
	@command -v cargo-nextest >/dev/null 2>&1 || { echo "cargo-nextest not found — run: cargo install cargo-nextest"; exit 1; }
	cargo nextest run --features "$(FEATURES)"

## Run what CI's backend job runs for format, lint and tests: rustfmt check,
## clippy with -D warnings, the no-ignored-tests scan, and the whole workspace
## test suite with CI_FEATURES. Needs the system libraries in CONTRIBUTING.md.
ci:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --features "$(CI_FEATURES)" -- -D warnings
	scripts/no-ignored-tests.sh
	cargo test --workspace --features "$(CI_FEATURES)" --locked

## Run the full Criterion benchmark suite
# Needs a native build — fails on Windows (missing GEOS/pkg-config); build via
# Docker instead. See docs/performance.md.
bench:
	OTS_QUERY_CACHE_ENABLED=off cargo bench --bench performance --features "$(FEATURES)"

## Re-record the committed perf baseline from a fresh full bench run
# Needs a native build — fails on Windows (missing GEOS/pkg-config); build via
# Docker instead. See docs/performance.md.
bench-baseline:
	OTS_QUERY_CACHE_ENABLED=off cargo bench --bench performance --features "$(FEATURES)"
	python3 scripts/perf_regression.py update --criterion-dir target/criterion --out benches/perf_baseline.json --keep-tolerances

## Run the fast benchmark subset and check it against the perf baseline
# Needs a native build — fails on Windows (missing GEOS/pkg-config); build via
# Docker instead. See docs/performance.md.
perf-check:
	OTS_QUERY_CACHE_ENABLED=off cargo bench --bench performance --features "$(FEATURES)" -- 'query|path|geosparql|insert|update|shacl|concurrent'
	python3 scripts/perf_regression.py check --criterion-dir target/criterion --baseline benches/perf_baseline.json

## Self-test the perf regression checker against fixtures (no build; works on Windows)
perf-check-selftest:
	bash scripts/perf_selftest.sh

## Install the opt-in perf pre-push git hook
install-hooks:
	bash scripts/install-git-hooks.sh
