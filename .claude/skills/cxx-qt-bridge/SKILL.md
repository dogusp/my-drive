---
name: cxx-qt-bridge
description: How my-drive connects its Rust core to Qt Quick with cxx-qt: QObjects, properties, invokables, signals, list models, threading, the build. Read before touching app/src or adding anything QML calls.
---

# The cxx-qt bridge

`cxx-qt` (by KDAB) generates Qt objects from Rust. Its API changes between minor versions: pin one
version in `Cargo.toml` and check every pattern below against **the book of that version**
(https://kdab.github.io/cxx-qt/book/) before using it.

## Shape of the bridge
- One `#[cxx_qt::bridge]` module per exposed object, in `app/src/bridge/`.
- QObjects (`#[qobject]`, registered for QML with `#[qml_element]`) hold only what the view binds:
  properties (`#[qproperty(...)]`), invokables (`#[qinvokable]`) that turn a user action into a
  core **command**, and signals (`#[qsignal]`) for one-off notices.
- Lists are list models: a QObject whose base is `QAbstractListModel`, overriding `rowCount`,
  `data` and `roleNames`; rows change only through `beginInsertRows`/`endInsertRows` and the other
  begin/end pairs, never by resetting the whole model for a small change.
- Models are **windows** onto the store: they hold the rows near the viewport and ask the core for
  more; they never hold a whole folder.

## Threads
- The Qt main thread owns every QObject. The core runs on Tokio threads.
- Core **events** reach a QObject through its `qt_thread()` handle: `queue(|qobject| ...)` runs the
  closure on the Qt thread. Never touch a QObject from another thread.
- Invokables never block: they send a command over a channel and return at once.

## Build
- `build.rs` uses `cxx_qt_build::CxxQtBuilder` with a QML module (URI, the Rust bridge files and the
  `.qml` files). Qt is found through `qmake` (`QMAKE` env var when several Qt versions exist).
- `cargo build` builds everything; no CMake.

## Rules
- No logic in the bridge beyond translating types: decisions live in `crates/core`.
- Rust strings cross as `QString`, ids as plain integers or strings, never pointers.
- A bridge change needs the app to be run once, and the QML that uses it exercised.
