# Wayland protocols

The Wayland protocols the window binds itself (DESIGN §4.1). `app/build.rs` runs
`wayland-scanner` on each to generate its client header and code at build time; the generated code
is compiled into `my-drive`.

| File | Protocol | Used for |
| --- | --- | --- |
| `xdg-activation-v1.xml` | `xdg_activation_v1`, staging | activating the window with the launch token another start passed on |

- **Version:** wayland-protocols 1.45, `staging/xdg-activation/xdg-activation-v1.xml`, unchanged.
- **Source:**
  `https://gitlab.freedesktop.org/wayland/wayland-protocols/-/raw/1.45/staging/xdg-activation/xdg-activation-v1.xml`,
  downloaded on 2026-12-15. The file is the same in every release since the protocol was added
  (1.21); distributions ship it as `/usr/share/wayland-protocols/staging/xdg-activation/` in
  `wayland-protocols-devel` (Fedora) and `wayland-protocols` (Debian). It is kept here so the
  build needs no protocols package and always generates from the same text.
- **Licence:** MIT, the notice in the file's `<copyright>` element, copied unchanged into
  `LICENSE` (which `THIRD-PARTY-LICENSES` includes).

| File | SHA-256 |
| --- | --- |
| `xdg-activation-v1.xml` | `d8418be2d5738d50aff788bef1c7574f33f26659aa045447ff2ef9b78c58fe01` |
