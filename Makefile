SHELL := /bin/bash
.SHELLFLAGS := -euo pipefail -c
.DEFAULT_GOAL := help
ifeq ($(OS),Windows_NT)
DESKTOP := pwsh -NoProfile -File scripts/desktop.ps1
else
DESKTOP := ./scripts/desktop.sh
endif
# Per-checkout targets avoid Cargo lock contention; sccache shares compiled dependencies.
export CARGO_TARGET_DIR ?= $(CURDIR)/target
SCCACHE := $(shell command -v sccache 2>/dev/null)
ifneq ($(SCCACHE),)
export RUSTC_WRAPPER ?= $(SCCACHE)
endif
.PHONY: help setup setup-web-e2e fmt fmt-check lint test test-unit test-e2e test-e2e-log test-e2e-protocol test-e2e-config test-e2e-client test-e2e-server test-e2e-terminal test-e2e-app test-e2e-web test-e2e-fullstack test-doc test-native web-build types ci build dev package server clean cache-info prepare prepare-stub types-check lint-ci package-dmg test-ssh-skills smoke-traex-skill-contract icons
help: ## Show developer commands
	@awk 'BEGIN {FS = ":.*## "} /^[a-zA-Z0-9_-]+:.*## / {printf "  %-20s %s\n", $$1, $$2}' $(MAKEFILE_LIST)
setup: ## Install frontend dependencies, respecting lockfile
	npm ci
setup-web-e2e: ## Install Playwright Chromium browser for local web-ui E2E
	npx playwright install chromium
icons: ## Regenerate desktop icons from the vector source
	bash scripts/icons.sh
types: ## Generate UI types from Rust wire types
	cargo run -q -p continue-protocol --bin export-types --locked > apps/desktop/src/protocol.ts
fmt: ## Format Rust and frontend
	cargo fmt --all
	npm run format
fmt-check: ## Check Rust and frontend formatting
	cargo fmt --all -- --check
	npm run format:check
lint: prepare-stub ## Check all Rust crates, denying warnings
	cargo clippy --workspace --all-targets --features continue-server/test-fixture --locked -- -D warnings
test-unit: ## Rust crate-local unit tests and frontend reducers
	cargo test --workspace --exclude continue-desktop --lib --bins --locked
	node --test scripts/test-opencode-plugin.mjs
	npm test
test-e2e-log: ## Bounded log rotation, secret redaction, and stderr ring capture E2E
	cargo test -p continue-log --test e2e_log --locked
test-e2e-protocol: ## Wire contract, TypeScript export sync, and secret-redaction E2E
	cargo test -p continue-protocol --test e2e_protocol --locked
test-e2e-config: ## Offline Provider store, OS file lock, and ENV guard E2E
	cargo test -p continue-config --test e2e_config --locked
test-e2e-client: ## Transport framing, capability gating, and batch recovery E2E
	cargo test -p continue-client --test e2e_client --locked
test-e2e-server: ## Modular final-binary server E2E suites with deterministic CLI fixtures
	python3 scripts/run-e2e-shard.py --shard 1 --shards 1
test-e2e-terminal: ## Standalone server PTY & VT100/TUI E2E (latte-term-test)
	cargo test -p continue-server --test e2e_terminal --locked -- --test-threads=1
test-e2e-native: ## Native server fixture, upgrade, stdio bridge, and native-agent E2E
	cargo test -p continue-server --features test-fixture --test native --test native_upgrade --test stdio_bridge --test runtime_native_agents --locked -- --test-threads=1
test-e2e-app: prepare-stub ## Standalone desktop shell IPC lanes, askpass, and cleanup E2E
	cargo test -p continue-desktop --test e2e_desktop --locked
test-e2e-web: ## Standalone domain-split browser UI E2E (Playwright + typed Mock Tauri IPC)
	npm run test:e2e
test-e2e-fullstack: ## Full-stack browser E2E (real React UI + xterm.js <-> real latte-continue-server)
	cargo build -p continue-server --locked
	npm run test:e2e:fullstack
test-e2e: test-e2e-log test-e2e-protocol test-e2e-config test-e2e-client test-e2e-server test-e2e-terminal test-e2e-native test-e2e-web test-e2e-fullstack ## Run all modular E2E suites
ifeq ($(shell uname -s),Darwin)
test-e2e: test-e2e-app
endif
test-doc: ## Rust documentation tests
	cargo test --workspace --exclude continue-desktop --doc --locked
test-native: ## macOS WebKit boundaries, desktop command guards and packaging-tool isolation
	python3 scripts/test-site-data.py
	python3 scripts/test-site-icons.py
	python3 scripts/test-external-app.py
	python3 scripts/test-dmg-tools.py
	# The desktop bin links the server sidecar at build time; prepare it first.
	bash scripts/desktop.sh prepare
	cargo test -p continue-desktop --lib --bins --test e2e_desktop --test e2e_sidecar --locked
test: test-unit test-e2e test-doc ## Run every supported test layer (including native on macOS)
ifeq ($(shell uname -s),Darwin)
test: test-native
endif
web-build: ## Typecheck and bundle React
	npm run web-build
ci: fmt-check types-check lint-ci lint test web-build ## Full local gate
	RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --locked
build: ## Build server and native app
	$(DESKTOP) build
dev: ## Launch real desktop with development UI
	$(DESKTOP) dev
package: ## Build unsigned native app/server (macOS DMG or Windows x64 NSIS)
	$(DESKTOP) package
server: ## Start host service in foreground
	cargo run -p continue-server --locked -- serve
clean: ## Remove only this checkout's Cargo build artifacts
	cargo clean
cache-info: ## Show build cache configuration
	@echo "CARGO_TARGET_DIR=$(CARGO_TARGET_DIR)"
	@echo "RUSTC_WRAPPER=$${RUSTC_WRAPPER:-disabled (install sccache to enable)}"
	@if command -v sccache >/dev/null; then sccache --show-stats; fi

prepare: ## Prepare real native server sidecar for desktop bundling
	$(DESKTOP) prepare

prepare-stub: ## Ensure placeholder sidecar exists for decoupled desktop lint/tests
	./scripts/desktop.sh prepare-stub

types-check: ## Check generated Rust/TypeScript protocol stays synchronized
	./scripts/check-types.sh

lint-ci: ## Validate GitHub workflow, shell scripts, and lockfile origins
	actionlint
	shellcheck scripts/*.sh
	node scripts/check-npm-lock.mjs

package-dmg: ## Repackage the existing signed release app without rebuilding
	./scripts/package-dmg.sh

# Explicit integration entries; neither changes a configured remote host.
test-ssh-skills: ## Real OpenSSH loopback skill integration (requires sshd)
	python3 scripts/test-ssh-skills.py
TRAEX ?= $(HOME)/.local/bin/traex
TRAEX_CONTRACT_OUTPUT ?= target/traex-skill-contract.json
smoke-traex-skill-contract: ## Installed Traex schema/config contract, no model turn
	python3 scripts/smoke-traex-skill-contract.py --traex "$(TRAEX)" --output "$(TRAEX_CONTRACT_OUTPUT)"
