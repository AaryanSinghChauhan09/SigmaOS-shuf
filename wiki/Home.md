# SigmaOS-shuf

shuf(1)-compatible random line/file shuffler

**Status:** Implemented · stability `beta` · rust · GPL-3.0-or-later

## Component Contract

- **Provides:** `shuf`
- **Depends on:** none declared
- **Test evidence:** `cargo test (17 AAA integration tests); differential vs GNU coreutils shuf 9.4: 240/240 randomized cases byte-identical with --random-source fixtures`
- **Next milestone:** Maintained

## Modules

- `ffi`

## Overview

`shuf(1)`-compatible random permutation / line shuffler — a faithful Rust
port of GNU coreutils `shuf` (9.4).

## Usage

```sh
shuf [OPTION]... [FILE]...
shuf -e [OPTION]... [ARG]...
shuf -i LO-HI [OPTION]...
```

Options:

- `-e, --echo`        treat each ARG as an input line
- `-i, --input-range=LO-HI`  act as if input were the sequence LO..HI
- `-n, --head-count=COUNT`  output at most COUNT lines
- `-o, --output=FILE` write result to FILE instead of stdout
- `-r, --repeat`      output lines indefinitely
- `-z, --zero-terminated`  line delimiter is NUL, not newline
- `--random-source=FILE`  get random bytes from FILE (default: getrandom)

With no FILE, or when FILE is `-`, read standard input.

## Fidelity

Byte-identical observable behaviour vs the reference `shuf` for the
supported option surface, verified by differential testing with fixed
`--random-source` fixtures (ISAAC-64 PRNG, gnulib randperm/randint/
randread ported exactly, including the sparse-permutation path for
large ranges and reservoir sampling for inputs > 8 MiB).

## Build & Test

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## License

GPL-3.0-or-later — see [LICENSE](../LICENSE).

## What's next

- Harden edge cases, extend differential tests against the reference behavior, and wire the component into the ISO image / dependent suites.
- Agent entry points: `AGENTS.md` (rules), `STATUS.md` (current state + fleet connections), `COMPONENT.toml` (contract), `wiki/` (full docs).

## See Also

- [SigmaOS](https://github.com/AaryanSinghChauhan09/SigmaOS) — fleet connector & registry
- [SigmaOS-meta](https://github.com/AaryanSinghChauhan09/SigmaOS-meta) — fleet status & agent guide
- [SigmaOS-ISO](https://github.com/AaryanSinghChauhan09/SigmaOS-ISO) — bootable images + installers

## Links

- [Repository](https://github.com/AaryanSinghChauhan09/SigmaOS-shuf)
- [README](../README.md) · [AGENTS](../AGENTS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [SigmaOS Fleet Registry](https://github.com/AaryanSinghChauhan09/SigmaOS)
- [SigmaOS Documentation](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki)
