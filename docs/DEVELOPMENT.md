# Development

## Tools

| Tool | Version | Where from |
| --- | --- | --- |
| Rust | latest stable, edition 2024 | `rustup` (https://rustup.rs) |
| Qt | Qt 6, the current LTS: Qt Quick, Qt Quick Controls | Linux: the distribution's packages or the Qt online installer; Windows and macOS: the Qt online installer, or `aqtinstall` |
| C++ compiler | what Qt was built with | Linux: GCC or Clang; Windows: MSVC (Visual Studio Build Tools); macOS: Xcode command-line tools |
| Flatpak tooling | `flatpak-builder` | Linux only, for packaging |
| FUSE | `fuse3` and its development package | Linux only, phase 3 |

`cxx-qt` finds Qt through `qmake` (set `QMAKE` to its full path when several Qt versions are
installed). The whole app builds with `cargo build`; no CMake is needed.

## Everyday commands (once M0 exists)

```bash
cargo run -p my-drive          # run the app
cargo test --workspace        # all tests, no Qt needed for crates/
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

## Rules for changes

- One change, one purpose; its tests and its docs in the same commit.
- A new dependency needs a reason in the commit message. Prefer well-maintained crates with a licence
  compatible with GPL-3.0 (MIT, Apache-2.0, BSD, MPL-2.0, LGPL).
- Never commit a token, a password, real files or a client secret (the app has none).
