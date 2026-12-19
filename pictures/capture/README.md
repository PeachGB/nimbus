# README pictures

The three `nimbus-tui-*.png` files in [`pictures/`](..) are made by the script in this
folder, never by hand, so they can't show anyone's desktop or files. Everything in
`demo/` is invented.

You need Docker and Python 3.9 or newer. The recorder is
[VHS](https://github.com/charmbracelet/vhs), in an image pinned by digest (3 GB on disk).

From the repository root on Linux, build the two programs in a container, so that they run
in the recorder's one:

```sh
mkdir -p target/capture/bin
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD":/src -w /src -e HOME=/tmp \
  -e CARGO_HOME=/src/target/capture/cargo -e CARGO_TARGET_DIR=/src/target/capture/build \
  rust:1.88-bookworm cargo build --release --locked -p nimbus-tui -p nimbus-cli
cp target/capture/build/release/nimbus-{tui,cli} target/capture/bin/
```

Then take the pictures:

```sh
python3 pictures/capture/capture_terminal.py --tapes pictures/capture/tapes \
  --demo pictures/capture/demo --bin target/capture/bin --out pictures
```

Two runs give identical files, so `git status` shows a picture only when the program's
screen really changed. Look at each changed picture before committing it.

| Picture | Tape |
|---------|------|
| `nimbus-tui-vaults.png` | `tapes/vaults.tape` |
| `nimbus-tui-cmd-vault.png` | `tapes/cmd-vault.tape` |
| `nimbus-tui-local.png` | `tapes/local.tape` |

Keep the file names: the published crates.io pages load them from `main`.

Still to be taken by hand, because `nimbus-gui` is a desktop app and this script only
records terminals: a window with two folders side by side, and the Sync panel asking about
a conflict. Use a new user account or an empty demo folder, and capture the window only.
