# Development

my-drive is built and run on Linux only. The owner develops on Fedora.

## Tools

| Tool | Version | Fedora | Debian / Ubuntu |
| --- | --- | --- | --- |
| Rust | latest stable, edition 2024 | `rustup` (https://rustup.rs) | the same |
| Qt | 6.8 or newer: Qt Quick, Qt Quick Controls | `qt6-qtbase-devel qt6-qtdeclarative-devel` | `qt6-base-dev qt6-declarative-dev`, and the QML modules the app loads at run time: `qml6-module-qtquick`, `qml6-module-qtquick-controls`, `qml6-module-qtquick-templates`, `qml6-module-qtquick-window`, `qml6-module-qtqml-workerscript` |
| Qt translation tools | `lupdate`, `lrelease` | `qt6-linguist` | `qt6-l10n-tools` |
| C++ compiler | the one Qt was built with | `gcc-c++` | `g++` |
| pkg-config | for `fuser`, phase 3 | `pkgconf` | `pkgconf` |
| Flatpak tooling | `flatpak-builder` | `flatpak-builder` | `flatpak-builder` |
| FUSE | `fuse3` and its development package, phase 3 | `fuse3-devel` | `libfuse3-dev` |

`cxx-qt` finds Qt through `qmake6` (set `QMAKE` to its full path when several Qt versions are
installed; on Debian check which package provides `qmake6` when the first container build runs).
The whole workspace builds with `cargo build`; no CMake is needed.

## Everyday commands (once M0 exists)

```bash
cargo run -p my-drived         # the daemon
cargo run -p my-drive          # the window (starts the daemon if it is not running)
cargo test --workspace         # all tests, no Qt needed for crates/
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

## Rules for changes

- One change, one purpose; its tests and its docs in the same commit.
- A new dependency needs a reason in the commit message. Prefer well-maintained crates with a licence
  compatible with GPL-3.0 (MIT, Apache-2.0, BSD, MPL-2.0, LGPL).
- Never commit a token, a password, real files or a client secret (the app has none).
