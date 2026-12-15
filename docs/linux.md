# Linux portability

Rove currently ships for macOS only. The [native services](platform.md) are selected at compile time. The macOS implementation lives in [src/platform/macos](../src/platform/macos/mod.rs), and its Objective-C dependencies are target-specific. There is no Linux backend or verified Linux build yet.

The pane model, command palette, localization, search, editor buffer, SFTP protocol and agent task queue are shared Rust code. The descriptor helpers and process primitives use Unix APIs. The application still assumes Unix file metadata, byte-oriented paths and macOS keyboard conventions.

## First desktop build

Start with one x86-64 distribution and one Wayland desktop. Select a Linux backend in [platform/mod.rs](../src/platform/mod.rs). Keep the macOS checks and add a Linux build as soon as the first target compiles. Verify the app on a real desktop before offering a binary.

| Area | Remaining work |
| --- | --- |
| Window and input | Verify the GPUI build, text rendering, scaling and keyboard layouts. Choose a monospace fallback and adapt bindings and labels together. Check conflicts with terminal shortcuts. |
| Paths and shell | Use XDG locations for settings and task state, resolve the downloads directory and shell, and provide a desktop opener. Resolve the packaged Git exclusions file outside a macOS app bundle. |
| Filesystem | Implement atomic no-replace and exchange operations, metadata copying, name matching and symlink modes. Test unsupported volumes, interrupted copies, destination replacement and [recovery](../src/operations/recovery.rs). |
| Desktop services | Map changed and missed notifications to [watch events](../src/platform/watch.rs). Implement Trash, clipboard exchange and native drag sessions. Test Wayland and X11 separately. |
| Archives | Link system libarchive, select a per-thread UTF-8 locale and verify the packing tool accepts the requested formats and NUL-delimited input. macOS uses BSD tar flags. |
| Remote and agent tools | Provide an SSH password prompt with caller validation. Keep [agent checks](../src/ai_tasks/checks.rs) unavailable until filesystem and network isolation is tested. |
| Distribution | Generate Linux dependency notices, a desktop entry, icons and a package. Test installation, startup, upgrades and removal independently of the macOS disk image. |

## Milestones

1. **Read-only build.** Open two directories, navigate, filter, search and preview. Verify non-UTF-8 names, case sensitivity and HiDPI scaling.
2. **Local file manager.** Enable copying, moving, undo, Trash, live refresh and the terminal. Run the [filesystem contracts](../src/platform/fs/tests.rs) and verify behavior across volumes.
3. **Remote work and feature parity.** Test Git edits, SFTP authentication and recovery, clipboard exchange, drag and drop and isolated agent checks. Run the same failure tests on both platforms.
