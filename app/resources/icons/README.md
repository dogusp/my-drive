# Lucide icons

The outline icons the window draws (DESIGN §2). `app/src/icons.rs` turns each SVG into path
data at run time, and QML strokes it in a theme colour, so one file serves light, dark and high
contrast.

- **Version:** Lucide 1.92.0, released 2026-12-15.
- **Source:** the release asset
  `https://github.com/lucide-icons/lucide/releases/download/1.92.0/lucide-icons-1.92.0.zip`,
  whose published digest
  `sha256:07e47b853f0cb9b729de0d872506543e30ff30b9cbb087d712f8d6c1e4d1e907` matched the
  download. The SVGs are copied from it unchanged.
- **Licence:** ISC, with the parts that came from Feather under MIT (`LICENSE`, from
  `https://raw.githubusercontent.com/lucide-icons/lucide/1.92.0/LICENSE`); both are compatible
  with GPL-3.0-or-later.

| File | Used for | SHA-256 |
| --- | --- | --- |
| `cloud-check.svg` | the daemon is running | `9c4a27648d72679fabc4c7d96337151620a36dfad4e439011030cf25d8e2ecbb` |
| `cloud-exclamation-point.svg` | the daemon runs but isn't answering | `54a81ea9367c151bb1bb572879988048ffff5f072feee467da54bde97117ef2a` |
| `cloud-off.svg` | the daemon stopped | `f1fa323fe513c96400971a5dac55823d88e41cc2c8cc9219c3ca4c62d46ebe62` |
| `shield-exclamation-point.svg` | the daemon's name has an owner that failed the owner check (Lucide's alias: `shield-alert`) | `803008bc82bc53984204730f0bfc1ef5b20c8a7c588b9779948c691e03158c5c` |
| `unplug.svg` | no session bus | `469819bc5dbdb54f9c1ccc06415f45c73b995b567016f07fb560af1eeeb0cf2e` |
| `LICENSE` | | `b495047bd93a9b06913511076f504daba17d5bbeb3e0650f3bb53a4220329c57` |

A new icon is added by copying its SVG from the same release, adding it to `ICONS` in
`app/src/icons.rs` and to this table.
