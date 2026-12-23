#!/bin/sh
# Regenerates the README's pictures. Needs ffmpeg, and opens a few Frolic windows for
# about a minute. See crates/frolic/src/record.rs for what the settings mean.
set -eu
cd "$(dirname "$0")/../.."
[ -n "${FROLIC_BIN:-}" ] || cargo build --release
bin=${FROLIC_BIN:-target/release/frolic}
out=docs/media
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# record <name> <example index> [SETTING=value ...]
record() {
    name=$1 preset=$2
    shift 2
    mkdir "$tmp/$name"
    env FROLIC_RECORD="$tmp/$name" FROLIC_PRESET="$preset" "$@" "$bin" >"$tmp/$name.log" 2>&1 ||
        { cat "$tmp/$name.log" >&2; return 1; }
}

# gif <name> <seconds to hold the last frame>
gif() {
    ffmpeg -v error -y -framerate 25 -i "$tmp/$1/%04d.png" -filter_complex \
        "tpad=stop_mode=clone:stop_duration=$2,scale=720:-1:flags=lanczos,split[a][b];[a]palettegen=max_colors=64:stats_mode=full[p];[b][p]paletteuse=dither=none:diff_mode=rectangle" \
        "$out/$1.gif"
}

# still <name> <width>
still() {
    ffmpeg -v error -y -i "$tmp/$1/0000.png" -vf "scale=$2:-1:flags=lanczos" "$out/$1.png"
}

wait_all() {
    for job in "$@"; do wait "$job"; done
}

clip="FROLIC_HIDE_UI=1 FROLIC_WINDOW=800x500"
# shellcheck disable=SC2086
{
    record drag 1 $clip FROLIC_FRAMES=80 FROLIC_LINES=70 FROLIC_SELECT="Bar 2" FROLIC_SWEEP=2,0,3,1 FROLIC_CAMERA=15,45,17 & a=$!
    record gears 10 $clip FROLIC_FRAMES=50 FROLIC_PLAY=1 FROLIC_SKIP=50 FROLIC_LINES=240 FROLIC_CAMERA=0,50,18 & b=$!
    record drop 11 $clip FROLIC_FRAMES=50 FROLIC_PLAY=1 FROLIC_LINES=150 & c=$!
    record compass 9 $clip FROLIC_FRAMES=70 FROLIC_PLAY=1 FROLIC_LINES=90 FROLIC_CAMERA=0,55,14 & d=$!
    wait_all $a $b $c $d
    record app 7 FROLIC_WINDOW=1440x900 FROLIC_LINES=160 & a=$!
    record halbach 5 $clip FROLIC_LINES=240 FROLIC_CAMERA=0,8,13 & b=$!
    record repelling 2 $clip FROLIC_LINES=200 FROLIC_CAMERA=0,35,18 & c=$!
    record horseshoe 4 $clip FROLIC_LINES=160 FROLIC_CAMERA=20,25,16 & d=$!
    wait_all $a $b $c $d
}

gif drag 0
gif gears 0
gif drop 1.5
gif compass 1
still app 1600
still halbach 1000
still repelling 1000
still horseshoe 1000
