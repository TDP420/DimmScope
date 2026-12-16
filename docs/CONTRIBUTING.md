# Contributing to DimmScope

Thanks for your interest! Bug reports, especially ones that include a JSON
report from a machine with known-bad memory, are very welcome.

## Development setup

```bash
rustup target add x86_64-unknown-uefi   # only needed for the UEFI crate
cargo build
cargo test
```

Before opening a pull request, run what CI runs:

```bash
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo clippy -p dimmscope-boot --target x86_64-unknown-uefi -- -D warnings
cargo test
cargo doc --no-deps
```

or simply `make quality`.

CI tests Linux and Windows only. macOS is not tested or maintained by the
project; if you need it, add `macos-latest` to the `test` job's matrix in
`.github/workflows/ci.yml` in your fork.

Plain `cargo` commands use the workspace's `default-members`, which leave out
the UEFI-only `dimmscope-boot` crate. Don't use `--workspace` for host builds.

## Guidelines

- **Every `unsafe` block needs a `// SAFETY:` comment** explaining why it is
  sound.
- **New test patterns** must implement `run_on<M: Memory>` and be added to the
  fault-injection tests in `crates/dimmscope-core/src/algorithms.rs`. A pattern
  has to pass on fault-free memory and detect the faults it claims to.
- Memory reads and writes in patterns must go through `Memory` /
  `SliceMemory`, never through plain slice indexing, or the compiler may
  optimise them away.
- Library crates return errors instead of panicking. Use `expect` only with a
  message explaining why the case cannot happen.
- Keep the README and `docs/` in step with behaviour changes.

## Fuzzing

```bash
cargo install cargo-fuzz
cd fuzz && cargo +nightly fuzz run fuzz_config_parser
```

## License

By contributing, you agree that your contributions are licensed under
GPL-3.0-only.
