.PHONY: build-web build-release check clippy test build-x86_64 build-aarch64 build-armv7 cross-x86_64 cross-aarch64 cross-armv7 release-sign release-all clean

build-web:
	cd web && ([ -d node_modules ] || npm install) && npm run build

build-release: build-web
	cargo build --release

check: build-web
	RUSTFLAGS="-D warnings" cargo check --all-targets

clippy: build-web
	cargo clippy --all-targets -- -D warnings

test: build-web
	RUSTFLAGS="-D warnings" cargo test --all-targets -- --test-threads=4

build-x86_64: cross-x86_64
build-aarch64: cross-aarch64
build-armv7: cross-armv7

define build_target_bin
	@mkdir -p target dist
	@if command -v cargo-zigbuild >/dev/null 2>&1; then \
		cargo zigbuild --release --target $(1).2.31; \
	elif command -v zig >/dev/null 2>&1; then \
		printf '#!/usr/bin/env sh\nexec zig cc -target $(2) "$$@"\n' > target/zig-cc-$(3).sh; \
		printf '#!/usr/bin/env sh\nexec zig ar "$$@"\n' > target/zig-ar.sh; \
		chmod +x target/zig-cc-$(3).sh target/zig-ar.sh; \
		CC_$(subst -,_,$(1))="$(CURDIR)/target/zig-cc-$(3).sh" \
		AR_$(subst -,_,$(1))="$(CURDIR)/target/zig-ar.sh" \
		CARGO_TARGET_$(4)_LINKER="$(CURDIR)/target/zig-cc-$(3).sh" \
		cargo build --release --target $(1); \
	else \
		echo "[WARN] cargo-zigbuild/zig not found; falling back to host glibc linker for $(1)"; \
		cargo build --release --target $(1); \
	fi
	cp target/$(1)/release/swatch dist/swatch-linux-$(3)
	chmod 0755 dist/swatch-linux-$(3)
endef

cross-x86_64: build-web
	$(call build_target_bin,x86_64-unknown-linux-gnu,x86_64-linux-gnu.2.31,x86_64,X86_64_UNKNOWN_LINUX_GNU)

cross-aarch64: build-web
	$(call build_target_bin,aarch64-unknown-linux-gnu,aarch64-linux-gnu.2.31,aarch64,AARCH64_UNKNOWN_LINUX_GNU)

cross-armv7: build-web
	@if ! rustup target list --installed | grep -qx 'armv7-unknown-linux-gnueabihf'; then \
		echo "[SKIP] Thieu Rust target 'armv7-unknown-linux-gnueabihf'. De cai dat: rustup target add armv7-unknown-linux-gnueabihf"; \
	else \
		mkdir -p target dist; \
		if command -v cargo-zigbuild >/dev/null 2>&1; then \
			cargo zigbuild --release --target armv7-unknown-linux-gnueabihf.2.31; \
		elif command -v zig >/dev/null 2>&1; then \
			printf '#!/usr/bin/env sh\nexec zig cc -target arm-linux-gnueabihf.2.31 "$$@"\n' > target/zig-cc-armv7.sh; \
			printf '#!/usr/bin/env sh\nexec zig ar "$$@"\n' > target/zig-ar.sh; \
			chmod +x target/zig-cc-armv7.sh target/zig-ar.sh; \
			CC_armv7_unknown_linux_gnueabihf="$(CURDIR)/target/zig-cc-armv7.sh" \
			AR_armv7_unknown_linux_gnueabihf="$(CURDIR)/target/zig-ar.sh" \
			CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER="$(CURDIR)/target/zig-cc-armv7.sh" \
			cargo build --release --target armv7-unknown-linux-gnueabihf; \
		else \
			echo "[WARN] cargo-zigbuild/zig not found; falling back to host glibc linker for armv7"; \
			cargo build --release --target armv7-unknown-linux-gnueabihf; \
		fi; \
		cp target/armv7-unknown-linux-gnueabihf/release/swatch dist/swatch-linux-armv7; \
		chmod 0755 dist/swatch-linux-armv7; \
	fi

release-sign:
	@test -n "$(VERSION)" || (echo "Set VERSION=1.0.0 and BASE_URL=https://..." >&2; exit 1)
	@test -n "$(BASE_URL)" || (echo "Set BASE_URL=https://github.com/lucaslong24/SWatch/releases/download/v$(VERSION)" >&2; exit 1)
	./target/release/swatch release-sign --binaries-dir dist --version "$(VERSION)" --base-url "$(BASE_URL)" --output-dir dist --json

release-all: cross-x86_64 cross-aarch64 cross-armv7

clean:
	cargo clean
	rm -rf dist web/dist/*
	touch web/dist/.keep
