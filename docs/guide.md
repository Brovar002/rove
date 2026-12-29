# File manager guide

[Rove](../README.md) · [Keyboard reference](#keyboard-reference) · [Agents and workflows](agents.md)

This guide uses macOS key names. See [Linux shortcuts](linux.md#keyboard) for Control, Alt and terminal bindings.

Use one pane to choose files and the other to set their destination. Most actions work on the marked items. With nothing marked, they use the item under the cursor.

## Panes and tabs

Press `Tab` to switch panes. Use `Enter` to open a folder or launch a file in its default desktop app. The command palette (`⌘K`) can also reveal files in the system file manager or copy their paths. Type part of a command name in English or Russian, use the arrows to select it and press `Enter`. Results use the active language. You can also search by the shortcut displayed in the palette, such as `F5` or `cmd+shift+f`. Words can appear in any order. Press `Esc` to return to the field or pane you were using.

- **Paths.** Click an ancestor in the path to jump there. Click the current folder name or press `⌘L` to select the whole path for replacement. Going up selects the folder you left. Back and Forward remember the cursor in each local folder for that visit. Each tab keeps its own history.
- **Tabs.** `⌘T` opens a tab and `⌘W` closes it. Each pane numbers its own tabs. Use `⌘1`–`⌘9` for the first nine or `Ctrl Tab` and `Ctrl Shift Tab` to cycle through all of them.
- **Filter.** Press `⌘F` or click the filter icon next to the path. Clear the query and press `Esc` to hide the field. Moving focus leaves the field in place. In a large local folder, you can continue typing while Rove prepares the matching rows. Wait for the list before opening a file.
- **Sort.** Click a column heading to sort. Click again to reverse the order. The available keys are name, extension, size and modification date.
- **Status.** The bottom of each pane shows folder and file counts and total file size. Marking items switches the total to the marked files. If you only mark folders, the size disappears because Rove does not count their contents recursively.
- **Permissions.** The status line shows the current name and, when space allows, Unix permissions. Hover for an explanation of owner, group and other permissions. Symlinks show the link's own mode. This indicator is hidden in archives and SFTP panes.

Rove reads directories in the background and draws visible rows on demand. It groups FSEvents notifications on macOS and inotify events on Linux to refresh visible local folders. After an unambiguous rename, the cursor and mark follow the file. `⌘R` refreshes manually. If opening a directory takes unusually long, check for a macOS access prompt or use `⌘L` to go elsewhere.

If a folder stops responding or access is revoked, a failed refresh clears its stale rows and marks. Check the folder's permissions or reconnect the volume, then choose **Retry**. The tab keeps its path and filter.

### File actions

Right-click a row to see its actions. On macOS, Control-click opens the same menu. On Linux, Control-click toggles the row selection. You can also press `Shift F10` in a file pane. Use the arrows, `Home`, `End` or `Tab` to choose an action, then press `Enter`. Press `Esc` to dismiss the menu. The shortcut column follows your function-key assignments.

[View the command palette in the Dusk theme](images/commands.png).

- Right-click a marked row to work on the group. Right-click a different row to act on that item alone. Dismissing the menu leaves your marks intact. Starting a single-item transfer from an unmarked row clears the other marks.
- `Shift F10` uses the marked items even if `Space` moved the cursor to the next row. With no marks, it uses the cursor.
- A local folder can open in a new tab or in the opposite local pane. The latter keeps the original pane active.
- Right-click empty space for actions on the current folder. See [Archives](#archives) for operations inside a ZIP. SFTP actions depend on the selected item and the other pane.

`Page Up` and `Page Down` use the number of rows that fit in the pane. Hold `Shift` and use `↑` or `↓` to extend a selection. Reverse direction to shrink it without removing earlier marks. `⌘⌥A` clears the active pane's marks.

### Settings and saved layouts

Open the sliders icon in the upper right or press `⌘,`. `Tab` switches sections, `↑` and `↓` select an option, and `←` and `→` change its value. Changes take effect immediately and save automatically. Separate Rove windows merge independent preference changes. If two windows edit the same list or setting, Rove reports the conflict and asks before quitting with unsaved changes. `Esc` closes Settings.

**Appearance** offers English and Russian, the Arch, Dusk and Pine themes, and three row heights. File icons and the function key bar can be hidden separately. A new session starts in English with Arch and Classic row height. Upgrading preserves the previously selected language.

**Keyboard** lets you assign actions to `F2`–`F10` in the file panes. The function bar and command palette reflect the new assignments. Press `⌘⌫` in this section to restore the defaults. The viewer, editor and search window keep their own bindings.

Press `⌘D` to bookmark the current local folder or remove its bookmark. The star next to the path and `⌘B` open a filterable list of favorites and workspaces. Press `⌘⇧B` to name and save the current layout. A workspace records both panes' local tabs, sort orders, active pane and hidden-file setting. Select it and press `Enter` to restore it. `⌘⌫` or the × button removes the list entry and leaves the files alone. You can save up to 128 bookmarks and 32 workspaces.

The session also remembers paths, tabs, window bounds and terminal height. The default file is `~/Library/Application Support/Rove/session.json`. Set `ROVE_STATE_DIR` to use another directory. Rove restores up to 32 tabs per pane and limits the session file to 1 MiB. [Agent tasks](agents.md#data-and-permissions) have their own storage location.

If a session is corrupt, oversized, unreadable or written by a newer version, Rove starts with defaults and leaves the original in place. Quit Rove and back up the file before repairing it or moving it aside. A missing file is recreated on the next save.

## Find, preview and edit

### Quick open

In a local folder, press `⌘P` and type letters from a name or path in order. For example, `wnlst` matches `WindowList.rs`. Select a match with the arrows. `Enter` enters a folder or selects a file, and `⌘Enter` reveals the item in its parent folder.

Quick open searches in the background, respects the current hidden-file setting and skips symlink traversal. It scans up to 500,000 entries and 128 levels, displays the best 150 matches and releases the list when closed.

### Search by name and content

Press the Search button, `⌘⇧F` or `⌥F7` to search the active folder and its descendants. Enter part of a file name or a pattern such as `*.rs` or `report-??.txt`. Patterns match the entire name. Press `Tab` to enter text to find inside files. You can leave either field empty.

- `Enter` in a field starts a search. `⌘Enter` also starts it. `⌘I` toggles case sensitivity and `⌥H` toggles hidden entries.
- In the results, `Enter` reveals the item in a pane. `F3` opens the viewer and `F4` opens the editor. Both jump to the first content match when searching inside files.
- Press `⌥P` (**To panel**) to put the current results in a new tab in the active pane. The original folder stays open. If a scan is still running, the tab contains the hits received so far.
- `Esc` interrupts a scan or closes the search window.

Each field accepts up to 4,096 bytes. Search returns up to 10,000 results and descends up to 128 levels. It skips symbolic links and special files. During a content search, a zero byte in a block read from a file marks it as binary.

### Search tabs

For example, search for `*.rs` containing `fn main`, then press `⌥P`. The **Folder** column shows each file’s relative folder and the line of its first match. A dot means the search root. Hover over the location to see the full path.

| Key | Action |
| --- | --- |
| `Enter` | Select a file in its containing folder or open a directory. The results stay in their own tab. |
| `F3` / `F4` | View or edit at the first content match. In the viewer, `F4` carries a selected match into the editor. |
| `Space`, then `F5` / `F6` | Mark files across folders and copy or move them to the opposite local folder. Check the full paths in the confirmation. |
| `F2` / `F8` | Rename a file or a group in one folder, or send selected items to the Trash. |
| `⌘F` / `⌥F7` | Filter the current list by name or edit the original search. |
| `⌘R` / `Esc` | Repeat the recursive search or stop the refresh. |
| `⌘W` / `⌫` | Close the results tab. |

A search tab references real local paths. File operations affect the originals. Choose a regular folder as the destination and mark a folder separately from its contents. Rove rejects overlapping sources. A partial list can also indicate inaccessible folders or the result limit. Refresh after external changes. Search queries and hit lists are temporary and stay out of the saved session.

### Find duplicates

Open a local folder, press `⌥F7` and choose **Duplicates** (`⌥D`). You can also search the command palette for **Find duplicates**. The scan starts in the active folder and includes its subfolders, independent of any marks or name filter in the pane. No index is built in the background.

The left pane groups identical files by potential savings. The right pane shows the paths in the current group. Nothing starts marked for removal.

| Key | Action |
| --- | --- |
| `Tab` or `←` / `→` | Switch between groups and files |
| `↑` / `↓` | Move the cursor |
| `F3` / `Enter` | Preview a file / reveal it in the file manager |
| `K` | Keep the current copy |
| `Space` | Toggle an individual mark while keeping at least one file in the group |
| `⌘A` | Mark extra copies in all groups or clear the marks |
| `F8` | Review the pairs of paths side by side |
| `⌘Enter` in the review | Move only the reviewed copies to the system Trash |
| `⌥H` / `⌘R` | Include or exclude hidden files / rescan |

Rove checks size, streams SHA-256 for possible matches and compares bytes. It checks the files again before moving a copy to the Trash. Different encodings of the same photo stay separate. Identical contents can still serve different purposes, particularly in project folders. Inspect the paths before confirming.

The scan skips symbolic links, files with multiple hard links, other mounted devices and protected folders such as Git metadata and Trash. On macOS it leaves application packages, document packages and photo libraries alone. Files with nonempty or unreadable resource forks are excluded. The scan has limits of 250,000 entries, 96 directory levels and 64 MiB of stored paths. Check the skipped and limit indicators. Extra bytes are a logical estimate. Hard disk use also depends on compression, shared storage and when you empty the Trash.

### Preview and viewer

Press `Ctrl Q` to turn the opposite pane into a **quick view**. Keep the cursor in the file list and use `↑` and `↓` to inspect each item. Press `Ctrl Q` again or `Esc` to restore the pane. If you remap quick view, the preview header shows your current shortcut. Use `F3` to open the full file viewer.

- **Files and search results.** Preview text, binary data or images. In a text search tab the preview jumps to the match. On SFTP use `F3` to fetch a file explicitly.
- **Folders and archives.** Preview up to 128 entries. For an archive larger than 128 MiB, use `Enter` to browse it. Inside an open archive, quick view can read individual files up to 32 MiB.
- **PDFs.** Quick view renders the first page locally using `sips` on macOS or [`pdftoppm` on Linux](linux.md#optional-tools). The input limit is 32 MiB and the renderer has eight seconds to finish.

Rove reads text and hex in 64 KiB pages with a small overlap for characters and matches that cross a boundary. The first page uses line numbers. Later pages show row numbers relative to the page, prefixed with `+`. The status bar shows absolute byte offsets.

| Key | Action |
| --- | --- |
| `Page Up` / `Page Down` | Previous or next page, including while searching |
| `⌘Home` / `⌘End` | First or last page |
| `F7` or `⌘F` | Search across the entire file. Text search ignores case and treats the query literally. |
| `Enter` / `⇧Enter` in search, or `⌘G` / `⌘⇧G` | Next or previous match, wrapping at the ends |
| `⌘L` | Jump to a zero-based byte offset, such as `65536` or `0x10000` |
| `⌘⇧H` | Toggle hex. Search for byte pairs such as `ff 00 41` in this mode. |
| `F8` | Choose Auto, UTF‑8, Windows‑1251, KOI8‑R, UTF‑16LE or UTF‑16BE with the arrow keys and press `Enter` |
| `⌘⇧L` | Follow the end of a local text log. Repeat to stop. |
| `F4` | Edit eligible local UTF‑8 text at the selected match or visible position |
| `Esc` | Leave the current tool, then close the viewer |

The search query is limited to 1,024 UTF‑8 bytes. Auto checks for a byte order mark and otherwise uses UTF‑8 for text. Choose a legacy encoding explicitly. The choice affects the view only. Following a log also handles truncation and replacement of the file at the same path. SFTP and archive previews are temporary snapshots. Images are limited to 32 MiB and 16 megapixels. Animated files show their first frame.

### Editor

`F4` opens regular UTF‑8 files up to 4 MiB with lines up to 64 KiB. Line numbers and the status bar track the cursor. The file name selects syntax highlighting for Rust, JavaScript, TypeScript, Python, shell scripts, C/C++, Go, JSON, YAML, TOML and SQL. Other files use plain text.

- **Jump.** Press `⌘L` or click the position in the status bar. Enter a line or a line and column such as `42:8`. Both start at one.
- **Find.** Press `⌘F` and enter a single line of text. Toggle **Aa** to match case. Use `⌘G` and `⌘⇧G` to move between literal matches.
- **Replace.** Press `⌘⌥F` on Mac or `Ctrl+H` on Linux. Use `Tab` to switch fields. In the replacement field, `Enter` replaces one match and `⌘Enter` replaces all matches. On Linux use `Ctrl+Enter`. Leave the replacement empty to delete matches.
- **Undo.** A full replacement counts as one edit. Use `⌘Z` to undo or `⌘⇧Z` to redo. Press `Esc` to leave the tool and return to the text.

Use `⌘S` or `F2` to save. Closing with `Esc`, `⌘W` or `⌘Q` prompts you about unsaved edits. Rove preserves the byte order mark, original line endings and standard file permissions. Before replacing a local file it checks that the owner and group will be preserved. If the file changed on disk, the editor keeps your edits in memory and stops the save. It refuses to open symbolic links and hard-linked files for writing.

## File operations and undo

### Copy, move, create and delete

In a local folder, `F5` copies to the opposite pane, `F6` moves, `F7` creates a folder and `F8` moves items to the Trash. Before confirming a copy, move or deletion, scroll through the full list with the mouse or `Page Up` and `Page Down`. Items from a single folder share a path heading. In the destination field, `~` means your home folder.

The untouched destination of a copy or move retains its original file-system path, including unusual bytes and line breaks. Rove escapes these characters in the input. Editing that input supplies a new path.

Operations run in a background queue with progress and cancellation. Rove checks the device and inode of selected sources before a move or deletion. If an item was replaced while waiting, refresh the pane and select it again. Changes to the contents of the same file can keep its identity. **Cancellation stops the remaining work.** Already completed operations can remain on disk.

If names collide, compare the two versions side by side. Regular files show size and modification time. The **Newer** indicator uses modification time. During extraction Rove hides the timestamp of the temporary copy. Use `←`, `→` or `Tab` to choose **Keep both** (the default), **Replace** or **Skip**. Press `Enter` to confirm or `Esc` to stop the operation. Replace is unavailable when both paths refer to the same object.

**With the default options, replacing a folder replaces it as a whole.** Rove stages a copy before putting it in the destination. It preserves permissions, dates, extended attributes and symbolic links. Replaced items go to the Trash. See [Linux notes](linux.md) for volume requirements. When moving between volumes, Rove moves the source to the Trash after verifying it and publishing the copy.

### Transfer options

For a normal copy, press `F5` then `Enter`. For a local move, use `F6`. To narrow a transfer, click **Options** or press `⌥O` (Linux `Alt+O`). `Tab` and `Shift Tab` cycle through the fields. Collapse the section to see a summary. Options apply to the current job and its retries. Each new job starts with empty masks and both switches off.

| Option | How it works |
| --- | --- |
| **Include** | Leave empty for all files. Try `*.rs; *.toml` for Rust sources and manifests. |
| **Exclude** | Try `target; .git; *.tmp`. An excluded folder is skipped with all its children. Exclusions take priority. |
| **Skip identical** · `⌥I` / `Alt+I` | Compare regular files with the same name and size by content. Timestamps alone never decide a match. Skipped files stay at the source, including during moves. |
| **Resume** · `⌥R` / `Alt+R` | Keep a private partial file if copying stops. Repeat the same transfer with Resume enabled. Rove checks the saved bytes against the source before continuing and verifies the completed file. |

Separate masks with `;` or `,`. Use `?` for one character, `*` within one path component and `**/` for any depth, including zero folders. Names without a slash match at any depth. Paths such as `src/**/*.rs` start inside each selected folder. Matching ignores case. Each field accepts up to 64 masks and 1,024 bytes. Masks omit empty folders.

For local folders, enabling any of these options merges matching directories file by file. Unrelated files in the destination survive. If a folder collides with a file or link, the merge stops. A filtered move leaves the source directory structure in place for excluded files and undo. Merges are limited to 16,384 entries. A move of a whole folder to a free name on the same volume can still use a single rename.

**After interruption**, check the destination for completed files first. For an eligible job, use `F12` and `Enter`. After restarting Rove, [review the saved job](#after-a-restart) in F12. If no entry is available, choose the same source, destination and options manually. A visible destination file never serves as a partial copy. Private staging files use disk space until a successful retry or manual cleanup. Keep the staging area intact if you plan to continue.

### Background operations

Press `F12` or click the clock to see the running job, waiting jobs, transfers saved for review and the last 32 results in this session. Local operations, SFTP transfers and SFTP sync plans share one queue. Press `Esc` to return to the files while work continues.

| Key | Action |
| --- | --- |
| `↑` / `↓`, `Home` / `End` | Inspect a job, its paths and any error or backup location |
| `Space` | Pause or resume the active job when available |
| `⌥↑` / `⌥↓` | Move a waiting job earlier or later |
| `Delete` or `⌫` | Request cancellation or remove a waiting job |
| `Enter` | Review a saved job, retry an eligible copy or compare folders again for SFTP sync |

A pause takes effect at a safe stopping point. Some stages, including the final rename, must finish first. Creating a folder and packing an archive do not support pause. Rove offers a retry for eligible copies, resumable local moves and archive creation jobs that stopped before publishing any items and have no undo actions. For remote jobs, reopen the same folders with the original login methods first. Clearing history leaves saved transfers, files and backups in place.

### After a restart

A count by the clock means that transfers are available for review. Rove opens the file panes as usual. It waits for your confirmation before starting any saved transfer.

1. Press `F12`. **Interrupted** identifies an operation that had started. **Saved** identifies work that was still waiting. Select a row to check its paths and masks. Use `⌥↑` / `⌥↓` (Linux `Alt+↑` / `Alt+↓`) to reorder the saved list.
2. Press `Enter` to recheck the selected job. For local operations Rove verifies the original destination and selected sources. Review the remaining items and options, then confirm. `Esc` keeps the saved job. Other saved jobs stay idle.
3. To forget an entry, select it in `F12` and press `Delete` or `Backspace`. This removes only the task description. Files, partial data and backups stay where they are.

**File safety.** F5 scans folders again. F6 also checks the recorded directory contents. Rove omits individual items it can verify as completed. After an interruption **Skip identical** starts enabled to protect existing work. A partially merged folder requires this option. **Resume** reuses a verified private prefix only if the original job saved one. A copy without a checkpoint may need to start from the beginning. An unavailable volume, a changed source, or a move with an uncertain result can block review. Inspect both folders before starting a new operation.

**SFTP.** Reconnect the original folders with the same server addresses and login methods. For two servers, reconnect both panes. Loading the queue does not launch SSH. Remote copies keep the original selection and options. A sync opens a fresh comparison so you can select the changes again. Existing server directories still block a copy. Inspect an incomplete directory transfer before retrying.

**What is saved.** Local F5/F6, clipboard copies, SFTP uploads, downloads, transfers between servers and SFTP sync directions are eligible. Archive actions, folder creation, Trash and clipboard cuts stay in the current session. A same-folder clipboard copy with an uncertain generated name requires manual review. History and Undo remain session-only.

Rove stores job descriptions in a private `transfers` directory under its state folder. They include paths, file metadata, masks, SFTP addresses and login methods, which can include a configured identity file path. They contain no password, key material or live connection. A window holds its own jobs exclusively. Limits are 4,096 selected roots per job, 4 MiB per record and 128 jobs or 32 MiB per window. A warning in F12 indicates a persistence problem. Normal transfers remain available.

### Undo and recovery

**After an unexpected exit.** Start with [F12](#after-a-restart) to continue a saved transfer. The **File recovery** strip below the panes shows retained files and backups that need inspection. Choose **Review** or press `⌘K` and search for **Recover interrupted operations**. Recovery never restarts a transfer or automatically replaces a file.

| In File recovery | Action |
| --- | --- |
| `←` / `→` | Select a retained item |
| `Enter` | Show the retained or restored item in a pane |
| `⌘Enter` | Confirm a restore when the original has been verified |
| `⌘R` | Check again after reconnecting a volume or resolving a conflict |
| `Esc` / `H` | Close the review / hide the strip for this session |

If the original name is free, restore puts the retained version back there. If the name is taken, **Restore alongside** chooses a free name such as `report (2).txt`. A changed item or a different volume blocks automatic placement. Reconnect the original disk, then refresh. A remounted disk may have a different device identity. If verification keeps failing, inspect the displayed location manually.

An **Incomplete copy** can be inspected with `Enter`. Compare it with the source and retry the copy if needed. Rove never promotes partial bytes to the destination or automatically deletes them during recovery. Remove an incomplete copy manually only after checking that you have everything you need. A replacement interrupted between renames can leave both a previous version and a partial copy.

**Storage and scope.** Recovery records sit in a private `recovery` directory beside `session.json`. They include native paths and file identities. Retained data stays inside a hidden `.rove-operation-*` directory in the destination folder. Keep both until recovery is complete. Rove writes a record before moving a previous version aside, staging a case-only rename or temporarily holding an item during undo. A live worker locks its record so other Rove windows skip it. The startup check also recognizes interrupted staged copies and archive creation.

Recovery covers retained files, not a replay of every user action. A completed same-volume rename, something already sent to Trash, or a queued job that never started may have no staged copy. The `⌘Z` history lasts for the current session only. These safeguards cannot repair damaged media.

**Disk errors.** When a transfer runs out of space, hits a disk quota or loses its destination, Rove stops that batch. Check which items already completed before retrying. Cross-volume moves compare ordinary file bytes and symlink targets before recycling the source. This extra read can take time. If verification fails, Rove keeps the source.


Press `⌘Z` in a file pane to undo the last available local operation. The session keeps up to 32 operations and 16,384 individual actions in total. Undo covers local copy, paste, move, single and batch rename, file organization, folder creation, archive creation, extraction and [ZIP changes](#editing-a-zip). Undoing a local file copy moves the copy to the Trash.

Rove can restore deleted or replaced items, including duplicates, when the system returns an accessible Trash path. If an item has changed or its name is occupied, undo can stop. You can also restore items from the Trash in Finder, dragging them back if needed.

A cancelled batch can still have undoable changes. If a batch replaces the same destination twice, Rove cannot reliably undo both versions. Rove reports that this batch has no undo entry and keeps earlier entries. In this case `⌘Z` refers to the previous recorded operation. The activity strip only offers Undo while the displayed operation is the most recent entry. Use **Keep both** to preserve both versions.

[File comparison](#compare-files), SFTP, folder sync and agent edits have their own recovery options outside this undo history. See [sync backups](#compare-and-sync) and [agent recovery](agents.md#review-and-apply-changes).

### Clipboard and drag and drop

Mark items with `Space` or position the cursor on a single item. Copy with `⌘C` or cut with `⌘X`, then switch to the destination and press `⌘V`. An arrow marks cut items. `Esc` in a pane cancels the cut. Pasting a copy into its original folder picks a free name such as `report (2).txt`.

The clipboard works with Finder. Cut-and-paste moves files only within the current Rove session. Other apps receive regular file references.

Drag a row or marked group to a local pane, folder or `..` row. Check the destination before confirming. The default is copy. Hold `Shift` when dropping inside Rove to move. A drop from Finder proposes a copy. To copy into Finder, drag beyond the Rove window edge. Archives and SFTP do not support drag and drop.

### Rename

`F2` or `Shift F6` edits a single name. For files, the initial selection leaves the last extension untouched. `⌘A` selects the extension too. `Enter` accepts and `Esc` cancels. If a name is taken, choose another. Use `F6` to move an item to another folder.

Mark several items and press `F2` to batch rename. `⌘⇧R` or `Ctrl M` opens the pattern editor directly. `{name}` means the name without its final extension, `{ext}` includes the leading dot, and `{n}` numbers items in pane order. For example, `Photo-{n:03}{ext}` produces `Photo-001.jpg`, `Photo-002.jpg` and so on.

Set a replacement string, starting number and digit width. `⌘I` cycles case modes, `⌘R` resets the fields and `Tab` moves between them. Check the preview and press `⌘Enter` to apply. Conflicts block the operation. On failure Rove attempts to restore the original names without overwriting other files. If Rove quits mid-rename, open Recovery after restarting. The recovery record tracks both staged names and names already published. Check the original and staging folders before manual changes. Recovery stops if a name is occupied or an item has been replaced.

### Rename templates and file fields

Press `⌘J` in batch rename to insert a field. For example, `{date}_{time}_{n:03}{ext}` produces `2024-02-29_131512_001.jpg`. Press `⌘E` to enable regular expressions for the **Find** field. Matching runs on the filename stem. For example, use `^IMG_(\d+)$` and `Frame-$1` with `{name}{ext}` to rename `IMG_2001.png` to `Frame-2001.png`. Named groups use `${name}` and `$$` inserts a literal dollar sign.

| Field | Value |
| --- | --- |
| `{name}`, `{ext}`, `{n:03}` | Original stem, extension with its dot, counter in pane order |
| `{date}`, `{time}` | Capture date and time as `YYYY-MM-DD` and `HHMMSS` |
| `{year}`, `{month}`, `{day}` | Four-digit year, two-digit month and day |
| `{modified}`, `{created}` | File modification date and creation date when available |
| `{camera}` | Camera model from EXIF, with unsafe separators replaced |
| `{width}`, `{height}`, `{size}` | Pixel dimensions when available and file size in bytes |

Date fields prefer EXIF `DateTimeOriginal` as recorded by the camera. If it is unavailable or invalid, Rove uses the file modification time in the local time zone. A `.raw` file with a supported container can supply EXIF data. An unrecognized container and missing capture time are shown separately in the organization preview. Metadata reads are bounded. Missing required fields such as the camera model are flagged in the preview. Rove reads metadata locally and leaves image contents untouched.

### Organize files

Use `⌘⇧O` in a local folder. With marks, the preview uses only the marked files. Without marks, it uses the visible files, including the current filter. Folders and symlinks are skipped. This operation is limited to the current directory and its destination subfolders.

1. Choose **Downloads** (`⌥1`) to group by category, **Photos** (`⌥2`) for year and month, **Documents** (`⌥3`) or **Music** (`⌥4`) for groups by extension.
2. Edit the mask or relative path if needed. For example, `*.jpg, *.png` and `{year}/{month}/{name}{ext}` keep the original filenames. `{kind}` uses a category in the active language, and `{type}` uses the uppercase extension. A slash separates folders. The last part sets the filename.
3. Review the destination tree. The photo preset marks dates taken from file modification time. Click a folder heading to toggle its files or press `Space` on a row. Conflicting rows are blocked. Existing files are never replaced.
4. Press `⌘Enter` to review the selection and `Enter` to move it. `Esc` backs out of confirmation. After a successful move, `⌘Z` in the pane reverses the batch and removes empty folders created by that operation.

Both batch rename and file organization use `⌘S` to save settings and `⌘P` to load them. Each tool stores up to 32 named presets in the local session. Select a saved preset and press `Delete` or `⌫` to review removal. These commands do not call AI services. Each batch can include up to 16,384 items.

## Archives

Press `Enter` or `Ctrl Page Down` on a local ZIP, TAR, TAR.GZ, TAR.BZ2, TAR.XZ, 7z or RAR file. The archive opens in the current pane. Press `Enter` on a folder or on another archive inside it. In a pane with a single tab, `⌘W` on macOS or `Ctrl+W` on Linux closes the current archive level. Rove opens up to four levels of nested archives. `Backspace` goes up one level. At the root it takes you back to the containing folder or outer archive. Use `⌘R` to refresh after an external change.

- **Inspect or extract.** Use `Ctrl Q` to scan entries or `F3` to view a file. To extract files or folders, open a local destination in the other pane, mark the entries with `Space` and press `F5`. If a name already exists, choose replace, keep both or skip.
- **Open a protected archive.** Enter the password in Rove when prompted. It stays in memory while the archive is in use. Rove uses libarchive for regular archives and supported encrypted ZIPs. Protected 7z and RAR files also need 7-Zip with support for the archive's codec. On macOS, Rove looks for `7zz` in `/opt/homebrew/bin`, `/usr/local/bin`, `/opt/local/bin` or `/usr/bin`. See [optional Linux tools](linux.md#optional-tools).
- **Create an archive.** Select items from one local folder and press `⌥F5`. Choose ZIP, TAR, TAR.GZ, TAR.BZ2 or TAR.XZ using the buttons, `Tab` or `Shift Tab`. Typing a recognized suffix such as `.tgz` also selects the format. Confirm with `Enter`. Rove uses `/usr/bin/tar` on macOS or `bsdtar` on Linux, verifies the result with libarchive and publishes it next to the sources under a free name. New archives omit resource forks, ACLs and extended attributes. Compressed TAR files are read sequentially.

### Editing a ZIP

Open an unencrypted local ZIP directly from its folder. Nested archives, protected files and other archive formats are read-only. ZIP updates support stored and deflated entries. For transfers, open the destination in the opposite pane and press the key in the source pane. Choose a free name when adding, moving or renaming an entry inside a ZIP.

| Task | Keys |
| --- | --- |
| Edit a UTF‑8 text file | `F4`, then `⌘S` to save back into the ZIP |
| Create a folder or rename one entry | `F7` or `Shift F6` |
| Remove marked entries from the ZIP | `F8`, then review and confirm |
| Add local files or copy entries from another archive | `F5` |
| Move local items into the ZIP | `F6`. Rove verifies the ZIP before sending the originals to the Trash. |
| Move entries out to a local folder | `F6`. Choose a destination with free names. |
| Move entries within one ZIP | Open that ZIP in both panes, choose different folders and press `F6`. Between different ZIPs use `F5` to copy. |

After a save or rename, the cursor follows the entry even when its sort position changes. Removing an entry selects a nearby row. Other visible marks survive the change. Undo restores the previous position if you have kept the cursor in place.

Rove builds and checks a replacement beside the ZIP before swapping it into place. Each available undo keeps a previous version in a hidden `.rove-zip-*` folder beside the ZIP. Leave room for these copies. `F8` removes entries from the ZIP itself. To restore them, press `⌘Z` in a file pane. ZIP changes share the local undo history, which lasts for the current session. Undo stops if the archive has changed outside Rove.

**Archive limits.** Paths must be UTF‑8. Limits include 50,000 entries, 64 directory levels, 512 MiB per file, 2 GiB for the archive and 2 GiB for the expanded contents. A path can use up to 768 bytes, with up to 255 bytes per component and 16 MiB of indexed paths in total. Rove rejects expansion above 512 times the compressed size when the result exceeds 16 MiB. Split and ZIP64 archives, links, special files, unsafe paths and conflicting paths are unsupported.

## Compare files

Place the cursor on one text file in each pane and press `⌥D` (Linux `Alt+D`). A single mark in a pane takes priority over its cursor. Clear extra marks first. Either side can be a local file, a search result or a file in a connected SFTP pane. Extract archive entries before comparing them.

1. Click a changed line or use `↑` and `↓` to select a block. `Home` and `End` jump to the first and last changes. Rove scrolls horizontally to reveal a change after a long common prefix. Use `←` and `→` to pan. After a refresh, Rove selects the change nearest the previous position.
2. Press `⌥→` to copy the selected block from left to right or `⌥←` to copy it from right to left. **Copying an empty block removes the corresponding lines from the destination.**
3. Check the destination and line range. Press `⌘Enter` to save that change, or `Esc` to cancel. Rove checks both files again before writing. If either changed, reload with `⌘R` and review the new comparison.
4. To undo the last change while the comparison is open, press `⌘Z` and confirm. Reloading or closing with `Esc` clears this undo. A remote save also keeps the previous file on the server as in the [SFTP editor](#sftp).

Line endings count as differences. `∅` at the end of a line means it has no final newline. Copied lines retain their endings. The destination keeps its byte order mark, if any. A read-only file can be a source. Each file must be regular UTF‑8 text up to 4 MiB, 65,536 lines and 64 KiB per line. Rove skips symbolic links and refuses local files with multiple hard links.

## Compare and sync

### Compare two trees

Open a local folder in each pane. For a server, see [Sync with an SFTP folder](#sync-with-an-sftp-folder). Click the opposing arrows or press `⌘⇧D`. Rove compares relative paths, types and file contents. For symlinks it compares the stored targets. It ignores dates and permissions. Comparison is read-only.

| Key | Action |
| --- | --- |
| `0` / `1` | All entries / differences |
| `2` / `3` | Only on the left / only on the right |
| `4` / `5` | Changed files / conflicting types |
| `6` / `7` | Errors / identical entries |
| `Space` | Show the line-by-line diff |
| `Tab`, then `F3` | Choose a side and open its file |
| `Enter` | Move the pane cursors to the selected items |
| `⌥H` / `⌘R` | Toggle hidden entries / refresh the comparison |
| `Ctrl C` | Stop the scan |

Comparison handles up to 100,000 paths and 128 levels. Text diffs are limited to 128 KiB per side and 4,000 output lines.

### Sync in one direction

1. Open two different local folders and press `⌘⇧Y`, or choose **Sync** from a comparison. The initial source is the pane active when you opened the comparison or plan. `Tab` reverses it. `←` and `→` point toward the destination.
2. **Check the full plan.** It covers the whole compared tree, regardless of the current results filter. To include hidden entries, show them before comparing or toggle `⌥H` in the comparison.
3. Review the **New folder**, **Copy** and **Replace** rows. Replacements start unmarked. `Space` toggles a row. `⌘A` selects or clears all rows. Each direction keeps its own selection.
4. Press `⌘Enter` to check the destination and totals, then `Enter` to write. Use `Esc` to revise the plan or go back to comparison. During a write, `Esc` requests cancellation and rollback.

Items found only at the destination stay in place. Rove skips links and type conflicts. Git, Mercurial and Subversion metadata, Trash and private Rove directories remain excluded even when hidden files are visible. It blocks writes if the roots are identical or nested, the comparison is incomplete or a selected item has changed. Use `⌘R` to refresh and review the plan again.

Previous versions of replaced files go into a hidden `.rove-sync-backup-*` folder under the destination, using their original relative paths. Press `⌘⇧.` to show hidden files and copy back the version you need. Rove attempts rollback on failure or cancellation. A concurrent change can prevent full rollback.

### Sync with an SFTP folder

1. Open a local folder in one pane and an SFTP folder in the other. Activate the **source** pane. Press `⌘⇧D` to compare or `⌘⇧Y` to go straight to the plan.
2. In comparison, press `0` for all entries or `1` for differences. `F3` previews the local file when available. `⌥H` changes whether hidden entries are included. `Ctrl C` stops the scan. Press `Enter` to plan a sync.
3. Check the direction. `Tab` reverses it. Missing files and folders start selected. **Replacements require an explicit mark.** Use `Space` to toggle a row or `⌘A` to select or clear all. Each direction keeps its own marks.
4. Press `⌘Enter` to review the totals and destination. Press `Enter` to queue the selected changes, or `Esc` to revise the plan. Follow progress and find the backup path in [Background operations](#background-operations).

Rove reads file contents over SFTP to compare SHA-256 digests. Large trees can take time and bandwidth. The scan covers up to 100,000 entries and 64 levels. It excludes `.git` and names starting with `.rove-`. Links and conflicting types are skipped. Files found only at the destination stay in place.

Rove rechecks selected paths before writing. If something changed, compare again. Replaced files go into a hidden `.rove-sync-backup-*` directory under the destination. An interrupted SFTP rename can leave a file temporarily missing. If rollback cannot finish, reconnect and inspect the reported backup and destination before retrying.

## SFTP

Open **SFTP connections** with the server icon or `⌘⇧S`. You can also paste an `sftp://` URL into the path field with `⌘L`. Connections use the active tab. Disconnecting returns to its local folder.

### Save a connection

1. Enter a host or OpenSSH alias. You can paste `user@host:2222/folder` into the server field instead of filling separate fields. For IPv6 with a port use brackets, as in `user@[::1]:2222`.
2. Leave the user and port blank to use OpenSSH defaults. The start folder can be an absolute path like `/srv/site`. Leave it blank to open the server's default folder.
3. Enter a profile name, or leave it blank to use the server address. Choose the authentication method and press `⌘S` to save without connecting.
4. Choose a saved entry with the mouse or `↑` and `↓`. Use `Tab` and `Shift Tab` to switch fields, then press `Enter` to connect. Editing an entry and pressing `⌘S` updates it. Use `⌘N` for a new entry or `⌘⌫` and confirmation to forget the selected profile.

The profile list is stored locally in the session file and holds up to 64 entries. It can contain server names, usernames, ports, starting paths, the login method and a key file path. Rove remembers no password or private key contents. Profiles stay disconnected at launch. In a connected pane, `⌘D` opens the current server and folder in the connection manager for saving. Reconnect also opens the manager for review.

### Authentication

Rove uses `/usr/bin/ssh` and requires an already trusted server key. Verify a new host independently and configure it in OpenSSH first. A changed host key blocks the connection.

- **SSH key** (`⌘1`). Use the configured identity or SSH agent, or enter an absolute identity file path or a path beginning with `~/`. For an encrypted key, unlock it in your SSH agent before connecting.
- **Password** (`⌘2`). OpenSSH asks for the password in a separate prompt at connection time. Linux requires Zenity or SSH Askpass. The prompt passes the answer directly to OpenSSH. Never put a password into an address, profile name or custom command. This mode handles SSH password authentication. Keyboard-interactive challenges and multi-factor prompts are unsupported.

### Work with remote files

The pane supports history, filtering, rename (`F2`), folder creation (`F7`) and preview of regular files up to 32 MiB (`F3`). It refreshes roughly every 10 seconds when visible and active. Use `⌘R` for a manual refresh.

If the current server folder disappears or you lose permission to read it, a failed refresh clears the old rows and marks. Press `Backspace` to try the parent folder. If the folder becomes available again, refresh it with `⌘R` (Linux `Ctrl+R`) and select the files again.

If the server stops responding after a change, cancellation may leave the result unconfirmed. Reconnect and check the affected paths before trying again. Before a rename, Rove checks the parent folder and compares the item's mode, size and modification time with the listing. If a check fails, refresh and select the item again. SFTP v3 cannot guarantee that the server will leave the item unchanged between the check and the rename.

- **Transfer** — Mark files or folders in the source pane and press `F5`. Start on the local side to upload, or on the server side to download. Check the destination and press `Enter`. Rove queues the transfer, checks for existing names and calculates the size before copying. The confirmation shows the source and destination on separate rows. Hover over a shortened path to read the full location. The transfer uses the current SFTP connection. You can work in other tabs while it runs. The progress bar shows the byte count, percentage, average speed and estimated time left. Finalizing can take longer than the estimate. A download rereads the remote content and verifies the local staging tree before publishing. Budget about twice the file size in incoming traffic. These checks can detect a change during transfer but cannot provide a server snapshot.
- **Between two servers** — Open a separate SFTP session in each pane, mark files or folders and press `F5`. Check both addresses before confirming. Data travels through Rove in bounded blocks without a local payload file. Rove verifies both ends before publishing each top-level item. Pause and cancel work in `F12`. Resume and remote `F6` moves are unavailable on this route. After an interruption inspect both sides, then select only unfinished items.
- **Options over SFTP** — Masks apply recursively. **Skip identical** compares individual top-level files. An existing folder or a different file still blocks a transfer. For folder updates use [sync](#sync-with-an-sftp-folder). **Resume** is available for individually selected regular files between a local pane and a server. Uploads can reuse verified bytes on servers supporting `copy-data`. Other servers receive a fresh upload. Verification can require reading the complete file back.
- **Hidden files** — Folder transfers in either direction skip nested Rove recovery, staging and trash directories identified by their generated names. Rove reports how many it skipped. To copy a recovery folder, show hidden items with `⌘⇧.` and select that folder directly. Other hidden files, including `.env`, still travel with the folder.
- **Limits and cancellation** — A transfer supports up to 100,000 entries, 64 levels and 32 MiB of nested names. A symbolic link stops the scan. Press `F12`, select the transfer and press `Delete` to cancel. Completed top-level items stay in place. If cleanup fails, check the reported `.rove-sftp-*` location before trying again.
- **Reconnect** — For a key-based session Rove can reconnect once during a refresh or before starting a queued transfer. It checks the original directory before replacing the connection. A single upload or download with **Resume** enabled can also make one automatic attempt after a disconnect if a checkpoint exists and publication has not started. A batch or an unconfirmed rename requires inspection. For password sessions or a failed attempt, choose **Reconnect** or press `⌘R` and confirm the prefilled details. Rove never stores the password. A manual reconnection clears marks and refreshes the listing.
- **Permissions** — Select one readable file or folder and press `⌘I`, or choose **Permissions…** in the file menu. Toggle the owner, group and other permissions or type three octal digits such as `640`. Confirm with `⌘Enter` or **Apply**. Only this item changes. Removing owner access can require another tool to restore it. Rove rejects symlinks, special bits and private SFTP directories. The server must support changing permissions through a file handle. SFTP v3 cannot distinguish replacements with identical attributes.
- **Edit.** Use `F4` on a writable regular UTF-8 file up to 4 MiB. Press `⌘S` to upload the edits. Rove checks the server content and attributes against the version opened, verifies the staged upload and retains the original in `.rove-sftp-edit-*/original` on the server. Each successful save keeps a backup. If the file changed or the operation fails, the editor keeps your unsaved text. Copy it somewhere safe before closing.
- **Recover an interrupted save.** SFTP v3 uses two separate renames. The original name is briefly absent between renames even during a successful save. A disconnect can leave the destination absent for longer. Reconnect, show hidden files with `⌘⇧.` and inspect the reported folder for `original` and `new`. Back up both before resolving the conflict manually. The server must report compatible ownership and permissions. Rove cannot preserve hard-link relationships, ACLs or extended attributes through this protocol.
- **Server trash.** `F8` shows the selected group and its recovery location. Confirm with `⌘Enter` or the button. Rove moves the items to a private `.rove-sftp-trash-*` folder on the same server. Symlinks move as links. In a remote pane, `⌘Z` offers to restore the most recent group on that connection if the original names are free. The undo record lives in memory until you quit or replace it with a later group. The server folders remain on disk. Keep the location if you may need it later. If interrupted, inspect both folders before retrying.

## Local Git

![Inspecting changes to config.toml before staging](images/git.png)

Rove runs Git locally in the background. File badges show `M` for modified, `A` for added, `?` for untracked, `!` for a conflict and `D` for deleted content. Folders summarize changes below them. Badges may be missing if a command times out, returns too much output or encounters external filters or configuration includes.

The command line shows the current branch next to the path, or `HEAD` when detached. Click the branch there, choose **Git** in the toolbar or press `⌘G`. For a changed file, Rove opens its diff. For a clean file, it opens its history. Inside Git, clicking the branch name lists local branches. `Esc` returns to the file panes.

| View | Controls |
| --- | --- |
| `1` Changes | `↑` and `↓` select a file. `←` and `→` switch between the entire file and its hunks. `Space` stages the selection. |
| `2` Staged | Inspect the index. `Space` unstages the file or hunk while preserving working files. |
| `3` History | Browse up to 250 local commits for the selected file, following renames. Use the arrows to switch revisions. |
| `4` Branches | Select a local branch and confirm the switch. The working tree must be clean. |
| `5` Stash | Preview a saved change. `Enter` offers to restore it with the index and keeps the stash entry. The working tree must be clean. |

Use `Page Up` and `Page Down` to scroll the diff. `⌘R` refreshes repository state. Rove checks the state again before writing. If the repository changed, refresh and check the selection again.

**Commit.** `⌘Enter` opens the local commit form. Review the staged files, enter a message and press `Enter`. The commit includes the **entire index**. Commits from this view are unsigned and bypass user hooks. Use your normal terminal workflow when hooks or signing are required.

**Stash.** `⌘S` saves changes including untracked files. Rove supplies Git with ignore rules for untracked `.rove-operation-*`, `.rove-zip-*`, `.rove-archive-*`, `.rove-ai-recovery-*`, `.rove-sync-backup-*`, `.rove-sftp-*` and `.rove-rename-*` directories. It leaves the project's `.gitignore` unchanged. The application bundle includes these rules. For development, run through Cargo or use the standard project target directory.

**Conflicts.** Compare both text versions side by side and choose **Ours**, **Theirs** or a manually resolved **Worktree**. `Enter` asks for confirmation. The decision applies to the whole file. When replacing it, Rove saves the previous working version under `.git/rove-recovery/`. Resolution supports two existing text versions of up to 2 MiB each.

This view makes no network requests. External filters, configuration includes and external drivers can block it. Limits include 50,000 changes, 300 stash entries and 8 MiB of output per command. Hunk staging works for modified text files with unchanged permissions and up to 1,000 hunks.

## Custom commands and macros

Open the manager with `⌘⇧U` in a local file pane. These settings are saved with your session.

**Panel macro.** Press `Ctrl Shift R` to start recording. Move the cursor, mark items, change the sort order or switch panes with the keyboard. Press the same shortcut again to save, then `Ctrl Shift P` to replay once. Try recording two presses of `Space` followed by `Tab`. One sequence of up to 128 steps is kept. `Esc` cancels recording or playback. The recorder accepts panel navigation, sorting and selection steps. It cannot replay shell commands, network actions, file mutations or arbitrary text.

**Custom commands.** Press `⌘N` to add a template, `⌘E` to edit or `⌘⌫` to remove one. `Tab` switches fields. Use `⌘S` to save. Keep credentials out of templates, which are stored as plain text. You can save up to 24 commands.

| Placeholder | Value |
| --- | --- |
| `{cwd}` | Active folder |
| `{item}` | Path under the cursor |
| `{selected}` | Marked paths, or the cursor item if there are no marks |
| `{other}` | Local folder in the opposite pane |

For example, save `ls -lh {selected}`. Use placeholders as standalone, unquoted arguments. Rove quotes each path individually and rejects ambiguous substitutions. Pressing `Enter` on a saved command places the expanded text in the command line for review. Only a separate `Enter` runs it.

## Command line and terminal

**One command.** Press `Ctrl O` to focus the command line. Rove runs commands in the active local folder through `zsh -f -c` on macOS or the configured shell on Linux. The built-in `cd` command updates the pane and accepts quoted paths. The view keeps the last 512 KiB of output. `Ctrl C` stops the command and its child processes. Background processes started by the command end when it exits. Use `⌥Enter` to run the line in a new interactive session instead.

**Interactive terminal.** Click **Terminal** or use `⌘⇧T`. The terminal runs a PTY with ANSI emulation, scrollback, text selection and Unicode input. Drag its top edge to resize. The built-in zsh prompt shows the current directory and a nonzero exit status from the previous command. When a shell exits, its tab shows the exit code. Reopening the terminal selects a matching running shell or starts a fresh one.

Pasting a line break, including a trailing return, opens a preview for the destination shell. Press `⌘Enter` to send the reviewed text or `Esc` to discard it. Linux uses `Ctrl+Enter`. The input queue is limited to 1 MiB, including any bracketed paste markers. Rove leaves shell configuration files unchanged.

| Terminal keys | Action |
| --- | --- |
| `⌘T` or `+` | Start a new session |
| `Ctrl Tab` | Switch sessions |
| `⌘C` / `⌘V` | Copy selected text / paste |
| `Ctrl C` | Send the interrupt keystroke to the running program |
| `Shift Page Up` / `Shift Page Down` | Scroll through output |
| `⌘⌥Enter` | Expand the terminal to the window or restore the panes |
| `⌘⇧T` | Hide or show the terminal, keeping processes alive |
| `⌘W` | Close the current session and end its processes |

Quitting Rove ends its terminal processes. The **View** menu and command palette can start Codex CLI or Claude Code in a terminal. The CLIs handle sign-in. Direct terminal sessions run in the current directory. Use [Agents](agents.md) for a separate working copy and a review step.

### SSH terminals

Activate a connected SFTP pane and click **SSH** or press `⌘⇧T`. Rove opens a separate OpenSSH session in the displayed server folder. The terminal shows the host so you can distinguish it from a local shell. A matching live tab is reused. Use `+` for another shell. Changing folders in a pane leaves a running shell alone.

While the SSH terminal has focus, `Enter` sends your command to the shell and leaves the selected SFTP file closed.

The terminal uses the connection's host, user, port and login method. Password login prompts again. The server must allow interactive shells and provide `/bin/sh` with access to the same path as SFTP. If the starting folder cannot be opened, the session exits. **Reconnect** starts a fresh shell. Closing a terminal tab leaves the SFTP connection open.

On exit, the tab shows the status reported by OpenSSH. A shell can return the status of the last command, including `127` when a command was not found. For `255`, check the terminal output for details. Rove reports a signal or a missing exit status separately.

## Keyboard reference

These are the default file pane bindings. `⌘` means Command, `⌥` means Option (Alt), `⇧` means Shift and `⌫` means Backspace. Hold `Fn` if macOS uses the top row for media controls. `⌘,` opens Settings, where you can reassign `F2`–`F10`. Context-specific shortcuts are listed in the sections above and in the [Agents reference](agents.md#keyboard-reference).

| Navigation | Action |
| --- | --- |
| `Tab` / `Shift Tab` | Switch panes |
| `↑` / `↓`, `Home` / `End` | Move the cursor |
| `Page Up` / `Page Down` | Move by a page of visible rows |
| `Enter` / `⌘↓` | Open a file or folder |
| `Backspace` / `⌘↑` | Go to the parent folder |
| `⌘[` / `⌘]` | Go back / forward |
| `⌘L` / `⌘⇧G` | Enter a path |
| `⌘P` | Quick open by name or path |
| `⌘F` | Filter the current folder |
| `⌘⇧F` / `⌥F7` | Search by name and content recursively |
| `⌘⇧.` | Toggle hidden files |
| `⌘T` / `⌘W` | Open / close a tab |
| `⌘1`–`⌘9` | Select a numbered tab in the active pane |
| `Ctrl Tab` / `Ctrl Shift Tab` | Next / previous tab |
| `⌘D` / `⌘B` | Toggle the current folder's bookmark / open favorites and workspaces |
| `⌘⇧B` | Save a workspace |
| `⌘R` | Refresh the pane |
| `Ctrl F3` / `Ctrl F4` / `Ctrl F5` / `Ctrl F6` | Sort by name / extension / modified date / size |

| Files | Action |
| --- | --- |
| `Space` / `Insert` | Toggle a mark and move down |
| `Shift ↑` / `Shift ↓` | Extend or shrink a range of marks |
| `⌘A` / `⌘⌥A` | Mark all visible items / clear all marks |
| `Shift F10` | Open file actions |
| `⌘C` / `⌘X` / `⌘V` | Copy / cut / paste files |
| `⌘⇧C` | Copy a path |
| `F2` / `Shift F6` | Rename an item or a marked group |
| `⌘⇧R` / `Ctrl M` | Open [batch rename](#rename-templates-and-file-fields) |
| `⌘⇧O` | [Organize files](#organize-files) in the active folder |
| `⌥F7` then `⌥D` | [Find duplicates](#find-duplicates) |
| `⌥D` in a file pane | [Compare files](#compare-files) and apply individual changes |
| `Ctrl Q` | [Quick view](#preview-and-viewer) in the opposite pane |
| `F3` / `F4` | Open the viewer / editor |
| `F5` | Copy to the other pane, transfer over SFTP or extract from an archive |
| `F6` / `F7` | Move to the other pane / create a folder |
| `F8` / `⌘⌫` | Move to the Trash |
| `⌘Z` | Undo a local file operation |
| `⌥F5` | Create a ZIP or TAR archive from selected items |
| `Enter` / `Ctrl Page Down` on an archive | [Browse an archive](#archives) in the current pane |
| `F4` / `F5` / `F6` / `F7` / `F8` in a writable ZIP | [Edit, copy, move, create a folder or remove entries](#editing-a-zip) |
| `F12` | Open [Background operations](#background-operations) |
| `⌘⇧D` / `⌘⇧Y` | Compare folders / open a one-way sync plan locally or over SFTP |
| `⌘⇧S` | Manage saved SFTP connections |
| `⌘R` in a disconnected SFTP pane | Review settings and reconnect |
| `⌘I` / `⌘Enter` in SFTP | Review / apply permissions for one item |
| `F4` / `⌘S` in SFTP | Open a remote file / save it back |
| `F8` / `⌘Z` in SFTP | Move to server trash / restore the last group |

| Tools | Action |
| --- | --- |
| `⌘,` | Open appearance, language and keyboard settings |
| `⌘K` / `⌘⇧P` / `F9` | Open the command palette |
| `⌘G` | Open local Git for the current selection |
| `⌘⇧A` | Open Agents and its task queue |
| `⌘⇧U` | Manage custom commands and the saved macro |
| `Ctrl Shift R` / `Ctrl Shift P` | Start or stop recording / play a panel macro |
| `Ctrl O` / `Ctrl C` | Focus the command line / stop a one-off command |
| `⌥Enter` | Run the command line in a new terminal session |
| `⌘⇧T` / `Ctrl` + backtick | Show or hide the terminal, including [SSH](#ssh-terminals) from an SFTP pane |
| `Esc` | Dismiss the palette or return to the file list |
| `⌘Q` / `F10` | Quit Rove |
