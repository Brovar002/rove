# Rove for Linux

Rove uses the same Rust application and GPUI interface on Linux and macOS. This preview targets 64-bit Linux with glibc, X11 or Wayland and a Vulkan-capable graphics stack. Starting with 0.2.0-alpha, the [release workflow](releasing.md) publishes both Linux archives alongside the macOS DMG on [GitHub Releases](https://github.com/Brovar002/rove/releases). You can also build from source or run the [Linux workflow](../.github/workflows/linux.yml) manually.

![Rove running on Debian with two marked files, Git status and a Bash terminal](images/linux.png)

## Run a preview archive

Use `x86_64` for Intel and AMD PCs or `aarch64` for 64-bit ARM. Check your machine with `uname -m`. Install the runtime packages for your distribution first. The following example uses Debian 12 and the x86-64 archive name for 0.4.0-alpha. Use the version and architecture of your download.

```sh
sha256sum --ignore-missing -c SHA256SUMS
tar -xzf Rove-0.4.0-alpha-linux-x86_64.tar.gz
./Rove-0.4.0-alpha-linux-x86_64/bin/rove "$HOME" "$HOME/Downloads"
```

Keep `share/` beside `bin/`. Rove verifies the bundled Git exclusions before invoking Git. The Linux preview targets **glibc 2.36 or later** on both architectures. Check with `getconf GNU_LIBC_VERSION`. Rove also needs a desktop session, the shared libraries below and a working Vulkan driver. On older distributions, build locally against the installed system libraries.

## Dependencies

On Debian 12, install the runtime libraries and desktop tools. On Debian 13, replace `libarchive13` with `libarchive13t64`. Use the Vulkan driver appropriate for your GPU. Mesa covers the software renderer used in the virtual desktop tests.

```sh
sudo apt install libarchive13 libfreetype6 libfontconfig1 libxcb1 libwayland-client0 \
  libwayland-cursor0 libxkbcommon0 libxkbcommon-x11-0 libvulkan1 mesa-vulkan-drivers \
  fonts-dejavu-core git xdg-utils libarchive-tools openssh-client zenity wl-clipboard xclip
```

**If the window stays black**, check the Vulkan driver with `vulkaninfo --summary` from `vulkan-tools`. In a Debian 12 container using software Vulkan (lavapipe), Mesa 22.3.6 produced a black window in X11. The same ARM64 and x86-64 binaries rendered correctly in X11 and Wayland with Mesa 25.0.7 from `bookworm-backports`, keeping glibc 2.36. The appropriate hardware driver depends on your GPU.

On Wayland, Rove offers file paths from its own window to keep the keyboard focused during Copy, Tab and Paste. Install `wl-clipboard` for external paste and the fallback provider. X11 uses `xclip`. Direct transfers between panes with **F5** and **F6** work without these utilities. Archive creation uses `bsdtar`. SFTP uses OpenSSH and requires an already trusted host. Password login needs Zenity or SSH Askpass. OpenSSH key login works without a graphical password helper.

### Optional tools

- Install `poppler-utils` for [first-page PDF previews](guide.md#preview-and-viewer) with `Ctrl+Q`. Rove runs `/usr/bin/pdftoppm` locally.
- For [password-protected 7z and RAR files](guide.md#archives), install 7-Zip (Debian package `7zip`). Rove checks `/usr/bin/7zz` and then `/usr/bin/7z`. RAR support depends on the codecs in your distribution's build. Regular archive browsing uses libarchive.
- When available, Rove uses `/usr/bin/prlimit` from util-linux to limit decoder memory before running Poppler or 7-Zip. Otherwise the child process applies the same limits directly.

## Build and install

Use a recent stable Rust toolchain, Python 3 and the native packages below. The SFTP tests use a local server process over pipes. No SSH daemon, server login or AI account is needed.

```sh
sudo apt install build-essential binutils clang cmake pkg-config libarchive-dev libfontconfig1-dev \
  libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libxcb-render0-dev \
  libxcb-shape0-dev libxcb-xfixes0-dev libx11-xcb-dev libssl-dev libzstd-dev libvulkan-dev \
  openssh-sftp-server zip unzip xz-utils bzip2 python3
cargo run --release --locked -- "$HOME" "$HOME/Downloads"
./scripts/build-linux.sh --install
```

The [installer](../scripts/build-linux.sh) uses `$HOME/.local` by default. Put `$HOME/.local/bin` on your PATH for the desktop launcher. Use `PREFIX` to choose another absolute prefix and `DESTDIR` to stage a package. The installer stages files first and tracks installed checksums in `share/rove/install.json`. An upgrade stops before replacing unknown or modified files. Check those paths and back up anything you need before using `--install --replace`. Directories and symlinks at a file destination remain protected.

For a portable archive, run `./scripts/build-linux.sh --archive` on Debian 12. It includes the executable, icon, desktop entry, Git rules, license and notices. Existing archives are preserved.

### Preview compatibility

The Linux workflow checks x86-64 and ARM64. Tag pushes and manual runs also launch each archive under X11 and Weston. Desktop checks cover filtered copies and moves, Undo, clipboard interoperability with Unicode names, right-to-left sync, search tabs and editing a match from the viewer. The Linux workflow uses the official `rust:1-bookworm` container to link against Debian 12. The packager reads the ELF version requirements with GNU `readelf` and rejects archives that import glibc symbols newer than 2.36, even for an externally supplied `--binary`. If a newer build host produces an incompatible binary, use a Debian 12 build environment for the archive. Local builds and `--install` can still use the host libraries.

GPUI 0.2.2 pulls in an older xattr crate that still uses the Linux ENOATTR alias. Keep the compatible libc version pinned until that dependency is updated.

## Keyboard

The [file manager guide](guide.md) uses macOS labels. On Linux, Command generally maps to **Ctrl** and Option to **Alt**. The app displays Linux shortcuts in both languages.

| Action | Linux |
| --- | --- |
| Switch panes, mark items | Tab, Space |
| View or edit | F3, F4 |
| [Search tab](guide.md#search-tabs) | Alt+F7, enter a query, Enter, Alt+P |
| Viewer search, encoding, byte offset, follow log | F7, F8, Ctrl+L, Ctrl+Shift+L |
| Viewer hex mode, next or previous hit | Ctrl+Shift+H, Ctrl+G, Ctrl+Shift+G |
| Editor find, replace, go to line and column | Ctrl+F, Ctrl+H, Ctrl+L |
| Replace one or all in the replacement field | Enter, Ctrl+Enter |
| [Find duplicates](guide.md#find-duplicates) / review / move reviewed copies to Trash | Alt+F7 then Alt+D / F8 / Ctrl+Enter |
| [Batch rename](guide.md#rename-templates-and-file-fields) / insert field / toggle regex | Ctrl+Shift+R / Ctrl+J / Ctrl+E |
| [Organize files](guide.md#organize-files) / choose a rule / review | Ctrl+Shift+O / Alt+1 through Alt+4 / Ctrl+Enter |
| Save or load a preset inside either tool | Ctrl+S or Ctrl+P |
| Copy, move, create folder, Trash | F5, F6, F7, F8 |
| [Transfer options](guide.md#transfer-options), skip identical, resume | Alt+O, Alt+I, Alt+R in the F5 or F6 dialog |
| Quick open, command palette, settings | Ctrl+P, Ctrl+K, Ctrl+, |
| Go to a folder, filter, refresh | Ctrl+L, Ctrl+F, Ctrl+R |
| [Quick view](guide.md#preview-and-viewer) in the other pane, restore panes | Ctrl+Q, then Ctrl+Q or Esc |
| [Compare two files](guide.md#compare-files) from the panes, select a change | Alt+D, then ↑ or ↓ |
| Apply a change toward the left or right, confirm | Alt+← or Alt+→, then Ctrl+Enter |
| Undo the last change inside the comparison | Ctrl+Z, then Ctrl+Enter |
| Browse an [archive](guide.md#archives), create one from local files | Enter, Alt+F5 |
| [Edit a ZIP entry](guide.md#editing-a-zip), save, rename an entry | F4, Ctrl+S, Shift+F6 |
| Select multiple rows | Ctrl+click |
| Copy, cut, paste, undo | Ctrl+C, Ctrl+X, Ctrl+V, Ctrl+Z |
| Start or stop recording, play macro | Ctrl+Alt+R, Ctrl+Alt+P |
| [Background operations](guide.md#background-operations) | F12 |
| Pause or resume, reorder waiting jobs, cancel | Space, Alt+↑ or Alt+↓, Delete |
| [Review a saved transfer](guide.md#after-a-restart), keep it for later, forget it | Enter, Esc, Delete in F12 |
| Open SFTP connections | Ctrl+Shift+S |
| Retry a remote listing or go to its parent folder | Ctrl+R or Backspace in the SFTP pane |
| Compare folders, plan a [one-way sync](guide.md#sync-with-an-sftp-folder) | Ctrl+Shift+D, Ctrl+Shift+Y |
| Open or hide a local or [SSH terminal](guide.md#ssh-terminals) | Ctrl+Shift+T |
| New shell, close shell | Ctrl+Shift+N, Ctrl+Shift+W |
| Copy and paste in the terminal | Ctrl+Shift+C, Ctrl+Shift+V |
| Quit | F10 or Ctrl+Shift+Q |

The terminal uses the shell from `$SHELL` when available. Plain Ctrl+C interrupts a foreground process. Ctrl+Backspace in text fields removes a word. Ctrl+Shift+Backspace removes a saved item in the corresponding list.

## Data and limits

- Sessions use `$XDG_STATE_HOME/rove` (default `~/.local/state/rove`). Local agent task copies use `$XDG_DATA_HOME/rove/tasks` (default `~/.local/share/rove/tasks`). `ROVE_STATE_DIR` and `ROVE_TASKS_DIR` override these locations.
- The `transfers/` directory under the state folder holds interrupted and waiting transfers for manual review in `F12`. For a saved SFTP job, reconnect the original folders before reviewing the transfer.
- Local changes use inotify, pinned directories and atomic no-replace or exchange operations. A volume without the required atomic operation or a safe Trash location can reject the operation. Ordinary copies clear setuid and setgid and preserve supported user attributes and POSIX ACLs.
- Internal drag and drop is available. Starting a native drag from Rove into another application is not supported yet.
- Isolated shell checks in agent workflows are disabled until Linux has a verified sandbox. Skip a check step to continue the workflow.
- Linux preview checks use an ARM64 Debian 12 container, Rosetta for x86-64 and Mesa software rendering. Desktop tests in a virtual display do not cover every GPU, compositor or desktop configuration.
