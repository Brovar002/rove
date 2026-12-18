# Changelog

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
