# Inter

The window's only typeface (DESIGN §3.2), bundled so text looks the same on every desktop.

- **Version:** Inter 4.1, released 2024-11-16 by Rasmus Andersson.
- **Source:** the release's own archive,
  `https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip`; the three files are
  `extras/ttf/Inter-Regular.ttf`, `extras/ttf/Inter-SemiBold.ttf` and `extras/ttf/Inter-Bold.ttf`
  from it, unchanged, and `LICENSE.txt` is the archive's own.
- **Checksum:** the release publishes none (GitHub reports no digest for the asset), so there was
  nothing to verify the download against. The archive as downloaded on 2026-12-15 had SHA-256
  `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e`; anyone updating the files
  can compare against it.
- **Licence:** SIL Open Font License 1.1 (`LICENSE.txt`). The OFL allows bundling the fonts
  with any software, this GPL-3.0-or-later program included; the fonts themselves stay under the
  OFL. They are not renamed or modified, so the Reserved Font Name clause does not apply.

| File | SHA-256 |
| --- | --- |
| `Inter-Regular.ttf` | `40d692fce188e4471e2b3cba937be967878f631ad3ebbbdcd587687c7ebe0c82` |
| `Inter-SemiBold.ttf` | `78a843fade9d4612a5567302fb595b56976eb5fcebf4fea5a5912d638bafcde3` |
| `Inter-Bold.ttf` | `288316099b1e0a47a4716d159098005eef7c0066921f34e3200393dbdb01947f` |
| `LICENSE.txt` | `262481e844521b326f5ecd053e59b98c8b2da78c8ee1bdbb6e8174305e54935a` |

Only the three weights the window uses are bundled (400, 600 and 700), as static files, so each
`font.weight` maps to exactly one file.
