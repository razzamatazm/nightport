#!/bin/sh
# Makes the JPEG decoder's test pictures. Needs ffmpeg, and Python with Pillow.
set -e
cd "$(dirname "$0")"
picture="-f lavfi -i testsrc2=size=96x72:rate=1 -frames:v 1"
for kind in 420 422 444; do
    ffmpeg -v error -y $picture -pix_fmt yuvj${kind}p -c:v mjpeg -q:v 3 -threads 1 $kind.jpg
done
ffmpeg -v error -y $picture 422r.png
python3 - <<'PY'
import os, subprocess
from PIL import Image
Image.open("422r.png").convert("RGB").save("422r.jpg", quality=92, subsampling="4:2:2", restart_marker_blocks=1)
os.remove("422r.png")
W, H = 96, 72
for name, cw, ch in (("422r", 48, 72), ("422", 48, 72), ("420", 48, 36), ("444", 96, 72)):
    command = ["ffmpeg", "-v", "error", "-flags", "bitexact", "-i", f"{name}.jpg", "-f", "rawvideo", "-"]
    raw = subprocess.run(command, capture_output=True, check=True).stdout
    assert len(raw) == W * H + 2 * cw * ch
    planes = raw[W * H : W * H + cw * ch], raw[W * H + cw * ch :]
    out = bytearray()
    for y in range(H):
        for x in range(0, W, 2):
            row = y * ch // H * cw
            u, v = (p[row + x // 2] if cw == 48 else (p[row + x] + p[row + x + 1] + 1) // 2 for p in planes)
            out += bytes((raw[y * W + x], u, raw[y * W + x + 1], v))
    open(f"{name}.yuyv", "wb").write(out)
PY
