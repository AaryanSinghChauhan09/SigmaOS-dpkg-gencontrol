# SigmaOS-dpkg-gencontrol

dpkg-gencontrol-compatible binary control file generator

**Status:** Implemented · stability `beta` · rust · GPL-3.0-or-later

## Component Contract

- **Provides:** `dpkg-gencontrol`, `sigmaos-dpkg-gencontrol`
- **Depends on:** none declared
- **Test evidence:** `cargo test; tests/build-deb.sh PASS`
- **Next milestone:** KnownFacts dep simplification, build profiles (DEB_BUILD_PROFILES), get_control custom fields

## Overview

> `dpkg-gencontrol`-compatible binary control file generator

Generates `DEBIAN/control` files for binary packages from a source
package's `debian/control` + `debian/*.install`/`*.dirs`/`*.docs` metadata —
expanding `${source:Package}`-style substitutions and applying the package
stanzas that apply to the target architecture.

## Details

- **Kind:** binary + library (`sigmaos-dpkg-gencontrol`)
- **Language:** Rust
- **Maturity:** Implemented — `cargo test`; `tests/build-deb.sh` PASS
- **License:** GPL-3.0-or-later

## Build & Test

```sh
cargo build --release
cargo test
cargo clippy -- -D warnings
cargo fmt --check
tests/build-deb.sh
```

## Usage

```sh
sigmaos-dpkg-gencontrol [options]
```

See `--help` / `--version` for supported flags. Reads `debian/control` by
default; operates inside an unpacked source tree.

## What's next

KnownFacts dependency simplification, build profiles
(`DEB_BUILD_PROFILES`), and `get_control` custom fields — see
`COMPONENT.toml`.

## See Also

- [SigmaOS-dpkg-checkbuilddeps](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg-checkbuilddeps)
- [SigmaOS-debhelper](https://github.com/AaryanSinghChauhan09/SigmaOS-debhelper)

## Links

- [Repository](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg-gencontrol)
- [README](../README.md) · [AGENTS](../AGENTS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [SigmaOS Fleet Registry](https://github.com/AaryanSinghChauhan09/SigmaOS)
- [SigmaOS Documentation](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki)
