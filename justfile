# jarrah build & test automation — run bare `just` to list recipes.

# Verification gate — the merge bar (`just ci::check`)
mod ci '.just/ci'

# The gate's recipes live in shared.just so the `ci` module and this justfile
# can each import them; a module cannot see its parent's recipes.
import '.just/shared.just'

[default, private]
main:
	@just --list

# ---------------------------------------------------------------- build

# Build every workspace crate (debug)
[group('build')]
workspace-build:
	cargo build --workspace

# Build every workspace crate (release)
[group('build')]
workspace-build-release:
	cargo build --workspace --release

# Build everything
[group('build')]
build: workspace-build

# -------------------------------------------------------------- release

# Cutting a release is a trailer on an empty commit, not a recipe — see the
# Releases section of README.md. Only the version stamp lives here, because only
# the version stamp is repo-specific enough to get wrong quietly: the internal
# crates pin each other by version as well as by path (`jarrah-core = { path =
# "jarrah-core", version = "0.2.0" }`), so replacing only the
# `[workspace.package]` version — the obvious edit, and the one the rest of the
# fleet's release workflows make — leaves those requirements behind. A patch
# bump still resolves under caret semantics, so it looks fine right up until the
# first minor bump fails with "failed to select a version for the requirement".
# Replace every copy, then have cargo re-resolve the workspace to prove the
# manifest is coherent rather than merely edited.

# Stamp VERSION through the workspace manifest — what CI does before a release build
[group('build')]
release-stamp version: require-cargo
	#!/usr/bin/env bash
	set -euo pipefail
	old=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
	if [ -z "$old" ]; then
		echo "release-stamp: no \`version = \"…\"\` in Cargo.toml — has the manifest moved?" >&2
		exit 1
	fi
	# Escaped, so the dots in a version match dots and not any character.
	old_re=${old//./\\.}
	sed -i "s/version = \"$old_re\"/version = \"{{version}}\"/g" Cargo.toml
	if grep -q "version = \"$old_re\"" Cargo.toml; then
		echo "release-stamp: $old still present after stamping — the substitution missed something" >&2
		exit 1
	fi
	cargo metadata --format-version 1 > /dev/null
	echo "stamped {{version}} (was $old)"

# ----------------------------------------------------------------- test

# Regenerate jarrah-std/jrhi/std.jrhi after changing stdlib registrations
[group('test')]
jrhi-regen:
	JARRAH_REGEN_JRHI=1 cargo test -p jarrah-cli --test jrhi_gen

# Regenerate committed diagnostic/parser snapshots, then review with `git diff`
[group('test')]
snap-regen:
	JARRAH_REGEN_SNAP=1 cargo test -p jarrah-compiler

# Regenerate tests/fuel.snap (what each script costs to run), then review the diff
[group('test')]
fuel-regen:
	JARRAH_REGEN_FUEL=1 cargo test -p jarrah-cli --test fuel_snapshot

# Give random source text to the compiler for SECONDS (`just ci::check` runs a short, fixed part)
[group('test')]
fuzz-run seconds='300' seed='2':
	JARRAH_FUZZ_SECONDS={{seconds}} JARRAH_FUZZ_SEED={{seed}} cargo test -p jarrah-cli --test fuzz -- --nocapture

# Test everything
[group('test')]
test: workspace-test

# ---------------------------------------------------------------- check

# Card validation: format, lint, then the tests the changed files affect
# (TERRARIUM_CHANGED_FILES; unset runs every test and example, like ci::check)
[group('check')]
validate: workspace-fmt-check workspace-lint
	bash .just/affected-tests.sh

# Apply rustfmt to the workspace
[group('check')]
workspace-fmt:
	cargo fmt --all

# ------------------------------------------------------------------ run

# Start the jarrah REPL
[group('run')]
repl-start:
	cargo run -q -p jarrah-cli -- repl

# Run microbenchmarks vs Lua/Rhai/Rune (release profile)
[group('run')]
bench-run:
	cargo run --release -p jarrah-benchmarks

# ------------------------------------------------------------------ docs

# The docs site + Jarrah wskill are authored in wdoc and rendered by the `wcl`
# CLI (install: https://wcl.dev). These recipes need `wcl` v0.33.2-alpha on
# PATH, a tag of https://github.com/wiltaylor/wcl. Later versions do not fit:
# they have no `wdoc skill`, and they give type errors for these documents.

# Serve the docs site with live reload (/ = landing, /wskills/jarrah/ = reference)
[group('docs')]
docs-serve *ARGS:
	wcl wdoc serve docs/main.wcl {{ARGS}}

# Build the docs site into docs/_site/ (gitignored)
[group('docs')]
docs-build *ARGS:
	wcl wdoc build docs/main.wcl --out docs/_site {{ARGS}}

# Build the Jarrah skill into .claude/skills/jarrah/ (committed) from the Jarrah wskill
[group('docs')]
skill-build *ARGS:
	wcl wdoc skill docs/wskills/jarrah/wdoc/skill/main.wcl --out .claude/skills/jarrah {{ARGS}}

# Validate the wskill model and every projection template
[group('docs')]
wskill-check:
	wcl check docs/wskills/jarrah/wskill.wcl
	wcl check docs/wskills/jarrah/wdoc/book/main.wcl
	wcl check docs/wskills/jarrah/wdoc/skill/main.wcl
	@[ ! -f docs/wskills/jarrah/wdoc/presentation/main.wcl ] || wcl check docs/wskills/jarrah/wdoc/presentation/main.wcl
	@[ ! -f docs/wskills/jarrah/wdoc/training/main.wcl ] || wcl check docs/wskills/jarrah/wdoc/training/main.wcl
