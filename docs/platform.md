# Native services

Rove has native backends for macOS and Linux. [The platform module](../src/platform/mod.rs) selects it at compile time. Application code imports `crate::platform`. The backend is private, and [Cargo](../Cargo.toml) selects the Objective-C dependencies only for macOS.

## Where a change belongs

A pane decides what to refresh. A watcher decides when to coalesce changes. The native stream owns the subscription and reports [events](../src/platform/watch.rs) for changed names, replacements, moved roots and missed notifications. This division also applies to file operations and desktop integrations.

| Feature | Shared responsibility | macOS implementation | Linux implementation |
| --- | --- | --- | --- |
| Local changes | [Conflict handling and recovery](../src/operations.rs), [descriptor operations](../src/platform/fs/at.rs), [publication modes](../src/platform/fs.rs) | [Atomic rename and metadata](../src/platform/macos/fs.rs), [copy progress](../src/platform/macos/copy.rs), [Trash](../src/platform/macos/trash.rs) | [Atomic publication](../src/platform/linux/fs.rs), [copies and ACLs](../src/platform/linux/copy.rs), [Trash](../src/platform/linux/trash.rs) |
| Directory listing | [Ordering and fallback](../src/files.rs), [background filtering and sorting](../src/app/projection.rs), [cursor and mark reconciliation](../src/app/reconcile.rs) | [Bulk attributes](../src/platform/macos/listing.rs) | [Descriptor-relative metadata](../src/platform/linux/listing.rs) |
| Directory refresh | [Subscriptions, coalescing and rescans](../src/watcher.rs) | [FSEvents](../src/platform/macos/watch.rs) | [inotify](../src/platform/linux/watch.rs) |
| File exchange | [Cut intent and clipboard ownership](../src/file_clipboard.rs), [drop handling](../src/drag.rs) | [Pasteboard](../src/platform/macos/clipboard.rs), [drag sessions](../src/platform/macos/drag.rs) | [Wayland and X11 clipboard](../src/platform/linux/clipboard.rs) |
| Desktop | [Session state](../src/session.rs), [directory overrides](../src/platform/paths.rs) | [Locations and bundles](../src/platform/macos/paths.rs), [opener, window and typography](../src/platform/macos/mod.rs) | [XDG locations](../src/platform/linux/paths.rs), [opener and window](../src/platform/linux/mod.rs) |
| Processes | [Unix pipes, signals and process groups](../src/platform/unix.rs), protocol handling in each client | [Shell, tool search, descendants and isolated checks](../src/platform/macos/process.rs), [SSH password prompt](../src/platform/macos/askpass.rs) | [Shell and process cleanup](../src/platform/linux/process.rs), [SSH password prompt](../src/platform/linux/askpass.rs) |
| Archives | [Reader](../src/archive/reader.rs), [safe staging](../src/archive/staging.rs) | [Packing command and thread locale](../src/platform/macos/archive.rs) | [bsdtar and UTF-8 locale](../src/platform/linux/archive.rs) |

## Filesystem guarantees

- Pin the parent directory and open one name at a time for untrusted paths. The shared helpers reject absolute names, separators and parent traversal. A metadata query may inspect the pinned directory itself with `.`.
- Publish a new name with `Rename::Exclusive`. A dangling symlink occupies the name. Never emulate this with an existence check followed by a replacing rename.
- Use `Rename::Exchange` when recovery needs the displaced item. Both entries must already exist. Return an error if a volume cannot perform the operation atomically. Reserve `replace_at` for intentional replacement of private records.
- Choose the copy mode at the call site. A snapshot needs the source bytes and metadata. Synchronization copies metadata after the data transfer. The editor preserves extended attributes and ACLs while keeping the edited bytes.
- Keep cancellation, ownership checks and rollback with the operation. Native callbacks must finish before their borrowed state is released. Rust panics must never unwind through a C callback.

## Verification

Run the [filesystem contract tests](../src/platform/fs/tests.rs) on every backend. They exercise collisions, replaced directories, symlink handling, interrupted enumeration and metadata-only copies.

```sh
cargo test --locked --release --bin rove platform::
```

On macOS, run these additional tests in a logged-in desktop session. They use a private pasteboard, temporary files and a local sandboxed command. They do not start an agent or connect to a server.

```sh
cargo test --locked --release --bin rove -- --ignored --test-threads=1 \
  private_pasteboard file_changes_rename_delete_root_replacement check_reads_proposed_result
```

A new backend must provide the operations used by `crate::platform` and keep unsupported features unavailable until their guarantees can be met. See the [Linux guide](linux.md) for runtime dependencies and current limitations.
