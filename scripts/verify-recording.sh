#!/bin/sh
# Summarise a recording: streams, real frame rate, pixel shape, audio level.
# Usage: scripts/verify-recording.sh FILE.mp4 [FRAME.png]
# With a second argument, also saves the frame half a second from the end.
set -eu
file=$1

ffprobe -v error -show_entries \
    stream=codec_type,codec_name,width,height,sample_aspect_ratio,display_aspect_ratio,nb_frames,duration,sample_rate,channels \
    -of compact=p=0 "$file"

ffprobe -v error -select_streams v:0 -show_entries stream=nb_frames,duration -of csv=p=0 "$file" |
    awk -F, '$2 > 0 { printf "video: %.2f frames per second written\n", $1 / $2 }'

# -91 dB is digital silence: no sound reached the file.
ffmpeg -v info -i "$file" -vn -af volumedetect -f null - 2>&1 |
    sed -n 's/.*\(mean_volume\|max_volume\): \(.*\)/audio \1: \2/p'

if [ -n "${2:-}" ]; then
    ffmpeg -v error -y -sseof -0.5 -i "$file" -frames:v 1 "$2"
    echo "frame saved to $2"
fi
