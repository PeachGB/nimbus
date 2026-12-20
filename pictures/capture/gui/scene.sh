#!/usr/bin/env bash
# Runs inside the `display` container: starts nimbus-gui on a virtual screen, works it with
# a real pointer and saves the window. `scene.sh <scene>` writes /tmp/shots/nimbus-gui-<scene>.png.
set -e
scene=$1
width=2000 height=1200 # a 1000x600 window, drawn at twice the size so it stays sharp

# The screen as a checksum, to notice when something changes.
screen() { import -silent -window root rgb:- | md5sum; }

# Waits until the screen has stayed the same for about a second.
settle() {
  local still=0 before now
  before=$(screen)
  for _ in $(seq 60); do
    sleep 0.3
    now=$(screen)
    [ "$now" = "$before" ] && still=$((still + 1)) || still=0
    [ "$still" -lt 3 ] || return 0
    before=$now
  done
  echo "$scene: the screen never stopped changing" >&2
  return 1
}

# Clicks at x y, in window points, then parks the pointer so nothing looks hovered. Fails if
# the click itself changed nothing: then a button has moved and the numbers below need updating.
click() {
  local hovered
  xdotool mousemove $(($1 * 2)) $(($2 * 2))
  settle
  hovered=$(screen)
  xdotool click 1
  settle
  [ "$hovered" != "$(screen)" ] || { echo "$scene: clicking $1,$2 did nothing" >&2; return 1; }
  xdotool mousemove $((width - 1)) $((height - 1))
  settle
}

mkdir -p "$HOME/.local/state/nimbus" "$XDG_RUNTIME_DIR" /tmp/shots
chmod 700 "$XDG_RUNTIME_DIR"
cp -r --preserve=timestamps,mode /demo/. "$HOME/"
cd "$HOME"
./setup.sh && rm setup.sh
/gui/setup.sh
if [ "$scene" = sync ]; then
  # A push leaves hash files in LOCAL's folders, which makes them modified today. The layout
  # shows LOCAL as a grid, which has no dates, so the picture stays the same every day.
  # One vault to sync with, so its row is the first and the click at 200,394 below always
  # lands on fs-docs' Push.
  for vault in cmd-vault fs-photos nested; do nimbus-cli forget "$vault"; done
fi
# The same file the app saves its window layout in: which panels are open, and where.
cp "/gui/layouts/$scene.json" .local/state/nimbus/gui-layout.json

Xvfb "$DISPLAY" -screen 0 "${width}x${height}x24" -nolisten tcp &
for _ in $(seq 50); do xdotool getdisplaygeometry > /dev/null 2>&1 && break; sleep 0.1; done
nimbus-gui &
window=$(timeout 30 xdotool search --sync --onlyvisible --name '^Nimbus$')
xdotool windowmove "$window" 0 0 windowsize "$window" "$width" "$height" windowfocus "$window"
settle

case $scene in
  split) click 555 285 ;; # lake.png, so Details previews it
  sync) click 200 394 ;;  # Push, in the fs-docs row
  *) echo "no such scene: $scene" >&2; exit 1 ;;
esac
import -silent -window "$window" -strip -define png:exclude-chunks=date,time "/tmp/shots/nimbus-gui-$scene.png"
