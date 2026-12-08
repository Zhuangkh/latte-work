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
.PHONY: help setup fmt fmt-check lint test test-unit test-e2e test-doc test-native web-build types ci build dev package server clean cache-info
help: ## Show developer commands
	@awk 'BEGIN {FS = ":.*## "} /^[a-zA-Z0-9_-]+:.*## / {printf "  %-16s %s\n", $$1, $$2}' $(MAKEFILE_LIST)
setup: ## Install frontend dependencies, respecting lockfile
	npm ci
.PHONY: icons
icons: ## Regenerate desktop icons from the vector source
	bash scripts/icons.sh
types: ## Generate UI types from Rust wire types
	cargo run -q -p latte-work-protocol --bin export-types --locked > apps/desktop/src/protocol.ts
fmt: ## Format Rust and frontend
	cargo fmt --all
	npm run format
fmt-check: ## Check Rust and frontend formatting
	cargo fmt --all -- --check
	npm run format:check
lint: prepare ## Check all Rust crates, denying warnings
	cargo clippy --workspace --all-targets --features latte-work-server/test-fixture --locked -- -D warnings
test-unit: ## Rust crate-local unit tests and frontend reducers
	cargo test --workspace --exclude latte-work-desktop --lib --bins --locked
	node --test scripts/test-opencode-plugin.mjs
	npm test
test-e2e: ## Final server binary, IPC bridge, and deterministic native/Unix fixtures
	cargo test -p latte-work-server --features test-fixture --test e2e --test native --test native_upgrade --test stdio_bridge --test runtime_native_agents --locked -- --test-threads=1
test-doc: ## Rust documentation tests
	cargo test --workspace --exclude latte-work-desktop --doc --locked
test-native: ## macOS WebKit boundaries, desktop command guards and packaging-tool isolation
	python3 scripts/test-site-data.py
	python3 scripts/test-site-icons.py
	python3 scripts/test-external-app.py
	python3 scripts/test-dmg-tools.py
	# The desktop bin links the server sidecar at build time; prepare it first.
	bash scripts/desktop.sh prepare
	cargo test -p latte-work-desktop --bins --locked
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
	cargo run -p latte-work-server --locked -- serve
clean: ## Remove only this checkout's Cargo build artifacts
	cargo clean
cache-info: ## Show build cache configuration
	@echo "CARGO_TARGET_DIR=$(CARGO_TARGET_DIR)"
	@echo "RUSTC_WRAPPER=$${RUSTC_WRAPPER:-disabled (install sccache to enable)}"
	@if command -v sccache >/dev/null; then sccache --show-stats; fi

.PHONY: prepare
prepare: ## Prepare native sidecar before checking desktop
	$(DESKTOP) prepare

.PHONY: types-check
types-check: ## Check generated Rust/TypeScript protocol stays synchronized
	./scripts/check-types.sh

.PHONY: lint-ci
lint-ci: ## Validate GitHub workflow, shell scripts, and lockfile origins
	actionlint
	shellcheck scripts/*.sh
	node scripts/check-npm-lock.mjs

.PHONY: package-dmg
package-dmg: ## Repackage the existing signed release app without rebuilding
	./scripts/package-dmg.sh

.PHONY: test-ssh-skills smoke-traex-skill-contract
# Explicit integration entries; neither changes a configured remote host.
test-ssh-skills: ## Real OpenSSH loopback skill integration (requires sshd)
	python3 scripts/test-ssh-skills.py
TRAEX ?= $(HOME)/.local/bin/traex
TRAEX_CONTRACT_OUTPUT ?= target/traex-skill-contract.json
smoke-traex-skill-contract: ## Installed Traex schema/config contract, no model turn
	python3 scripts/smoke-traex-skill-contract.py --traex "$(TRAEX)" --output "$(TRAEX_CONTRACT_OUTPUT)"
