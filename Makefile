SHELL := /bin/bash

.DEFAULT_GOAL := help

ROOT_DIR     := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
SERVER_DIR   := $(ROOT_DIR)/server
FRONTEND_DIR := $(ROOT_DIR)/frontend

CARGO  ?= cargo
PNPM   ?= pnpm
PYTHON ?= python3

# Compose file that rebuild recreates the container from. Relative paths resolve from the repo root.
COMPOSE_FILE ?= docker-compose.yml

.PHONY: help setup dev check gates dead-code-scan \
	server-run server-test server-lint server-fmt server-fmt-check contract-check contract-write \
	frontend-install frontend-browser-install frontend-dev frontend-build frontend-budget \
	frontend-card-runtime-check frontend-check frontend-lint frontend-format-check frontend-knip \
	frontend-test frontend-test-server frontend-test-client \
	image rebuild container-e2e

##@ Run

setup: frontend-install frontend-browser-install ## Install frontend dependencies and the test browser, and copy the frontend dev env
	@if [ ! -e "$(FRONTEND_DIR)/.env.development" ]; then \
		cp "$(FRONTEND_DIR)/env.development.example" "$(FRONTEND_DIR)/.env.development"; \
		echo "Created frontend/.env.development from the example"; \
	fi

dev: ## Run the server and the Vite dev server together; Ctrl-C stops both
	@trap 'trap - INT TERM; kill 0' INT TERM; \
	$(MAKE) --no-print-directory server-run & \
	$(MAKE) --no-print-directory frontend-dev & \
	wait

server-run: ## Run the server against ./dev-data (PORT defaults to 8688)
	mkdir -p "$(ROOT_DIR)/dev-data"
	cd "$(SERVER_DIR)" && ROOT_APP_DIR="$(ROOT_DIR)/dev-data" $(CARGO) run --bin droppedneedle

frontend-dev: ## Start the Vite dev server
	cd "$(FRONTEND_DIR)" && $(PNPM) run dev

frontend-install: ## Install frontend dependencies
	cd "$(FRONTEND_DIR)" && $(PNPM) install

frontend-browser-install: ## Install Playwright Chromium for browser tests
	cd "$(FRONTEND_DIR)" && $(PNPM) exec playwright install chromium

frontend-build: ## Build the frontend
	cd "$(FRONTEND_DIR)" && $(PNPM) run build

##@ Test and check

check: server-fmt-check gates server-lint server-test contract-check frontend-card-runtime-check frontend-check frontend-lint frontend-format-check frontend-knip frontend-budget frontend-test ## Run the local CI gates (not deny, machete or container E2E)

gates: dead-code-scan ## Run the fast zero-compile source gates and dead-code scan
	cd "$(SERVER_DIR)" && $(CARGO) test -p droppedneedle-gates

dead-code-scan: ## Refuse public Rust items nothing references
	$(PYTHON) -I "$(SERVER_DIR)/scripts/dead-code-scan.py" "$(SERVER_DIR)"

server-test: ## Run the full Rust test suite
	cd "$(SERVER_DIR)" && $(CARGO) test --workspace

server-lint: ## Run clippy on all targets and the shipping build, warnings as errors
	cd "$(SERVER_DIR)" && $(CARGO) clippy --workspace --all-targets -- -D warnings
	cd "$(SERVER_DIR)" && $(CARGO) clippy --workspace --lib --bins -- -D warnings

server-fmt-check: ## Check Rust formatting
	cd "$(SERVER_DIR)" && $(CARGO) fmt --check

frontend-card-runtime-check: ## Check the custom-card runtime shell is up to date
	cd "$(FRONTEND_DIR)" && $(PNPM) run card-runtime:check

frontend-check: ## Type-check the frontend (svelte-check)
	cd "$(FRONTEND_DIR)" && $(PNPM) run check

frontend-lint: ## Lint the frontend
	cd "$(FRONTEND_DIR)" && $(PNPM) run lint

frontend-format-check: ## Check frontend formatting
	cd "$(FRONTEND_DIR)" && $(PNPM) run format:check

frontend-knip: ## Check for unused frontend files, exports and dependencies
	cd "$(FRONTEND_DIR)" && $(PNPM) exec svelte-kit sync && $(PNPM) exec knip

frontend-budget: frontend-build ## Build the frontend and check size budgets
	cd "$(FRONTEND_DIR)" && $(PNPM) run budget

frontend-test: frontend-test-server frontend-test-client ## Run both vitest projects

frontend-test-server: ## Run the node vitest project (no browser)
	cd "$(FRONTEND_DIR)" && $(PNPM) exec vitest run --project server

frontend-test-client: ## Run the browser vitest project (needs Playwright Chromium)
	cd "$(FRONTEND_DIR)" && $(PNPM) exec vitest run --project client

container-e2e: ## Build a test image, run the container checks and the browser journeys
	"$(SERVER_DIR)/scripts/e2e-container.sh"

##@ Contract

contract-check: ## Fail if the OpenAPI snapshot or generated TypeScript drifted
	"$(SERVER_DIR)/openapi/check.sh" --from-tests

contract-write: ## Regenerate the OpenAPI snapshot and TypeScript types
	"$(SERVER_DIR)/openapi/check.sh" --from-tests --write

##@ Image

# The Cargo profile `make image` builds: local is release without link-time
# optimisation; IMAGE_PROFILE=release builds what ships.
IMAGE_PROFILE ?= local

image: ## Build the container image as droppedneedle:local (IMAGE_PROFILE=release for the shipped build)
	docker build --build-arg CARGO_PROFILE=$(IMAGE_PROFILE) --build-arg SCCACHE=on -t droppedneedle:local "$(ROOT_DIR)"

rebuild: image ## Build droppedneedle:local and recreate the container from COMPOSE_FILE
	cd "$(ROOT_DIR)" && docker compose -f "$(COMPOSE_FILE)" up -d

##@ Other

# A line starting with "##@" opens a group in `make help`; a target's "## " text is its line.
help: ## Show available targets
	@awk 'BEGIN {FS = ":.*## "} /^##@ / {printf "\n%s\n", substr($$0, 5); next} /^[a-zA-Z0-9_-]+:.*## / {printf "  %-28s %s\n", $$1, $$2}' $(MAKEFILE_LIST)

server-fmt: ## Format the Rust code
	cd "$(SERVER_DIR)" && $(CARGO) fmt
