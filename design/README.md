# Icon sources

The drawings behind Nightport's icon, and the script that turns them into image files.

- `nightport.svg`: the icon at 96 px and up. `nightport-medium.svg` is used from 37 to 95 px, and `nightport-small.svg` at 36 px and below.
- `nightport-hero.svg`: the wide banner.
- `export.py`: writes every size into this folder and checks the results. Git ignores what it writes. The first line of the script says what to install.
- `Manrope.ttf`: the typeface for the name, under the SIL Open Font License (`OFL.txt`).

After changing a drawing, run `export.py`, then copy its output into the app:

| From `design/` | To `assets/` |
| --- | --- |
| `macos/Nightport.iconset/` | `AppIcon.iconset/` |
| `icon.ico` | `icon.ico` |
| `msix/Square44x44Logo.targetsize-256_altform-unplated.png` | `icon.png` |

The icon at the top of the main README, `docs/images/icon.png`, is `macos/Nightport.iconset/icon_256x256.png`.
