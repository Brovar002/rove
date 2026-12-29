<p align="center">
  <img src="docs/images/icon.png" width="112" height="112" alt="">
</p>
<h1 align="center">Rove</h1>
<p align="center">
  <strong>A keyboard-driven, two-pane file manager for macOS and Linux</strong><br>
  Rust · GPUI · English and Russian · 0.4.0-alpha
</p>
<p align="center">
  <a href="#try-rove">Get started</a> ·
  <a href="docs/guide.md#keyboard-reference">Shortcuts</a> ·
  <a href="docs/guide.md#sftp">SFTP</a> ·
  <a href="docs/agents.md">Agents</a> ·
  <a href="CHANGELOG.md">Release notes</a>
</p>

![Rove in the Arch theme. Two marked project files on the left, a destination folder on the right and the current Git branch in the command line.](docs/images/panes.png)

Rove borrows the two-pane layout and function keys of Far Manager. Keep your project on the left and a local folder or SFTP server on the right. Mark files with **Space**, press **F5** to copy them, or open a terminal in the active directory. Each pane remembers its own tabs, sort order and path history.

**Alpha software.** Try file operations on copies before using Rove with important data. Rove is [source-available](LICENSE). You can use it at home and at work. The Commons Clause restricts selling Rove.

## Try Rove

