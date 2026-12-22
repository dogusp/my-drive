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
| `chevron-right.svg` | an expander's chevron | `2758143d7b2434e4aa7307dfd34405c87909ff4052f21b5f3f40d45224b4f19b` |
| `circle-exclamation-point.svg` | a problem on this computer, a full OneDrive (Lucide's alias: `circle-alert`) | `ce3e98b7a03b78c0071131df42466e4e1ff5187fccad30e739ec9ce951cf685a` |
| `clock.svg` | Microsoft asked to wait | `e9d3e3acf4d1c280fcf8092293439dc0a4756a908ceb859de144b12451cd1cb9` |
| `cloud.svg` | an account that doesn't sync yet | `dbc7ed03240659b66d88b7a54c46bca564f432b165c91f934adfdd0b3a9eef11` |
| `cloud-check.svg` | the account is already added | `9c4a27648d72679fabc4c7d96337151620a36dfad4e439011030cf25d8e2ecbb` |
| `cloud-exclamation-point.svg` | the daemon runs but isn't answering | `54a81ea9367c151bb1bb572879988048ffff5f072feee467da54bde97117ef2a` |
| `cloud-off.svg` | the daemon stopped | `f1fa323fe513c96400971a5dac55823d88e41cc2c8cc9219c3ca4c62d46ebe62` |
| `copy.svg` | copying the redirect address | `ea80e566c7a12628a447cb53179b19aea4f60b9143e2becd0d0f20bf260e5718` |
| `key-round.svg` | the password store and its keyrings | `f8cdea843754ed360e36b04bf6aa2c2b3610935dd39ffc685a36c4d0a05be248` |
| `log-in.svg` | signed out, signing in | `80c1d2a429824e86166775e3f81e84bd9e5630ed5da85d209eb87d91ccd3e936` |
| `plus.svg` | Add account | `7f6af73bf1ff6c4bca3f18351c8d1bdec6749c0c2530c4de5da85d520c21df17` |
| `settings.svg` | Settings | `0ae27fd0f81999229e3127ac96c5b32edfea448e291d509e76212b917551d66b` |
| `shield-exclamation-point.svg` | the daemon's name has an owner that failed the owner check, an organisation or a client ID refused (Lucide's alias: `shield-alert`) | `803008bc82bc53984204730f0bfc1ef5b20c8a7c588b9779948c691e03158c5c` |
| `triangle-exclamation-point.svg` | a warning, an almost full OneDrive (Lucide's alias: `triangle-alert`) | `4866f38b8560d410f21e3226413e0b77997b6dfbb6931fadfe0a0d5aef9ffeb4` |
| `unplug.svg` | no session bus | `469819bc5dbdb54f9c1ccc06415f45c73b995b567016f07fb560af1eeeb0cf2e` |
| `LICENSE` | | `b495047bd93a9b06913511076f504daba17d5bbeb3e0650f3bb53a4220329c57` |

A new icon is added by copying its SVG from the same release, adding it to `ICONS` in
`app/src/icons.rs` and to this table.
