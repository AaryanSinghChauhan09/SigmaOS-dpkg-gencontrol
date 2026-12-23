# AGENTS.md — SigmaOS-dpkg-gencontrol

## Build & Test

```sh
cargo build
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

## Rules

- No unsafe code (`#![forbid(unsafe_code)]`).
- No hardcoded secrets — env vars or secret manager only.
- GPL-3.0-or-later. SigmaOS identity only; no upstream project references.
- Single `main` branch; feature branches only for work needing tests.
- Tests follow AAA pattern.
- Component manifest: `COMPONENT.toml`. Interconnect: `tools-sigmaos.sh`.
- NO DEMO & NO STUB — real working code only.

## Component notes

- `dpkg-gencontrol`-compatible binary `DEBIAN/control` generator:
  deb822 parse, changelog version, substvars (`name=value`, `?=`,
  `${var}` expansion, auto `binary:Version`/`source:*`/`Arch`/
  `vendor:*`/`S:*`/`source:Synopsis` vars), dep-field parse with
  arch/profile qualifier evaluation, `Installed-Size` KiB scan,
  `-D`/`-U`/`-V`/`-T`/`-p`/`-c`/`-l`/`-v`/`-P`/`-n`/`-O` options,
  canonical CTRL_DEB field ordering, `debian/files` update.
- Differential-verified byte-identical against real dpkg-gencontrol
  1.22.6 (dpkg-dev) on multi-package fixtures.

## Repository Skill

- Read `.agents/skills/sigmaos-dpkg-gencontrol-maintenance/SKILL.md` before changing code, tests, manifests, or documentation.
- Also load `~/.agents/skills/sigmaos-universal-component-maintenance/SKILL.md` (universal rules for all SigmaOS repos).
- Also load `~/.agents/skills/sigmaos-engineering-principles-extended/SKILL.md` (domain-specific rules).
- Also load `.agents/skills/sigmaos-debian-mint-parity/SKILL.md`, `.agents/skills/sigmaos-testing-and-verification/SKILL.md`, and `.agents/skills/sigmaos-docs-wiki-and-security/SKILL.md`.
