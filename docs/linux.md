# Rove for Linux

Rove uses the same Rust application and GPUI interface on Linux and macOS. This preview targets 64-bit Linux with glibc, X11 or Wayland and a Vulkan-capable graphics stack. The macOS DMG is separate. Linux previews are available from a source build or a manual run of the [Linux workflow](../.github/workflows/linux.yml).

![Rove running on Debian with two marked files, Git status and a Bash terminal](images/linux.png)

## Run a preview archive

Use `x86_64` for Intel and AMD PCs or `aarch64` for 64-bit ARM. Check your machine with `uname -m`. Install the runtime packages for your distribution first. The following example uses Debian 13 and an x86-64 archive.

```sh
sha256sum --ignore-missing -c SHA256SUMS
tar -xzf Rove-0.1.1-alpha-linux-x86_64.tar.gz
./Rove-0.1.1-alpha-linux-x86_64/bin/rove "$HOME" "$HOME/Downloads"
```

Keep `share/` beside `bin/`. Rove verifies the bundled Git exclusions before invoking Git. The Debian 13 preview binaries require glibc 2.39 or later. Check your installed version with `getconf GNU_LIBC_VERSION`. On an older distribution, build locally against its system libraries.

## Dependencies

On Debian 13, install the runtime libraries and desktop tools. Use the Vulkan driver appropriate for your GPU. Mesa covers the software renderer used in the virtual desktop tests.

```sh
sudo apt install libarchive13t64 libfreetype6 libfontconfig1 libxcb1 libwayland-client0 \
  libwayland-cursor0 libxkbcommon0 libxkbcommon-x11-0 libvulkan1 mesa-vulkan-drivers \
  fonts-dejavu-core git xdg-utils libarchive-tools openssh-client zenity wl-clipboard xclip
```

File copy and paste use `wl-copy` and `wl-paste` on Wayland or `xclip` on X11. Direct transfers between panes with **F5** and **F6** work without these utilities. Archive creation uses `bsdtar`. SFTP uses OpenSSH and requires an already trusted host. Password login needs Zenity or SSH Askpass. OpenSSH key login works without a graphical password helper.

## Build and install

Use a recent stable Rust toolchain, Python 3 and the native packages below. The SFTP tests use a local server process over pipes. No SSH daemon, server login or AI account is needed.

```sh
sudo apt install build-essential clang cmake pkg-config libarchive-dev libfontconfig1-dev \
  libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libxcb-render0-dev \
  libxcb-shape0-dev libxcb-xfixes0-dev libx11-xcb-dev libssl-dev libzstd-dev libvulkan-dev \
  openssh-sftp-server zip unzip xz-utils bzip2 python3
cargo run --release --locked -- "$HOME" "$HOME/Downloads"
./scripts/build-linux.sh --install
```

The [installer](../scripts/build-linux.sh) uses `$HOME/.local` by default. Put `$HOME/.local/bin` on your PATH for the desktop launcher. Use `PREFIX` to choose another absolute prefix and `DESTDIR` to stage a package. To create a portable archive, run `./scripts/build-linux.sh --archive`. This includes the executable, icon, desktop entry, Git rules, license and notices. Existing archives are preserved.

GPUI 0.2.2 pulls in an older xattr crate that still uses the Linux ENOATTR alias. Keep the compatible libc version pinned until that dependency is updated.

## Keyboard

The [file manager guide](guide.md) uses macOS labels. On Linux, Command generally maps to **Ctrl** and Option to **Alt**. The app displays Linux shortcuts in both languages.

| Action | Linux |
| --- | --- |
| Switch panes, mark items | Tab, Space |
| View or edit | F3, F4 |
| Copy, move, create folder, Trash | F5, F6, F7, F8 |
| Quick open, command palette, settings | Ctrl+P, Ctrl+K, Ctrl+, |
| Go to a folder, filter, refresh | Ctrl+L, Ctrl+F, Ctrl+R |
| Preview in the other pane | Ctrl+Q |
| Select multiple rows | Ctrl+click |
| Copy, cut, paste, undo | Ctrl+C, Ctrl+X, Ctrl+V, Ctrl+Z |
| Start or stop recording, play macro | Ctrl+Alt+R, Ctrl+Alt+P |
| Open or hide the terminal | Ctrl+Shift+T |
| New shell, close shell | Ctrl+Shift+N, Ctrl+Shift+W |
| Copy and paste in the terminal | Ctrl+Shift+C, Ctrl+Shift+V |
| Quit | F10 or Ctrl+Shift+Q |

The terminal uses the shell from `$SHELL` when available. Plain Ctrl+C interrupts a foreground process. Ctrl+Backspace in text fields removes a word. Ctrl+Shift+Backspace removes a saved item in the corresponding list.

## Data and limits

- Sessions use `$XDG_STATE_HOME/rove` (default `~/.local/state/rove`). Local agent task copies use `$XDG_DATA_HOME/rove/tasks` (default `~/.local/share/rove/tasks`). `ROVE_STATE_DIR` and `ROVE_TASKS_DIR` override these locations.
- Local changes use inotify, pinned directories and atomic no-replace or exchange operations. A volume without the required atomic operation or a safe Trash location can reject the operation. Ordinary copies clear setuid and setgid and preserve supported user attributes and POSIX ACLs.
- Internal drag and drop is available. Starting a native drag from Rove into another application is not supported yet.
- Isolated shell checks in agent workflows are disabled until Linux has a verified sandbox. Skip a check step to continue the workflow.
- The Debian 13 checks used an ARM64 container, Rosetta for the x86-64 binary, virtual X11 and Weston sessions and Mesa software rendering. Hardware graphics, physical x86-64 systems, real SFTP servers and agent accounts need separate testing.