Check [GitHub Releases](https://github.com/Brovar002/rove/releases) for available builds. You can also build the current source on [macOS](#build-on-macos) or [Linux](docs/linux.md#build-and-install).

| System | File for 0.4.0-alpha | Start Rove |
| --- | --- | --- |
| macOS · Apple Silicon | `Rove-0.4.0-alpha-macos-arm64.dmg` | Open **Rove Installer** and drag Rove into Applications. |
| Linux · Intel or AMD | `Rove-0.4.0-alpha-linux-x86_64.tar.gz` | Extract the archive and run `bin/rove`. |
| Linux · ARM64 | `Rove-0.4.0-alpha-linux-aarch64.tar.gz` | Extract the archive and run `bin/rove`. |

On **macOS**, quit an existing copy before replacing it. The [release workflow](docs/signing.md) requires Developer ID signatures and Apple notarization before publication. Local previews use ad hoc signatures.

On **Linux**, keep `share/` beside `bin/`. Rove supports Wayland and X11 with Vulkan and glibc 2.36 or later. See the [Linux guide](docs/linux.md) for packages, shortcuts and installation from source. Use `SHA256SUMS` to check a downloaded archive.

### Build on macOS

Use a Mac with a recent stable Rust toolchain, Cargo, Python 3.9 or later and the macOS developer tools. The first build downloads missing dependencies from the locked dependency graph.

```sh
./scripts/build-macos.sh
open dist/Rove.app
```

To start with specific folders during development, run `cargo run --release --locked -- "$HOME" "$HOME/Downloads"`. If a pane stays on **Reading folder**, check for a macOS permission prompt or use `⌘L` to choose another folder.

## Start with the keyboard

The table uses macOS shortcuts. On Linux, use **Ctrl** for Command and **Alt** for Option. See [Linux keyboard shortcuts](docs/linux.md#keyboard) for terminal and macro bindings.

| Keys | Action |
| --- | --- |
| `Tab` · `Enter` · `⌫` | Switch panes, open the selected item, go to the parent folder |
| `Space` · `F5` · `F6` | Mark items, copy or move to the opposite pane |
| `Ctrl Q` · `F3` · `F4` | [Preview in the opposite pane](docs/guide.md#preview-and-viewer), open the viewer or [edit text](docs/guide.md#editor) |
| `⌥D` | [Compare two text files](docs/guide.md#compare-files) and copy a change in either direction |
| `⌥F7` · `⌥P` | Search a folder tree and work with the matches in a [search tab](docs/guide.md#search-tabs) |
| `⌘P` · `⌘K` | Find a file or search for a command in either language |
| `⌘⇧S` · `⌘I` | Open SFTP connections or change permissions on a remote item |
| `F12` | Pause, reorder or [review saved transfers after restarting](docs/guide.md#after-a-restart) |
| `⌘G` · `⌘⇧T` | Review local Git changes or open a local or [SSH terminal](docs/guide.md#ssh-terminals) |
| `⌘,` | Choose Arch, Dusk or Pine, change the language or remap function keys |

Some Mac keyboards require `Fn` for function keys. You can also click the function bar or right-click a row. [All shortcuts →](docs/guide.md#keyboard-reference)

### New in 0.4.0-alpha

Browse a ZIP in one pane, preview its contents in the other, or compare two text files side by side. These screenshots show the Linux build in all three themes.

| ZIP panel · Arch | File comparison · Dusk | Quick view · Pine |
| :---: | :---: | :---: |
| [![A project folder with two marked files beside an open ZIP](docs/images/archive.png)](docs/images/archive.png) | [![Comparing two server configurations line by line](docs/images/compare-files.png)](docs/images/compare-files.png) | [![Previewing an image in the opposite pane](docs/images/quick-view.png)](docs/images/quick-view.png) |

[Archive controls](docs/guide.md#editing-a-zip) · [Apply a single change](docs/guide.md#compare-files) · [Preview formats and limits](docs/guide.md#preview-and-viewer)

## Work in context

- **Compare two files.** Select a text file in each pane, then press `⌥D` on macOS or `Alt+D` on Linux. Review a block before copying it left or right. Either file can be on [SFTP](docs/guide.md#sftp).
- **Sort local files.** [Find exact duplicates](docs/guide.md#find-duplicates), use `F2` to [rename marked files](docs/guide.md#rename-templates-and-file-fields) or press `⌘⇧O` to [organize them into folders](docs/guide.md#organize-files). These actions run locally, including when reading photo dates.
- **Go from a match to an edit.** Search for text with `⌥F7` and press `⌥P` to keep the results in a tab. Use `F3` to inspect a hit and `F4` to edit a local UTF-8 file at that match.
- **Copy just what you need.** Press `F5`, then `Enter`. Open [transfer options](docs/guide.md#transfer-options) with `⌥O` or `Alt+O` to filter a tree, skip identical files or resume an interrupted copy. Copy between two SFTP panes without creating a local copy. After a restart, press `F12` to review interrupted and waiting transfers.
- **Compare two trees.** Inspect content differences with `⌘⇧D`. Review a one-way sync with `⌘⇧Y` between local folders or [over SFTP](docs/guide.md#sync-with-an-sftp-folder).
- **Work inside an archive.** Open [ZIP, TAR, 7z or RAR](docs/guide.md#archives) with `Enter`. Use `Ctrl Q` to look inside files as you move through the list. Use `F4` to edit text inside a writable ZIP. To add files, switch to the other pane and press `F5`.
- **Edit on a server.** Save an [SFTP profile](docs/guide.md#sftp), open a UTF-8 file with `F4` and save with `⌘S`. Rove keeps the previous version on the server. After a disconnect, review the destination before retrying.
- **Stay in the repository.** Review [Git changes](docs/guide.md#local-git) by hunk, inspect history and resolve conflicts. Record [panel macros](docs/guide.md#custom-commands-and-macros) or run a command in the [active folder](docs/guide.md#command-line-and-terminal).
- **Review an agent's work.** Select local files and press `⌘⇧A`. Give Codex or Claude Code a working copy, compare its edits and choose which hunks to apply. A [workflow](docs/agents.md#choose-a-workflow) can have one agent implement a change and the other review it.

## Privacy and recovery

Local file management needs no account. SFTP requires an already trusted OpenSSH host. Saved profiles hold connection details and a login method. Passwords and private key contents stay out of profiles.

Agents are optional and use installed, signed-in CLIs. **Running a task can share file contents and instructions with a provider and use your quota.** Check the selection and [what gets shared](docs/agents.md#data-and-permissions) before submitting.

On Linux, see [XDG locations](docs/linux.md#data-and-limits). On macOS, Rove stores its session and local task history under `~/Library/Application Support/Rove`. Task copies and logs can contain private data. Use `ROVE_STATE_DIR` and `ROVE_TASKS_DIR` to redirect these stores. Read about [undo and interrupted transfers](docs/guide.md#undo-and-recovery) before removing recovery folders.

## Development

```sh
cargo fmt --all -- --check
cargo test --locked
cargo clippy --locked --release --all-targets --no-deps -- -D warnings
```

- [Performance and reliability](docs/performance.md) covers opt-in tests, directory benchmarks and memory measurements.
- [Translating Rove](docs/localization.md) explains the English and Russian catalogs and compile-time checks.
- [Rust lint](.github/workflows/rust-lint.yml) runs rustfmt and Clippy. You can also run it independently from the Actions tab.
- [Packaging Rove](docs/releasing.md) covers all three binaries, the source ZIP, checksums and tag-triggered GitHub Releases.
- [Native services](docs/platform.md) maps application features to the platform code and explains the filesystem guarantees.
- [Linux CI](.github/workflows/linux.yml) builds and tests both Linux architectures. [Linux packaging](docs/linux.md#build-and-install) covers local installs and portable archives.

## License

Rove's original code, documentation and assets are available under the [Apache License, Version 2.0](https://www.apache.org/licenses/LICENSE-2.0), subject to the [Commons Clause, Version 1.0](https://github.com/fossas/commons-clause). Both apply together. Read the [full terms](LICENSE) before redistributing Rove.

You can use Rove on company equipment, work on client projects, modify the code and share free forks. When distributing copies, include the complete license with the Commons Clause, retain applicable notices and mark modified files.

The Commons Clause restricts offering a product or service for payment or other consideration when its value comes entirely or substantially from Rove's functionality. Selling a renamed build or charging for hosted access to essentially the same file manager are examples. Using Rove to do paid work for a client is fine.

## Third-party code

The single-line input in [src/input.rs](src/input.rs) is adapted from the GPUI 0.2.2 input example by Zed Industries and contributors. The source records the changes and attribution. The [Apache 2.0 license for that code](macos/LICENSE-GPUI-APACHE) remains in effect. Dependencies retain their own licenses. The macOS bundle includes Rove's license and [third-party notices](macos/THIRD_PARTY_NOTICES.txt) in `Contents/Resources`.

When changing dependencies, regenerate the notices with `python3 scripts/update-notices.py` and review the diff. The script reads both macOS targets from the local Cargo cache. Use `--check` to verify the committed copy.
