.PHONY: all build check test fmt clippy demo soak clean install

all: check test

build:
	cargo build --locked --release

check:
	cargo fmt --check
	cargo clippy --all-targets --locked -- -D warnings

test:
	cargo test --locked --release

fmt:
	cargo fmt

clippy:
	cargo clippy --all-targets --locked -- -D warnings

demo:
	cargo run --locked --release -- demo

soak: build
	python3 scripts/soak.py --binary target/release/shrinkgate --duration 4

install:
	cargo install --locked --path .

clean:
	cargo clean
