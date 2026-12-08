CARGO := cargo

.PHONY: all build test fmt fmt-check clippy lint check clean run

all: build

build:
	$(CARGO) build --release

test:
	$(CARGO) test

fmt:
	$(CARGO) fmt

fmt-check:
	$(CARGO) fmt --all -- --check

clippy:
	$(CARGO) clippy --all-targets -- -D warnings

lint: fmt-check clippy

check: lint test

clean:
	$(CARGO) clean

run:
	$(CARGO) run --
