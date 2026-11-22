
.PHONY: help web web-ci api-sdk app-sdk app-sdk-test android-sdk-test android-sdk-integration-test conversation-sdk-ci macos-menu-test macos-menu-package transport-types transport-types-check transport-types-kotlin-check snapshots-check snapshots-refresh build all test test-shard test-resource-lint test-concurrent test-concurrent-repeat test-live test-live-openai test-live-anthropic test-live-codex test-live-xai test-live-images test-live-runtime validate-agent-templates docker-build docker-smoke docker-e2e docker-e2e-bootstrap docker-e2e-scheduler-required docker-e2e-scheduler-live-canary docker-e2e-validate docker-live-acceptance fmt fmt-check lint check ci run clean

PYTHON ?= python3

.PHONY: mcp-tasks-mvp
mcp-tasks-mvp: ## Verify isolated MCP stdio/Tasks fake-CI experiment (no live services)
	cargo fmt --manifest-path examples/mcp-tasks-mvp/Cargo.toml -- --check
	RUSTFLAGS="-D warnings" cargo test --manifest-path examples/mcp-tasks-mvp/Cargo.toml --locked

.PHONY: mcp-tasks-wait-mvp
mcp-tasks-wait-mvp: mcp-tasks-mvp ## Verify fake CI -> real Holon WaitFor -> original work item
	RUSTFLAGS="-D warnings" cargo build --manifest-path examples/mcp-tasks-mvp/Cargo.toml --locked --bins --target-dir examples/mcp-tasks-mvp/target
	HOLON_MCP_TASKS_MVP_BIN_DIR="$(abspath examples/mcp-tasks-mvp/target/debug)" RUSTFLAGS="-D warnings" cargo test --locked --test mcp_tasks_wait_bridge -- --ignored --test-threads=1

.PHONY: mcp-events-wait-mvp
mcp-events-wait-mvp: mcp-tasks-mvp ## Verify event profile -> durable inbox -> existing external WaitFor
	RUSTFLAGS="-D warnings" cargo build --manifest-path examples/mcp-tasks-mvp/Cargo.toml --locked --bins --target-dir examples/mcp-tasks-mvp/target
	HOLON_MCP_TASKS_MVP_BIN_DIR="$(abspath examples/mcp-tasks-mvp/target/debug)" RUSTFLAGS="-D warnings" cargo test --locked --test mcp_events_wait_bridge -- --ignored --test-threads=1

.PHONY: mcp-event-inbox-mvp
mcp-event-inbox-mvp: ## Verify MCP Events Beta over local stdio with the Holon inbox
	cargo test --locked --test mcp_event_inbox --test mcp_events_wait_bridge

validate-agent-templates: ## Validate checked-in agent templates without Rust (Python 3.11+)
	$(PYTHON) scripts/validate-agent-templates-test.py
	$(PYTHON) scripts/validate-agent-templates.py

ANDROID_DIR := apps/android
WEB_DIR := web-gui/app
OPENAPI_TOOLS_DIR := web-gui/openapi-tools
KOTLIN_WIRE_CHECK_DIR := $(OPENAPI_TOOLS_DIR)/kotlin-compile-check
GRADLE ?= $(ANDROID_DIR)/gradlew
CONVERSATION_SDK_DIR := packages/conversation-sdk
API_SDK_DIR := packages/api-sdk
APP_SDK_DIR := packages/app-sdk
CONCURRENT_REPEATS ?= 3
DOCKER_IMAGE ?= holon:dev
CONCURRENT_LIFECYCLE_TESTS := \
	runtime_tasks \
	runtime_waiting_and_reactivation \
	runtime_waiting_and_delivery_regressions \
	http_events \
	http_tasks
CONCURRENT_TESTS := $(CONCURRENT_LIFECYCLE_TESTS) wt204_parallel_worktree_workflow
ANTHROPIC_COMPATIBLE_LIVE_TESTS := \
	live_deepseek_anthropic_accepts_context_management \
	live_xiaomi_token_plan_accepts_context_management \
	live_xiaomi_anthropic_accepts_context_management \
	live_xiaomi_token_plan_anthropic_accepts_context_management \
	live_zai_anthropic_accepts_context_management \
	live_zai_anthropic_builtin_web_search_reports_prime_backend \
	live_bigmodel_anthropic_accepts_context_management \
	live_bigmodel_anthropic_builtin_web_search_reports_backend \
	live_minimax_anthropic_accepts_context_management

