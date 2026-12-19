#!/usr/bin/env python3
"""Regenerate terminal screenshots from VHS tapes, inside a container.

  python3 capture_terminal.py --tapes <folder> --out <folder> [--bin <folder>] [--demo <folder>]

  --tapes  *.tape files. Each writes its images with `Screenshot name.png`.
  --out    where the .png files go.
  --bin    Linux programs to show. Available at /app, which is on PATH.
  --demo   invented data, copied to a throwaway home, /tmp/home, for each tape.
           An executable setup.sh in it is run first, and is not shown.

Needs Docker and Python 3.9 or newer, nothing else. The container has no network,
no capabilities, a read-only root and only copies of the folders named above.
What it sends back is treated as hostile: only PNG files that the tape names are
kept. Your own screen is never captured. Look at every image before using it:
this script cannot read the text in them.
"""
import argparse
import io
import os
import re
import secrets
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
from pathlib import Path

# charmbracelet/vhs v0.11.0
IMAGE = "ghcr.io/charmbracelet/vhs@sha256:9d5fc3dc0c160b0fb1d2212baff07e6bdf3fa9438c504a3237484567302fcf93"
SECONDS = 180
PREFIX = "docs-capture"
MAX_INPUT = 1024 ** 3
MAX_OUTPUT = 50 * 1024 ** 2
# Folders in a home that hold credentials.
PRIVATE = {".ssh", ".aws", ".azure", ".config", ".docker", ".gnupg", ".kube", ".mozilla", ".password-store"}
NAME = r"[a-z0-9]+(?:-[a-z0-9]+)*"

# fd 3 carries the result. Programs run without it, so their output cannot mix in.
INSIDE = r"""
set -e
exec 3>&1 1>&2
export PATH="/app:$PATH"
mkdir -p /tmp/home /tmp/shots
[ ! -d /demo ] || cp -r --preserve=timestamps,mode /demo/. /tmp/home/
cd /tmp/home
[ ! -x setup.sh ] || { ./setup.sh 3>&-; rm setup.sh; }
cd /tmp/shots
vhs "/tapes/$1.tape" 3>&-
shift
tar -c --format=ustar -- "$@" >&3
"""


def die(message):
    sys.exit(f"{Path(sys.argv[0]).stem}: {message}")


def real_folder(name):
    """Refuse links, so a repo cannot point this script at another folder."""
    path = Path(os.path.abspath(name))
    if Path(os.path.realpath(path)) != path:
        die(f"{name} goes through a symbolic link. Give the real path if you trust it: {os.path.realpath(path)}")
    home = Path.home().resolve()
    if path == home or path in home.parents or path.is_relative_to(home) and path.relative_to(home).parts[0] in PRIVATE:
        die(f"refusing to use {path}")
    return path


def stage(source, target):
    """Copy regular files and folders only: no links, sockets or devices."""
    if not source.is_dir():
        die(f"no such folder: {source}")
    total = 0
    target.mkdir()
    for folder, folders, files in os.walk(source):
        here = target / Path(folder).relative_to(source)
        for name in folders + files:
            item = Path(folder, name)
            mode = item.lstat().st_mode
            if stat.S_ISDIR(mode):
                (here / name).mkdir()
            elif stat.S_ISREG(mode):
                total += item.stat().st_size
                if total > MAX_INPUT:
                    die(f"{source} is larger than 1 GB")
                shutil.copy2(item, here / name, follow_symlinks=False)
            else:
                print(f"skip {item}: not a regular file or folder", file=sys.stderr)
    # Folder times last, since adding files changes them.
    for folder, _, _ in os.walk(source, topdown=False):
        times = os.stat(folder)
        os.utime(target / Path(folder).relative_to(source), ns=(times.st_atime_ns, times.st_mtime_ns))


