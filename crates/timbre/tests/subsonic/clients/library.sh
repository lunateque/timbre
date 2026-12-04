#!/bin/sh
# Builds the client-trace library: `library.sh <out-dir> <seconds> [sample-rate]`.
# The checked-in copy is `library.sh library 5 8000`; the manual stand uses
# `90 22050` so clients have something to seek in.
# Traces name albums, artists and songs by tag, so both copies replay the same trace.
set -eu
out=$1
secs=$2
rate=${3:-22050}
mkdir -p "$out"
cd "$out"

freq=200
tone() {
    file=$1
    shift
    freq=$((freq + 37))
    mkdir -p "$(dirname "$file")"
    ffmpeg -hide_banner -loglevel error -y -f lavfi \
        -i "sine=frequency=$freq:sample_rate=$rate:duration=$secs" \
        "$@" -fflags +bitexact -flags:a +bitexact "$file"
}
cover() {
    ffmpeg -hide_banner -loglevel error -y -f lavfi -i "color=c=$2:s=64x64" \
        -frames:v 1 -update 1 -threads 1 "$1"
}

a="Aurora Fields/First Light"
for n in 1 2 3; do
    title=$(echo "Dawn|Meridian|Afterglow" | cut -d'|' -f$n)
    tone "$a/0$n $title.flac" -c:a flac -metadata title="$title" -metadata artist="Aurora Fields" \
        -metadata album_artist="Aurora Fields" -metadata album="First Light" -metadata track="$n/3" \
        -metadata date=2019 -metadata genre=Ambient
done
cover "$a/cover.png" teal
printf '[00:01.00]First light on the water\n[00:03.00]Hold the line\n' > "$a/01 Dawn.lrc"

a="Kestrel/Night Train"
cover night.png navy
for n in 1 2; do
    title=$(echo "Platform|Signal (feat. Aurora Fields)" | cut -d'|' -f$n)
    artists=$(echo "Kestrel|Kestrel;Aurora Fields" | cut -d'|' -f$n)
    tone "$a/0$n $title.mp3" -i night.png -map 0:a -map 1:v -c:a libmp3lame -b:a 32k \
        -c:v png -disposition:v attached_pic -id3v2_version 3 \
        -metadata title="$title" -metadata artist="$(echo "$artists" | sed 's/;/ feat. /')" \
        -metadata ARTISTS="$artists" -metadata album_artist=Kestrel -metadata album="Night Train" \
        -metadata track="$n/2" -metadata date=2021 -metadata genre=Electronic
done
rm night.png

a="Kestrel/Static"
tone "$a/01 Noise Floor.m4a" -c:a aac -b:a 24k -metadata title="Noise Floor" -metadata artist=Kestrel \
    -metadata album_artist=Kestrel -metadata album=Static -metadata track=1 -metadata date=2023 \
    -metadata genre=Electronic

a="Harbor Sessions"
n=0
for pair in "Low Tide|Mira Holt" "Fog Horn|Kestrel" "Quay|Сияние"; do
    n=$((n + 1))
    title=${pair%%|*}
    artist=${pair#*|}
    tone "$a/0$n $title.opus" -c:a libopus -b:a 16k -metadata title="$title" -metadata artist="$artist" \
        -metadata album_artist="Various Artists" -metadata album="Harbor Sessions" \
        -metadata compilation=1 -metadata track="$n/3" -metadata date=2022 -metadata genre=Jazz
done
cover "$a/folder.png" orange

a="Сияние/Тишина"
tone "$a/01 Ночь.ogg" -c:a libvorbis -q:a 2 -metadata title="Ночь" -metadata artist="Сияние" \
    -metadata album_artist="Сияние" -metadata album="Тишина" -metadata track=1 -metadata date=2024 \
    -metadata genre=Ambient
cover "$a/cover.png" purple
