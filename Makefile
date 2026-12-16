.PHONY: build build-release gui uefi test lint lint-uefi docs fmt check quality fuzz clean

CARGO ?= cargo

# Plain cargo commands use the workspace `default-members`, which excludes
# the UEFI-only dimmscope-boot crate.

build:
	$(CARGO) build

build-release:
	$(CARGO) build --release

gui:
	$(CARGO) run --release -p dimmscope-gui

uefi:
	$(CARGO) build -p dimmscope-boot --target x86_64-unknown-uefi --release

test:
	$(CARGO) test

lint:
	$(CARGO) clippy --all-targets -- -D warnings

lint-uefi:
	$(CARGO) clippy -p dimmscope-boot --target x86_64-unknown-uefi -- -D warnings

docs:
	$(CARGO) doc --no-deps

fmt:
	$(CARGO) fmt --all

check:
	$(CARGO) fmt --all --check

# Everything CI checks (except the nightly fuzz job and cargo-audit).
quality: check lint lint-uefi test docs uefi

# Requires nightly and cargo-fuzz.
fuzz:
	cd fuzz && $(CARGO) +nightly fuzz run fuzz_config_parser -- -max_total_time=60

clean:
	$(CARGO) clean
