#!/usr/bin/env bash
# What the desktop pictures need on top of ../demo. Runs in the throwaway home after
# demo/setup.sh. Invented data only: the "photos" are drawn here.
set -e
photos=vaults/fs-photos/data/2025
rm "$photos/lake.txt"

# landscape <name> <sky top> <sky bottom> <far hills> <near hills> <water>
landscape() {
  convert -size 960x640 "gradient:$2-$3" \
    -fill '#fff4d6' -draw 'circle 700,170 700,118' \
    -fill "$4" -draw 'polygon 0,400 170,230 300,350 470,180 640,360 790,260 960,390 960,640 0,640' \
    -fill "$5" -draw 'polygon 0,440 220,340 420,440 660,370 960,450 960,640 0,640' \
    -fill "$6" -draw 'rectangle 0,470 960,640' \
    -strip "$photos/$1.png"
}
landscape lake   '#3d6fa5' '#f3c9a5' '#6f86a6' '#3f5873' '#5f8fb0'
landscape dunes  '#d98e5f' '#f8e0b0' '#c98a5a' '#a5673f' '#e0b583'
landscape forest '#7fb2c9' '#e6f0da' '#5f8f78' '#2f5d4a' '#78a9a0'

# The same file in two vaults, edited later in fs-docs: pushing LOCAL there is a conflict.
echo "Reading list for May." > local/reading-list.txt

# Fixed times from a past year, so a picture doesn't change with the day it is taken.
find local vaults -exec touch -d 2025-06-15T09:30:00Z {} +
touch -d 2025-05-02T18:00:00Z local/reading-list.txt