def run(tape, images, mounts):
    """Run one tape. Returns the raw result, at most MAX_OUTPUT bytes."""
    container = f"{PREFIX}-{secrets.token_hex(6)}"
    command = [
        "docker", "run", "--rm", "--name", container, "--network", "none", "--cap-drop", "ALL",
        "--security-opt", "no-new-privileges", "--pids-limit", "512", "--memory", "2g",
        "--log-driver", "none", "--read-only", "--tmpfs", "/tmp:rw,exec,nosuid,size=512m,mode=1777",
        "--tmpfs", "/vhs:ro,size=1m", # the image would otherwise create a volume here
        "--user", f"{os.getuid()}:{os.getgid()}", "--hostname", "demo",
        "-e", "HOME=/tmp/home", "-e", "TZ=UTC", "-e", "LANG=C.UTF-8", *mounts,
        # As process 1, timeout ends everything in the container when it exits.
        "--entrypoint", "timeout", IMAGE, "-k", "5", str(SECONDS),
        "bash", "-c", INSIDE, "bash", tape, *images,
    ]
    log = bytearray()

    def drain(pipe):
        while chunk := pipe.read1(65536):
            log.extend(chunk)
            del log[:-20000]

    process = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    reader = threading.Thread(target=drain, args=(process.stderr,), daemon=True)
    reader.start()
    # The container has its own limit. This one is for a Docker that stops answering.
    watchdog = threading.Timer(SECONDS + 60, process.kill)
    watchdog.start()
    try:
        data = process.stdout.read(MAX_OUTPUT + 1)
        if len(data) > MAX_OUTPUT:
            die(f"{tape}.tape sent back more than {MAX_OUTPUT} bytes")
        code = process.wait(30)
        reader.join(5)
    finally:
        # The client first: while it holds unread output, Docker cannot stop the
        # container. Then only ever this script's own one, normally already gone.
        watchdog.cancel()
        process.kill()
        process.wait()
        subprocess.run(["docker", "rm", "-f", "-v", container], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60)
    if code:
        text = re.sub(r"[^\n\x20-\x7e]", "", log.decode("utf-8", "replace"))
        die(f"{tape}.tape failed{' (time limit)' if code in (124, 137) else ''}\n{text[-3000:]}")
    return data


def pictures(data, expected, tape):
    found = {}
    try:
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
            for member in archive:
                # A sparse entry claims any size it likes, whatever was really sent.
                plain = member.isreg() and not member.issparse() and member.size <= len(data)
                if member.name not in expected or not plain or member.name in found:
                    die(f"{tape}.tape sent back something unexpected")
                found[member.name] = archive.extractfile(member).read()
    except tarfile.TarError as error:
        die(f"{tape}.tape sent back an unreadable result: {error}")
    for name in expected:
        image = found.get(name, b"")
        if image[:8] != b"\x89PNG\r\n\x1a\n" or len(image) < 33 or max(struct.unpack(">II", image[16:24])) > 10000:
            die(f"{tape}.tape did not produce a usable {name}")
    return found


def write(folder, name, data):
    """Replace the file itself. Never write through a link that has its name."""
    handle, temporary = tempfile.mkstemp(dir=folder, prefix=".capture-")
    try:
        with os.fdopen(handle, "wb") as file:
            file.write(data)
        os.chmod(temporary, 0o644)
        os.replace(temporary, folder / name)
    except OSError:
        os.unlink(temporary)
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--tapes", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--bin")
    parser.add_argument("--demo")
    args = parser.parse_args()
    if os.getuid() == 0:
        die("run this as a normal user, not root")
    if not shutil.which("docker"):
        die("Docker is not installed")

    out = real_folder(args.out)
    sources = {"tapes": real_folder(args.tapes)}
    sources.update({key: real_folder(value) for key, value in (("app", args.bin), ("demo", args.demo)) if value})

    with tempfile.TemporaryDirectory(prefix="docs-capture-") as temporary:
        mounts = []
        for key, source in sources.items():
            stage(source, Path(temporary, key))
            mounts += ["--mount", f"type=bind,src={Path(temporary, key)},dst=/{key},readonly"]
        tapes = sorted(Path(temporary, "tapes").glob("*.tape"))
        if not tapes:
            die(f"no .tape files in {args.tapes}")
        plan = {}
        for tape in tapes:
            if not re.fullmatch(NAME, tape.stem):
                die(f"tape name must be kebab-case: {tape.name}")
            lines = re.findall(r"^\s*Screenshot\s+(.*?)\s*$", tape.read_text(encoding="utf-8"), re.M)
            images = [line.strip("\"'`") for line in lines]
            if not images or not all(re.fullmatch(NAME + r"\.png", image) for image in images):
                die(f"{tape.name} needs `Screenshot name.png`, kebab-case, without a folder")
            plan[tape.stem] = images
        names = [image for images in plan.values() for image in images]
        if len(names) != len(set(names)):
            die("two screenshots have the same name")
        out.mkdir(parents=True, exist_ok=True)
        for tape, images in plan.items():
            for name, data in pictures(run(tape, images, mounts), images, tape).items():
                write(out, name, data)
                print(f"ok   {Path(args.out, name)}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, UnicodeDecodeError, subprocess.SubprocessError) as problem:
        die(problem)
