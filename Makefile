build:
	@cargo build --workspace

check:
	@cargo check --workspace --all-targets --all-features

fmt:
	@cargo +nightly fmt --all

lint:
	@cargo +nightly fmt --all -- --check
	@cargo clippy --workspace --all-targets --all-features -- -D warnings

test:
	@cargo nextest run --workspace --all-features
	@cargo test --workspace --all-features --doc

audit:
	@cargo audit
	@cargo deny check

ci: lint test audit

doc-backend:
	@if command -v clade >/dev/null 2>&1 && clade auth status --json 2>/dev/null | grep -q '"origin"'; then \
		echo clade; \
	elif command -v clade >/dev/null 2>&1; then \
		echo "clade is installed but not logged in: run 'clade login' (or 'clade doctor')" >&2; \
		exit 1; \
	else \
		echo local; \
	fi

check-agent-sync:
	@cmp -s CLAUDE.md AGENTS.md || { \
		echo "AGENTS.md must stay in sync with CLAUDE.md"; \
		echo "Update both files with the same shared project instructions."; \
		exit 1; \
	}
	@tmp_dir=$$(mktemp -d); \
	trap 'rm -rf "$$tmp_dir"' EXIT; \
	cp -R .claude/skills "$$tmp_dir/expected-skills"; \
	find "$$tmp_dir/expected-skills" -name SKILL.md -exec perl -0pi -e 's/CLAUDE\.md/AGENTS.md/g; s/Claude/Codex/g; s/claude/codex/g' {} +; \
	diff -ru --exclude agents "$$tmp_dir/expected-skills" .agents/skills || { \
		echo "Codex skills must stay in sync with Claude skills after Claude-to-Codex renaming."; \
		echo "Update .claude/skills first, then mirror the shared content into .agents/skills."; \
		exit 1; \
	}

update-submodule:
	@git submodule update --init --recursive --remote

.PHONY: build check fmt lint test audit ci doc-backend check-agent-sync release update-submodule

PREFIX ?= $(HOME)/.local
BALLAST_TARGET = $(shell cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
.PHONY: native install service-install
native:
	@mkdir -p "$(BALLAST_TARGET)/release"
	swiftc -O -target arm64-apple-macosx13.0 apps/server/src/pressure.swift -o "$(BALLAST_TARGET)/release/ballast-pressure"

install: native
	cargo build --locked --release -p ballast
	@mkdir -p "$(PREFIX)/bin"
	@for bin in ballast ballast-pressure; do \
		install -m 755 "$(BALLAST_TARGET)/release/$$bin" "$(PREFIX)/bin/.$$bin.new" && \
		mv -f "$(PREFIX)/bin/.$$bin.new" "$(PREFIX)/bin/$$bin" || exit 1; \
	done
	@ln -sfn ballast "$(PREFIX)/bin/ballastd"

service-install: install
	"$(PREFIX)/bin/ballast" service install

VERSION = $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
ARTIFACT = ballast-v$(VERSION)-aarch64-apple-darwin
DIST = $(BALLAST_TARGET)/ballast-dist
.PHONY: dist pages

dist:
	@test "$$(uname -sm)" = "Darwin arm64"
	@mkdir -p "$(DIST)"
	$(MAKE) install PREFIX="$(DIST)/$(ARTIFACT)"
	@cp LICENSE.md README.md README.zh-CN.md "$(DIST)/$(ARTIFACT)/"
	@cd "$(DIST)" && COPYFILE_DISABLE=1 tar -czf "$(ARTIFACT).tar.gz" "$(ARTIFACT)" && \
		shasum -a 256 "$(ARTIFACT).tar.gz" > "$(ARTIFACT).tar.gz.sha256"
	@echo "$(DIST)/$(ARTIFACT).tar.gz"

release: dist
	@test -z "$$(git status --porcelain)" && test "$$(git rev-parse HEAD)" = "$$(git rev-parse origin/master)"
	git tag -a "v$(VERSION)" -m "Ballast v$(VERSION)"
	git push origin "refs/tags/v$(VERSION)"
	gh release create "v$(VERSION)" --verify-tag --title "Ballast v$(VERSION)" --notes-file CHANGELOG.md \
		"$(DIST)/$(ARTIFACT).tar.gz" "$(DIST)/$(ARTIFACT).tar.gz.sha256"

pages:
	@test -z "$$(git status --porcelain -- site)"
	git subtree push --prefix=site origin gh-pages
