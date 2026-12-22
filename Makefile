.PHONY: build-web build-server stage-extension build-extension package-vsix check

SERVER := cursor-server
ifeq ($(OS),Windows_NT)
SERVER := cursor-server.exe
endif

build-web:
	npm --prefix apps/web run build

build-server:
	cargo build --release --locked --bin cursor-server

stage-extension: build-web build-server
	rm -rf apps/extension/web apps/extension/bin
	mkdir -p apps/extension/bin
	cp -R apps/web/dist apps/extension/web
	cp target/release/$(SERVER) apps/extension/bin/$(SERVER)

build-extension:
	npm --prefix apps/extension run build

package-vsix: stage-extension build-extension
	npm --prefix apps/extension run package

check:
	cargo fmt --check
	cargo clippy --workspace --all-targets -- -D warnings
	cargo test --workspace
	npm --prefix apps/web run check
	npm --prefix apps/extension run typecheck
	npm --prefix apps/extension run build
