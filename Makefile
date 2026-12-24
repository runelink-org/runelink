.PHONY: migrate help fmt sqlx-prepare check build test test-e2e verify update lint dev dev-server

# Ensure commands work even when rustup has no default toolchain set.
# Users can override, e.g. `make check-server TOOLCHAIN=nightly`.
TOOLCHAIN ?= stable
CARGO ?= cargo

help:
	@echo "Available targets:"
	@echo "  fmt          - Format all crates"
	@echo "  sqlx-prepare - Update sqlx workspace metadata"
	@echo "  check        - Run cargo check on all crates"
	@echo "  build        - Build all crates"
	@echo "  test         - Run tests"
	@echo "  test-e2e     - Run end-to-end tests on new databases"
	@echo "  update       - Update the dependency lockfile"
	@echo "  lint         - Run Clippy on all targets and features"
	@echo "  verify       - Run formatting and all checks"
	@echo "  dev          - Run the dev processes, rebuilding on changes"
	@echo "  dev-server   - Run the dev hosts, rebuilding on changes"

fmt:
	$(CARGO) +$(TOOLCHAIN) fmt

sqlx-prepare:
	$(CARGO) +$(TOOLCHAIN) sqlx prepare --workspace

check:
	$(CARGO) +$(TOOLCHAIN) check

build:
	$(CARGO) +$(TOOLCHAIN) build

test:
	$(CARGO) +$(TOOLCHAIN) test $(TEST_ARGS)

# Needs the Postgres server at DATABASE_URL, as sqlx-prepare does, with a role
# that can create databases.
test-e2e:
	$(CARGO) +$(TOOLCHAIN) test --test e2e -- --include-ignored

verify: fmt sqlx-prepare lint build test test-e2e

# Apply schema changes before SQLx checks against a development database.
migrate:
	$(CARGO) +$(TOOLCHAIN) sqlx migrate run --source runelink-server/migrations

# Runs every dev process; add new ones as prerequisites and run with `make -j dev`.
dev: dev-server

dev-server:
	cd runelink-server && $(CARGO) +$(TOOLCHAIN) watch -cx run

update:
	$(CARGO) +$(TOOLCHAIN) update

lint:
	$(CARGO) +$(TOOLCHAIN) clippy $(CLIPPY_ARGS) --workspace --all-targets --all-features -- -D warnings
