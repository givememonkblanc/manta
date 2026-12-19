CARGO ?= $(HOME)/.cargo/bin/cargo

.PHONY: help build test lint fmt run repl hub node-demo install

help:
	@echo "rustcode workspace commands:"
	@echo "  make test       - Run all unit & E2E integration tests"
	@echo "  make lint       - Run cargo clippy (-D warnings)"
	@echo "  make build      - Build release binaries (rustcode, rustcode-hub, rustcode-node)"
	@echo "  make run        - Launch full-screen TUI coding agent"
	@echo "  make repl       - Launch lightweight line REPL"
	@echo "  make hub        - Start central Hub & Web Control Room (0.0.0.0:7700)"
	@echo "  make node-demo  - Connect a local virtual-screen demo node to Hub"
	@echo "  make install    - Install rustcode, rustcode-hub, rustcode-node into ~/.cargo/bin"

test:
	$(CARGO) test --workspace

lint:
	$(CARGO) clippy --workspace --all-targets -- -D warnings

fmt:
	$(CARGO) fmt --all

build:
	$(CARGO) build --workspace --release

run:
	$(CARGO) run -p rustcode-cli

repl:
	$(CARGO) run -p rustcode-cli -- --repl

hub:
	$(CARGO) run -p rustcode-hub -- --bind 0.0.0.0:7700

node-demo:
	$(CARGO) run -p rustcode-node -- --hub ws://127.0.0.1:7700/ws/node --name demo-pc --virtual-screen

install:
	$(CARGO) install --path apps/cli
	$(CARGO) install --path apps/hub
	$(CARGO) install --path apps/node