help: ## Show this help message
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) | \
		awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-24s\033[0m %s\n", $$1, $$2}'

api-sdk: ## Build the shared TypeScript API SDK
	cd $(API_SDK_DIR) && npm install --no-package-lock && npm run build

app-sdk: api-sdk ## Build the hosted browser App SDK artifact
	cd $(APP_SDK_DIR) && npm install --no-package-lock && npm run build

app-sdk-test: api-sdk ## Build and test the hosted browser App SDK
	cd $(APP_SDK_DIR) && npm install --no-package-lock && npm test

web: ## Build the web GUI (requires Node.js 24). Produces web-gui/app/dist
	@if [ -s "$$HOME/.nvm/nvm.sh" ]; then . "$$HOME/.nvm/nvm.sh" && nvm use; fi; \
	$(MAKE) app-sdk && \
	cd $(CONVERSATION_SDK_DIR) && npm ci && npm run build && \
	cd ../../$(WEB_DIR) && npm ci && npm run build

web-ci: ## Test and build the web GUI with one clean dependency install
	@if [ -s "$$HOME/.nvm/nvm.sh" ]; then . "$$HOME/.nvm/nvm.sh" && nvm use; fi; \
	$(MAKE) app-sdk-test && \
	cd $(API_SDK_DIR) && npm test && \
	cd ../../$(CONVERSATION_SDK_DIR) && npm_config_engine_strict=true npm ci && npm test && \
	cd ../../$(OPENAPI_TOOLS_DIR) && npm ci && npm run check && \
	cd ../../$(WEB_DIR) && npm ci && npm test && npm run test:avatar-parity && npm run build
	$(MAKE) transport-types-kotlin-check
	$(MAKE) android-sdk-test
	$(MAKE) android-sdk-integration-test

android-sdk-test: ## Compile and test the Android SDK foundation against generated wire models
	$(GRADLE) --no-daemon -p $(ANDROID_DIR) :sdk:test

.PHONY: ios-sdk-test ios-wire-check ios-app-test ios-app-build ios-contract-test ios-ui-test ios-ci ios-archive ios-build-tools-test
ios-ci: ## Run all iOS SDK, daemon, application and UI gates sequentially
	$(MAKE) ios-build-tools-test
	$(MAKE) ios-wire-check
	$(MAKE) ios-sdk-test
	$(MAKE) ios-contract-test
	$(MAKE) ios-app-build
	$(MAKE) ios-app-test
	$(MAKE) ios-ui-test

ios-ui-test: ## Run the on-demand isolated simulator UI sweep (CI dispatch or nightly)
	./scripts/test-ios-ui.sh

ios-archive: ## Prepare a local signed archive with an explicitly supplied team
	./scripts/package-ios-archive.sh

ios-build-tools-test: ## Test build/archive argument and exit-code contracts without Xcode
	python3 scripts/test-ios-build-tools.py

ios-contract-test: ## Probe Swift URLSession against an isolated real Rust daemon
	./scripts/test-ios-contract.sh
	./scripts/test-ios-send-contract.sh

ios-sdk-test: ## Test the Swift client SDK against shared wire fixtures
	swift test --package-path packages/client-sdk-swift

ios-wire-check: ## Check generated Swift models against the pinned OpenAPI generator
	cd $(OPENAPI_TOOLS_DIR) && npm ci && node generate-swift-wire.mjs --check

ios-app-build: ## Build the iOS application for a local simulator without distribution signing
	./scripts/test-ios-app.sh build

ios-app-test: ## Run iOS application and platform tests on a local simulator
	./scripts/test-ios-app.sh test

android-sdk-integration-test: ## Test the Android SDK HTTP client against a real Holon daemon
	cargo build --bin holon
	$(GRADLE) --no-daemon -p $(ANDROID_DIR) :sdk:integrationTest \
		-PholonTestBinary=$(abspath target/debug/holon)

conversation-sdk-ci: ## Test the TypeScript conversation SDK against the real Rust HTTP/SSE server
	@bash -c 'set -e; \
		if ! node -e '\''process.exit(Number(process.versions.node.split(".")[0]) >= 24 ? 0 : 1)'\''; then \
			. "$$HOME/.nvm/nvm.sh" && nvm use; \
		fi; \
		cd $(CONVERSATION_SDK_DIR) && \
		npm_config_engine_strict=true npm ci && npm test && \
		cd ../.. && cargo test --test conversation_sdk_e2e typescript_sdk_runs_against_real_conversation_server -- --ignored'

macos-menu-test: ## Build and test the native macOS menu app
	swift test --package-path apps/macos/HolonMenu

macos-menu-package: ## Package a universal (x86_64 + arm64) Holon.app and DMG
	rustup target add aarch64-apple-darwin x86_64-apple-darwin
	cargo build --release --locked --target aarch64-apple-darwin --target x86_64-apple-darwin
	mkdir -p target/universal-macos/release
	lipo -create target/aarch64-apple-darwin/release/holon target/x86_64-apple-darwin/release/holon \
		-output target/universal-macos/release/holon
	scripts/package-macos-menu-app.sh target/universal-macos/release/holon dist

transport-types: ## Refresh OpenAPI and generated TypeScript/Kotlin transport types
	cargo test --test openapi_snapshot refresh_openapi_snapshot -- --ignored
	@if [ -s "$$HOME/.nvm/nvm.sh" ]; then . "$$HOME/.nvm/nvm.sh" && nvm use; fi; \
	cd $(OPENAPI_TOOLS_DIR) && npm ci && npm run generate

transport-types-check: ## Check OpenAPI and generated TypeScript/Kotlin transport type drift
	cargo test --test openapi_snapshot
	@if [ -s "$$HOME/.nvm/nvm.sh" ]; then . "$$HOME/.nvm/nvm.sh" && nvm use; fi; \
	cd $(OPENAPI_TOOLS_DIR) && npm ci && npm run check

transport-types-kotlin-check: ## Compile generated Kotlin transport types
	$(GRADLE) --no-daemon -p $(KOTLIN_WIRE_CHECK_DIR) compileKotlin

snapshots-check: ## Check CLI, OpenAPI, HTTP route, runtime status, and model tool schema snapshots
	cargo test --test cli_snapshot
	cargo test --test openapi_snapshot
	cargo test --test http_route_snapshot
	cargo test --test runtime_status_inventory_snapshot
	cargo test --test tool_schema_inventory_snapshot

snapshots-refresh: ## Refresh CLI, OpenAPI, HTTP route, runtime status, and model tool schema snapshots
	cargo test --test cli_snapshot refresh_cli_snapshot -- --ignored
	cargo test --test openapi_snapshot refresh_openapi_snapshot -- --ignored
	cargo test --test http_route_snapshot refresh_http_route_inventory_snapshot -- --ignored
	cargo test --test runtime_status_inventory_snapshot refresh_runtime_status_enum_inventory_snapshot -- --ignored
	cargo test --test tool_schema_inventory_snapshot refresh_tool_schema_inventory_snapshot -- --ignored

build: ## Build all Rust targets (cargo build --all-targets)
	cargo build --lib
ifneq ($(SKIP_RUNTIME_LIBTEST_BUILD),1)
	CARGO_TARGET_DIR="$(abspath $(or $(CARGO_TARGET_DIR),target))" cargo test --locked --manifest-path crates/holon-runtime/Cargo.toml --lib --no-run
endif
	cargo build --all-targets

all: web app-sdk build ## Build everything: web GUI, App SDK, then Rust

test: ## Run serial integration-test targets (concurrent-proven binaries excluded; see test-concurrent)
	python3 scripts/ci_test_shards.py run serial

test-shard: ## Run one CI test shard (SHARD=lib-a|lib-b|control|cli|misc); lib shards use 2 test threads
	python3 scripts/ci_test_shards.py run $(SHARD)

.PHONY: test-task-fixtures
test-task-fixtures: ## Run the three task fixture regression modules (compile group e, 2 test threads)
	python3 scripts/ci_test_shards.py task-fixtures

test-resource-lint: ## Audit permanent test temp directories against the reasoned allowlist
	python3 scripts/check-test-temp-resources.py

test-concurrent: ## Run runtime lifecycle integration tests with Rust's default test threads
	@set -eu; \
	for test_target in $(CONCURRENT_TESTS); do \
		cargo test --test "$$test_target"; \
	done

test-concurrent-repeat: ## Repeat core concurrent lifecycle tests (CONCURRENT_REPEATS=3)
	@set -eu; \
	repeat=1; \
	while [ "$$repeat" -le "$(CONCURRENT_REPEATS)" ]; do \
		echo "Concurrent lifecycle test pass $$repeat/$(CONCURRENT_REPEATS)"; \
		for test_target in $(CONCURRENT_LIFECYCLE_TESTS); do \
			cargo test --test "$$test_target"; \
		done; \
		repeat=$$((repeat + 1)); \
	done

test-live: ## Run the baseline and configured-provider live smoke tests
	@printf '%s\n' \
		'Requires configured provider credentials and network access.' \
		'Runs two configured-chain baseline probes plus one smoke request per configured provider.' \
		'Test binaries: live_llm_baseline (selected tests), live_provider_smoke'
	cargo test --test live_llm_baseline live_llm_baseline_configured_chain_smoke -- --ignored --nocapture
	cargo test --test live_llm_baseline live_llm_baseline_tool_roundtrip -- --ignored --nocapture
	cargo test --test live_provider_smoke -- --ignored --nocapture

.PHONY: test-live-deepseek-web
test-live-deepseek-web: ## Run live LLM tool roundtrip with two paid DeepSeek web requests
	@printf '%s\n' \
		'Requires configured live LLM credentials and DEEPSEEK_API_KEY or the DeepSeek LLM credential.' \
		'Runs three paid LLM turns and two paid web requests; does not change runtime configuration or print credentials.' \
		'Test binary: live_deepseek_web'
	cargo test --test live_deepseek_web -- --ignored --nocapture

test-live-openai: ## Run OpenAI Responses and Chat Completions live tests
	@printf '%s\n' \
		'Requires configured OpenAI credentials and network access.' \
		'Test binaries: live_openai, live_openai_chat_completions'
	cargo test --test live_openai -- --ignored --nocapture
	cargo test --test live_openai_chat_completions -- --ignored --nocapture

test-live-anthropic: ## Run Anthropic and Anthropic-compatible live tests
	@printf '%s\n' \
		'Requires Anthropic/Claude auth plus any provider-specific credentials exercised by the compatible suite.' \
		'Compatible probes include DeepSeek, Xiaomi, Z.ai, BigModel, and MiniMax; the cache matrix may be high cost.' \
		'Test binaries: live_llm_baseline (Anthropic cache test), live_anthropic, live_anthropic_cache, live_anthropic_compatible'
	cargo test --test live_llm_baseline live_llm_baseline_anthropic_prompt_cache_hit -- --ignored --nocapture
	cargo test --test live_anthropic -- --ignored --nocapture
	cargo test --test live_anthropic_cache -- --ignored --nocapture
	@set -eu; \
	for live_test in $(ANTHROPIC_COMPATIBLE_LIVE_TESTS); do \
		cargo test --test live_anthropic_compatible "$$live_test" -- --exact --ignored --nocapture; \
	done

test-live-codex: ## Run OpenAI Codex live tests
	@printf '%s\n' \
		'Requires Codex CLI ChatGPT auth state, network access, and image support for the image probe.' \
		'Test binaries: live_codex, live_openai_codex_compact'
	cargo test --test live_codex -- --ignored --nocapture
	cargo test --test live_openai_codex_compact -- --ignored --nocapture

test-live-xai: ## Run xAI live tests
	@printf '%s\n' \
		'Requires configured xAI credentials and network access.' \
		'Test binary: live_xai'
	cargo test --test live_xai -- --ignored --nocapture

test-live-images: ## Run provider-backed image and vision live tests
	@printf '%s\n' \
		'Requires an OpenAI-compatible vision credential, a Volcengine Ark image credential, and an xAI credential, plus network access.' \
		'Test binaries: live_view_image, live_volcengine_image, live_xai_image'
	cargo test --test live_view_image -- --ignored --nocapture
	cargo test --test live_volcengine_image -- --ignored --nocapture
	cargo test --test live_xai_image -- --ignored --nocapture

test-live-runtime: ## Run end-to-end runtime and workspace-tool live tests
	@printf '%s\n' \
		'Requires the selected continuity/workspace model credentials, network access, and git.' \
		'Defaults: deepseek-anthropic/deepseek-v4-pro for continuity; configured default model for workspace tools.' \
		'Test binaries: live_prompt_continuity, live_workspace_tools'
	cargo test --test live_prompt_continuity -- --ignored --nocapture
	cargo test --test live_workspace_tools -- --ignored --nocapture

docker-build: ## Build the local Holon runtime image
	docker build --tag "$(DOCKER_IMAGE)" .

docker-smoke: docker-build ## Start the image and verify the real service readiness boundary
	scripts/docker-smoke.sh "$(DOCKER_IMAGE)"

docker-e2e: docker-build ## Run the release core Docker E2E suite with a real LLM
	python3 scripts/docker-e2e.py --image "$(DOCKER_IMAGE)" --skip-build --suite core

docker-e2e-scheduler-required: docker-build ## Run the deterministic scheduler release gate
	python3 scripts/docker-e2e.py --image "$(DOCKER_IMAGE)" --skip-build --profile scheduler-required --scheduler-matrix --timeout 120

docker-e2e-scheduler-live-canary: docker-build ## Run the real-model scheduler canary
	python3 scripts/docker-e2e.py --image "$(DOCKER_IMAGE)" --skip-build --profile scheduler-live-canary --scheduler-matrix --timeout 120

docker-e2e-validate: ## Validate the Docker E2E manifest and runner unit tests
	python3 scripts/docker-e2e.py --validate-manifest
	python3 scripts/docker-task-result-recovery.py --validate-manifest
	python3 -m unittest tests.test_docker_e2e_runner tests.test_scheduler_drill \
		tests.test_fallback_storm tests.test_continuation_interjection tests.test_continuation_cooldown \
		tests.test_docker_task_recovery tests.test_docker_identified_build tests.test_docker_route_throttle \
		tests.test_docker_timer_admission tests.test_docker_upgrade_history \
		tests.test_docker_e2e_shared_credential_delete tests.test_docker_previous_release

.PHONY: docker-e2e-task-result-fast docker-e2e-task-result-slow
docker-e2e-task-result-fast: ## Run owned exact/fallback drills with prebuilt isolated images
	python3 scripts/docker-task-result-recovery.py --image "$(DOCKER_IMAGE)" --python-image holon-openai-responses-stub:local --expected-revision "$$(git rev-parse HEAD)" --suite fast --timeout 180 --evidence-dir target/docker-e2e/task-result-fast

docker-e2e-task-result-slow: ## Run real 60/120/240/480-second recovery policy (up to 6h serial)
	python3 scripts/docker-task-result-recovery.py --image "$(DOCKER_IMAGE)" --python-image holon-openai-responses-stub:local --expected-revision "$$(git rev-parse HEAD)" --suite slow --timeout 3600 --evidence-dir target/docker-e2e/task-result-slow

.PHONY: docker-e2e-task-result-controlled
docker-e2e-task-result-controlled: ## Run canonical-order/sixth-source gates with the separately built test image
	python3 scripts/docker-task-result-recovery.py --image "$(DOCKER_IMAGE)" --python-image holon-openai-responses-stub:local --expected-revision "$$(git rev-parse HEAD)" --suite controlled --timeout 3600 --evidence-dir target/docker-e2e/task-result-controlled

docker-e2e-bootstrap: docker-build ## Run the opt-in browser-first setup + first-task E2E (needs a real API key)
	python3 scripts/docker-e2e.py --image "$(DOCKER_IMAGE)" --skip-build --case runtime-bootstrap-first-task

docker-live-acceptance: docker-e2e ## Compatibility alias for docker-e2e

fmt:
	cargo fmt
	cargo fmt --manifest-path crates/holon-runtime/Cargo.toml

fmt-check: ## Check formatting without modifying files
	cargo fmt --all -- --check
	cargo fmt --manifest-path crates/holon-runtime/Cargo.toml -- --check

lint: ## Run clippy
	cargo clippy --all-targets
	CARGO_TARGET_DIR="$(abspath $(or $(CARGO_TARGET_DIR),target))" cargo clippy --manifest-path crates/holon-runtime/Cargo.toml --all-targets

check: ## Quick local check (formatting + clippy + compile check)
	RUSTFLAGS="-D warnings" cargo check --all-targets
	RUSTFLAGS="-D warnings" CARGO_TARGET_DIR="$(abspath $(or $(CARGO_TARGET_DIR),target))" cargo check --locked --manifest-path crates/holon-runtime/Cargo.toml --all-targets

ci: web-ci conversation-sdk-ci fmt-check lint build snapshots-check test-resource-lint test ## Run the local deterministic CI subset (platform, Docker, coverage, and live gates are separate)

run:
	cargo run -- serve

clean: ## Remove Rust build artifacts
	cargo clean
