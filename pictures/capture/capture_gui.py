#!/usr/bin/env python3
"""Regenerate the nimbus-gui screenshots on a virtual screen, inside a container.

  python3 capture_gui.py --bin <folder> --out <folder>

  --bin  holds nimbus-gui and nimbus-cli, built for Linux by the `build` image.
  --out  where the .png files go.

Needs Docker, Python 3.9 or newer and the `display` image (see README.md). As in
capture_terminal.py, the container has no network, no capabilities and only copies of the
folders it shows, and your own screen is never captured. Look at
every image before using it: this script cannot read the text in them.
"""
import argparse
import os
import re
import secrets
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True # no __pycache__ beside the pictures
from capture_terminal import MAX_OUTPUT, die, pictures, real_folder, stage, write

IMAGE = "nimbus-gui-display"
SCENES = ("split", "sync")
SECONDS = 120
HERE = Path(__file__).resolve().parent

# fd 3 carries the result. Programs run without it, so their output cannot mix in.
INSIDE = """
set -e
exec 3>&1 1>&2
/gui/scene.sh "$1" 3>&-
tar -c --format=ustar -C /tmp/shots -- "$2" >&3
"""


def run(scene, image, mounts):
    """Run one scene. Returns the raw result, a tar with one picture."""
    container = f"nimbus-gui-capture-{secrets.token_hex(6)}"
    command = [
        "docker", "run", "--rm", "--name", container, "--network", "none", "--cap-drop", "ALL",
        "--security-opt", "no-new-privileges", "--pids-limit", "512", "--memory", "2g",
        "--log-driver", "none", "--read-only", "--tmpfs", "/tmp:rw,exec,nosuid,size=512m,mode=1777",
        "--user", f"{os.getuid()}:{os.getgid()}", "--hostname", "demo",
        "-e", "HOME=/tmp/home", "-e", "XDG_RUNTIME_DIR=/tmp/run", "-e", "XDG_CACHE_HOME=/tmp/cache",
        "-e", "DISPLAY=:9", "-e", "GPUI_X11_SCALE_FACTOR=2", "-e", "TZ=UTC", "-e", "LANG=C.UTF-8",
        "-e", "PATH=/app:/usr/bin:/bin", *mounts,
        # As process 1, timeout ends everything in the container when it exits.
        "--entrypoint", "timeout", IMAGE, "-k", "5", str(SECONDS),
        "bash", "-c", INSIDE, "bash", scene, image,
    ]
    try:
        done = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, timeout=SECONDS + 60)
    finally:
        # Only ever this script's own container, normally already gone.
        subprocess.run(["docker", "rm", "-f", "-v", container], capture_output=True, timeout=60)
    if done.returncode or len(done.stdout) > MAX_OUTPUT:
        log = re.sub(r"[^\n\x20-\x7e]", "", done.stderr.decode("utf-8", "replace"))
        die(f"the {scene} scene failed\n{log[-3000:]}")
    return done.stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--bin", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    if os.getuid() == 0:
        die("run this as a normal user, not root")

    out = real_folder(args.out)
    sources = {"app": real_folder(args.bin), "demo": HERE / "demo", "gui": HERE / "gui"}
    with tempfile.TemporaryDirectory(prefix="docs-capture-") as temporary:
        mounts = []
        for key, source in sources.items():
            stage(source, Path(temporary, key))
            mounts += ["--mount", f"type=bind,src={Path(temporary, key)},dst=/{key},readonly"]
        out.mkdir(parents=True, exist_ok=True)
        for scene in SCENES:
            image = f"nimbus-gui-{scene}.png"
            for name, data in pictures(run(scene, image, mounts), [image], scene).items():
                write(out, name, data)
                print(f"ok   {Path(args.out, name)}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, subprocess.SubprocessError) as problem:
        die(problem)
