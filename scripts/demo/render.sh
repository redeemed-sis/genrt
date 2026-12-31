#!/bin/sh
# Render a presentation copy of record.py's 80x24 Pi console session.
set -eu

if [ "$#" -ne 2 ] || [ "$1" -ef "$2" ] || [ -d "$2" ]; then
    echo "usage: $0 input.cast output.gif" >&2
    exit 2
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# Commands start with a letter; subsequent keystrokes echo one printable
# byte at a time. Don't slow down U-Boot's dots and TFTP progress marks.
jq -cn '
    input,
    foreach inputs as $event (
        {last: 0, shift: 0, typing: false};
        (if .typing then "^[ -~]$" else "^[a-zA-Z]$" end) as $echo |
        ($event[2] | test($echo)) as $key |
        (if .typing and $key then 0.080
         elif .typing then 0.220
         elif $key then 0.650
         else 0 end) as $gap |
        .shift += ([0, .last + $gap - $event[0]] | max) |
        .last = $event[0] | .typing = $key;
        [$event[0] + .shift, $event[1], $event[2]]
    )
' "$1" > "$tmp/playback.cast"

# 26 px line height at 21 px avoids resampling the glyphs vertically.
agg --font-family "Nimbus Mono PS" --font-size 21 --line-height 1.2381 \
    --fps-cap 25 --last-frame-duration 4 \
    --theme 181818,d8d8d8,181818,ed5423,5bd99b,f7c05b,6baedb,c3a4ed,7ed2dc,d8d8d8 \
    "$tmp/playback.cast" "$tmp/terminal.gif"

# Remove agg's padding and fit the text grid to the static window frame.
window=$(dirname "$0")/window.svg
frame='[0:v]format=rgb24,scale=1066:650,crop=1040:624,
       pad=1084:720:22:48:color=black[screen];
       [screen][1:v]overlay=format=rgb,format=rgb24'

# Generate the palette separately so FFmpeg need not buffer the whole boot.
ffmpeg -v error -i "$tmp/terminal.gif" -i "$window" \
    -filter_complex "$frame,palettegen=max_colors=64" -frames:v 1 "$tmp/palette.png"
ffmpeg -v error -i "$tmp/terminal.gif" -i "$window" -i "$tmp/palette.png" \
    -filter_complex "$frame[colored];[colored][2:v]paletteuse=dither=none:diff_mode=rectangle" \
    -fps_mode passthrough -final_delay 400 "$tmp/demo.gif"
mv "$tmp/demo.gif" "$2"
