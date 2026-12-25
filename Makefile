CARGO ?= $(HOME)/.cargo/bin/cargo

.PHONY: help build test lint fmt run repl hub node-demo install install-manta

help:
	@echo "Manta workspace commands:"
	@echo "  make test       - Run all unit & E2E integration tests"
	@echo "  make lint       - Run cargo clippy (-D warnings)"
	@echo "  make build      - Build release binaries (manta, manta-hub, manta-node)"
	@echo "  make run        - Launch full-screen TUI coding agent"
	@echo "  make repl       - Launch lightweight line REPL"
	@echo "  make hub        - Start central Hub & Web Control Room (127.0.0.1:7700)"
	@echo "  make node-demo  - Connect a local virtual-screen demo node to Hub"
	@echo "  make install    - Install manta, manta-hub, manta-node into ~/.cargo/bin"
	@echo "  make install-manta - Build release CLI and atomically install into ~/.local/bin/manta"

test:
	$(CARGO) test --workspace

lint:
	$(CARGO) clippy --workspace --all-targets -- -D warnings

fmt:
	$(CARGO) fmt --all

build:
	$(CARGO) build --workspace --release

run:
	$(CARGO) run -p manta-cli

repl:
	$(CARGO) run -p manta-cli -- --repl

hub:
	$(CARGO) run -p manta-hub -- --bind 127.0.0.1:7700

node-demo:
	$(CARGO) run -p manta-node -- --hub ws://127.0.0.1:7700/ws/node --name demo-pc --virtual-screen

install:
	$(CARGO) install --path apps/cli
	$(CARGO) install --path apps/hub
	$(CARGO) install --path apps/node

install-manta:
	$(CARGO) build -p manta-cli --release
	install -m 755 target/release/manta $(HOME)/.local/bin/manta.tmp
	mv $(HOME)/.local/bin/manta.tmp $(HOME)/.local/bin/manta
