CARGO := cargo

.PHONY: all build test fmt fmt-check clippy lint clean run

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

clean:
	$(CARGO) clean

run:
	$(CARGO) run --
