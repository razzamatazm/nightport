#!/bin/sh
# Summarise a recording: streams, real frame rate, pixel shape, audio level.
# Usage: scripts/verify-recording.sh FILE.mp4 [FRAME.png]
# With a second argument, also saves the frame half a second from the end.
set -eu
file=$1

ffprobe -v error -show_entries \
    stream=codec_type,codec_name,width,height,sample_aspect_ratio,display_aspect_ratio,nb_frames,duration,sample_rate,channels \
    -of compact=p=0 "$file"

# Where each track starts and ends. The sound should end within a tenth of
# a second of the picture.
for stream in v:0 a:0; do
    ffprobe -v error -select_streams $stream -show_entries packet=pts_time -of csv=p=0 "$file" |
        awk -v s=$stream 'NR == 1 { first = $1 } { last = $1; n++ }
            END { if (n) printf "%s: %d packets, %.3f to %.3f s%s\n", s, n, first, last,
                (s == "v:0" && last > first) ? sprintf(", %.2f frames per second", (n - 1) / (last - first)) : "" }'
done

# -91 dB is digital silence: no sound reached the file.
ffmpeg -v info -i "$file" -vn -af volumedetect -f null - 2>&1 |
    sed -n -E 's/.*(mean_volume|max_volume): (.*)/audio \1: \2/p'

if [ -n "${2:-}" ]; then
    ffmpeg -v error -y -sseof -0.5 -i "$file" -frames:v 1 "$2"
    echo "frame saved to $2"
fi
