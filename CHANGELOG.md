# Changelog

## Unreleased

- Review interrupted and waiting transfers in F12 after restarting Rove. Check paths, masks and remaining files before continuing. SFTP connections and sync changes require a fresh confirmation.

- Filter F5 copies and F6 local moves with include and exclude masks. Skip identical files by content and resume verified partial copies.
- Copy between SFTP sessions through Rove. Recover an interrupted single-file upload or download with Resume, with one automatic reconnect attempt for key-based sessions.

## 0.2.0-alpha · 2026-12-23

Rove now brings the same keyboard-driven, two-pane file manager to Apple Silicon Macs and 64-bit Linux desktops.

### Choose a download

- **macOS on Apple Silicon** — open `Rove-0.2.0-alpha-macos-arm64.dmg` and drag Rove into Applications.
- **Linux on Intel or AMD** — extract `Rove-0.2.0-alpha-linux-x86_64.tar.gz`.
- **Linux on ARM64** — extract `Rove-0.2.0-alpha-linux-aarch64.tar.gz`.

On Linux, keep `share/` next to `bin/` and start `bin/rove`. See the [Linux guide](docs/linux.md) for graphics drivers, runtime packages and shortcuts. The source ZIP and `SHA256SUMS` accompany all three builds.

### Everyday file work

- Load large folders using native metadata readers. Large local lists can be sorted and filtered in the background. Typing another query discards obsolete results.
- Open **F12** to manage transfers. Review one-way sync plans between two folders or between a folder and an SFTP server. File replacements start unchecked.
- Open an SSH terminal in the active server folder. Check multiline pastes before they reach a local or remote shell.
- Find exact duplicates, organize files using local metadata and rename batches with reusable templates. These tools run locally without an AI account.

### Recovery and review

- Recover interrupted batch renames, including cycles. Undo stays tied to the operation shown in the activity strip.
- Review which files an agent can access before its first run. Results restored from history require a fresh selection of edits.
- Inspect staged Git submodule changes and stage a single removed file without adding its replacement directory.

### Before using the alpha

Keep backups of important files. A verified SFTP download reads the source twice. Saving a remote file still uses two separate renames, so an interruption can leave the destination temporarily absent. See [remote recovery](docs/guide.md#work-with-remote-files).

## 0.1.1-alpha · 2026-12-18

This release focuses on installing Rove on Apple Silicon Macs. It keeps the file manager features and settings from 0.1.0-alpha.

### Installation

Download **Rove-0.1.1-alpha-macos-arm64.dmg**, open **Rove Installer** and drag **Rove** into **Applications**. If you already use Rove, quit it before replacing the old copy. macOS may ask you to confirm the first launch.

### Signing and verification

- The release workflow signs the app with Developer ID and enables the Hardened Runtime. It signs the disk image and submits it to Apple for notarization.
- Publication requires an accepted submission, a valid notarization ticket attached to the DMG and successful Gatekeeper checks for the image and the app inside it.
- The release includes the source ZIP and SHA-256 checksums for both downloads. See the [signing guide](docs/signing.md) for details.

Rove is still in alpha. Try file operations on copies and keep separate backups of important files.

## 0.1.0-alpha · 2026-12-15

First macOS preview. Try it on copies of your files and keep separate backups.

Open the Apple Silicon disk image and drag **Rove** to **Applications**. The installer uses a two-resolution mountain background and shows the build version and architecture. The release includes the source ZIP and `SHA256SUMS`.

### File manager

- Browse two folders side by side, with separate tabs, history, filters and sorting. Switch between English and Russian, three themes and three row heights.
- Preview files in the opposite pane, edit text, search folders, compare trees and review a one-way sync plan.
- Copy, move and batch rename files. Review conflicts and recover interrupted operations. Open ZIP and TAR archives or create new ones.
- Run a command in the active directory or open an interactive terminal. Inspect local Git changes and stage individual hunks.

### Remote work

- Save SFTP profiles with a login method and starting directory. Passwords are requested at connection time and stay out of profiles.
- Transfer folders with progress and estimated time remaining. Edit regular UTF-8 files, change permissions, move items to server trash and reconnect without replaying a write.
- Rove checks the listed attributes before renaming a remote item. Download cleanup leaves unrelated files in place.

### Optional agents

- Give Codex or Claude Code a copy of selected files. Review changes by hunk before applying them. Queue tasks and combine implementation, review and local checks in a workflow.
- Private recovery directories stay out of new task copies. Rove also checks the resolved source directory when the selected path is an alias.

### Known limits

- The disk image targets the architecture of the build machine. The app has an ad hoc signature and has not been notarized by Apple.
- Archive browsing is read-only. Remote folder sync is unavailable. An interrupted SFTP save can require [manual recovery](docs/guide.md#work-with-remote-files).
- Small allocations remain in macOS leak reports. See [measurements and limitations](docs/performance.md).
