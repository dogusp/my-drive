# Images

| File | Used for | Made from |
| --- | --- | --- |
| `app-icon.png` | the welcome page | `packaging/icons/io.github.dogusp.MyDrive.svg` at 192×192, three times the size it is drawn at |

The icon is bundled as a PNG because Qt draws SVG images only with its separate SVG module, which
the window does not otherwise need. After the icon changes, make it again (ImageMagick 7):

```bash
magick -background none -density 288 packaging/icons/io.github.dogusp.MyDrive.svg \
    -resize 192x192 -strip -define png:exclude-chunks=date,time \
    -define png:compression-level=9 app/resources/images/app-icon.png
```
