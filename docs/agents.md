# Agents and workflows

[Rove](../README.md) · [File manager guide](guide.md) · [Keyboard reference](#keyboard-reference)

The optional Agents panel runs Codex or Claude Code against a copy of selected local files. You can compare the result with your originals, accept individual hunks or leave the result in the copy.

Install the CLI for each provider you intend to use and sign in through that CLI. **Running an agent can share file contents and instructions with a provider and use your account quota.** Check the file list and every provider in the workflow before sending. See [Data and permissions](#data-and-permissions) for storage, limits and exclusions.

## Start a task

1. Mark files or folders in a local pane. Without marks, Rove uses the item under the cursor. Put the cursor on `..` to use the current folder.
2. Open **Agents** with `⌘⇧A`. Press `⌘N` for a new task. Check the context paths in the draft. To change them, return to the files, change your selection, reopen Agents and press `⌘N`.
3. Choose Codex or Claude. **View → New Claude task** and the command palette (`⌘K`) can open a Claude draft directly.
4. Type a request or use **Review**, **Explain** or **Add tests** to insert an editable prompt. The **Review** starter asks for a review in the prompt. For enforced read-only access choose the **Review only** workflow.
5. Press `⌘Enter` or click **Run** to prepare a local working copy. If the queue is paused or full of active jobs, the control may say **Queue**.

6. Check the included and skipped paths before approving the first run. **Original ↔ Copy** lets you inspect the complete working copy. A change to the prepared copy can prevent launch. Check the selection again if this happens.

For a first task, select a single source file and try **Explain**. Review the paths, edit the request and send it when ready. An ordinary follow-up uses the selected task's working copy and conversation.

The left column shows tasks, status, elapsed time and changed file counts. The right side shows context, activity, steps, questions, permission requests and changes as they become available. Click the diagonal arrows near the close button to switch between full and compact views. **Hiding Agents leaves tasks running.** Use **Stop** or `Ctrl C` outside a text field to interrupt the selected task.

## Manage the queue

The number next to **Agents** counts active and queued tasks. An exclamation mark with a number indicates tasks waiting for input or approval. Open a waiting task to inspect its request. For an eligible permission request, choose **Allow once** or **Deny**. For a question, enter your answer and press `⌘Enter`.

Two tasks can run at once by default. Click a number from 1 to 4 or use `⌘1`–`⌘4` to change concurrency for the current session. Reducing the limit lets running tasks finish. Up to 16 tasks can wait for a slot. `⌘↑` moves a queued task to the front.

`⌘⇧P` pauses or resumes new starts. Rove still prepares working copies one at a time while paused. Active tasks continue, including questions and permission requests. Pausing an individual workflow works separately.

## Choose a workflow

In a new draft, choose **Workflow** or press `⌘⌥F`. Browse with the arrows and press `Enter`. Choosing a workflow updates the draft without starting a request.

| Choice | What happens |
| --- | --- |
| **Single agent** | The default. One provider works on the task. |
| **Auto-review** | After a successful task with edits or a reply, the other provider gets one separate review task with its own log. |
| **Implement & review** | The selected agent implements the request and the other agent reviews the result within one task. |
| **Plan to tests** | The other agent plans, the selected agent implements, the other agent reviews, the selected agent revises, then Rove asks you to confirm a local test. |
| **Review only** | The selected agent gets a single read-only review step. |

A multi-step workflow occupies one row in the task list. **Steps** shows progress, time and token use. Each model call starts a separate session. The steps share a working copy. A call receives the original request, its step instruction, diff excerpts and up to three recent successful agent replies. Planning and review steps have read-only access. Rove never commits the result automatically.

### Customize a workflow

Press `⌘E` in the workflow list. Give the template a name and choose the roles, providers and instructions. Start with an agent. You can define up to eight steps and save up to 12 custom templates. The first adjacent **Review** and **Fix** pair can run for one to three rounds.

| Editor keys | Action |
| --- | --- |
| `↑` / `↓` | Select a step |
| `Tab` / `Shift Tab` | Move between fields |
| `⌘⇧N` / `⌘⌫` | Add / remove a step |
| `⌘⌥↑` / `⌘⌥↓` | Move a step up / down |
| `Ctrl Tab` / `⌘⌥P` | Change role / switch provider |
| `⌘L` | Edit the step instruction |
| `⌘1`–`⌘3` | Set review and fix rounds |
| `⌘S` | Save and select the template |
| `Esc` | Go back |

Template names can be up to 128 bytes. Each step instruction and the local command can use up to 4,096 bytes. Commands and instructions are stored locally. Keep keys, passwords and other secrets out of them.

### Pause, revise or skip a step

- Press `Space` in **Steps** to pause after the current step. Press it again to resume. `Enter` opens step details.
- While paused, use `⌘⌥I` to replace the next agent step's instruction. Confirm the new instruction with `⌘Enter`, then resume separately.
- If a step fails, inspect the details and retry or skip it. `⌘⌥→` skips a waiting step outside a text field.
- Token limits are checked **between calls** using CLI reports. A single call can exceed the limit. Set a limit up to 100 million tokens or use zero for unlimited. On reaching the limit, raise it, skip the next step or stop.

### Run a local test

Rove waits for your confirmation each time, including when a template already contains a command. Press `⌘L` to focus the field. Read or enter the command and press `⌘Enter` in that field to run it. You can skip the test.

Linux keeps this step disabled until a verified sandbox is available. You can skip the step. On macOS, the check runs through zsh in a disposable copy of the proposed result under macOS `sandbox-exec`. Network access is disabled and the timeout is five minutes. Tools that depend on your home directory or online downloads may fail. Output stays in the local log and is excluded from subsequent agent prompts. Rove discards edits made by the test.

## Review with another agent

**Auto-review** is off by default. Enable it in the draft to queue a review automatically. For a manual review, select a completed task, click **Review**, check the recipient and confirm with **Send**.

A separate review is an additional request that can consume the second provider's quota. The reviewer receives its own copy of the result, diff excerpts and the last agent reply. It cannot apply changes, trigger another automatic review or continue the first provider's session.

**Hand off** opens a draft for the other provider. **Revise** on a review sends the result and comments back to the author through a new draft. Review the context and add your instructions. Sending requires **Run** or `⌘Enter`.

Rove checks that the snapshot still matches the reviewed changes. The handoff can include up to 12 KiB of the last reply and diff excerpts for up to 32 paths within the total prompt budget. Copies derive from the original selection. If you accept the revised result, changes go to the original source folder.

## Review and apply changes

Rove records a baseline and makes a working copy for each new task. When an agent finishes, its process stops. Rove computes changes from the files independently of the provider's activity log. **Original ↔ Copy** opens the source on the left and the working copy on the right. Use **Refresh diff** after editing the copy by hand.

When reopening a result from history, select the files and hunks to apply again. This avoids applying changes that you excluded in an earlier review.

1. Open **Files**. Choose a file with the arrows, toggle its mark with `Space` and open the diff with `Enter`.
2. When **Hunk** appears in **Diff**, use `←` and `→` to select a hunk and `Space` to include or exclude it.
3. Check all marked files. **Apply selection** or `⌘⇧Enter` applies the selected hunks **and all other marked files**. The shortcut works outside a text field in Files or Diff.

Unmarked edits remain in the copy. You can select them later. Partial selection works for modified UTF-8 files up to 128 KiB with unchanged permissions and 2–256 hunks. Added, deleted and binary files, single hunks and large or complex diffs use whole-file selection. A rename appears as a deletion and an addition.

If more than one open result targets the same source path, the panel shows an overlap count. Click the task next to `!` in the file list to compare its result. Apply results one at a time. Rove rechecks both the source and working copy before applying. If a file changed since review, including through another task, the stale application stops.

**Recovery.** Previous data and a journal go in a hidden `.rove-ai-recovery-*` folder under the source folder. The task log shows its path. Press `⌘⇧.` in the file panes to reveal hidden folders. Agent edits are outside the file manager's `⌘Z` history.

## Data and permissions

### What is shared

The context paths identify the files and folders available to the task. Providers can receive instructions, file contents and model output. In a workflow or handoff, this can include output from another provider. Review the paths and the recipient list before sending. Treat files and responses from others as untrusted.

Rove snapshots ordinary local folders and Git projects. It creates no branches or Git worktrees. It checks both the selected root and its resolved path for private locations. It also blocks version control metadata as the root of a task. It skips common credential locations, `.env` files, `.git`, build caches, Rove recovery directories (including SFTP and rename staging) and the agent's temporary directory. These exclusions depend on names. **Review the selection for secrets in other files.** Symlinks are copied as links.

| Limit | Value |
| --- | --- |
| Snapshot | 20,000 entries, 512 MiB total, 64 MiB per file |
| Standard prompt | 64 KiB |
| Multi-step workflow request | 23 KiB, reserving room for step context |
| Activity preview | Up to 512 KiB and 4,000 rows |
| Diff display | Up to 256 KiB and 6,000 rows, with smaller per-file previews |

### CLI behavior

Each new task uses a separate process and files. The provider CLI handles authentication. The following restrictions apply to **Agents**. Starting a CLI directly from **View** or the [terminal](guide.md#command-line-and-terminal) uses that CLI's own interactive settings in the active directory.

**Codex** uses `app-server`. Its task policy restricts command network access and filesystem access beyond the working copy. Rove rejects requests to extend write access outside the task folder and reports unsupported protocol features. It does not automatically grant broader permissions.

Some commands denied by the Codex sandbox may lack structured start and completion events. A command entry can be missing even when the diagnostic is visible in the log. See [Codex issue #60470](https://github.com/openai/codex/issues/60470). Rove's file comparison runs independently of these events.

**Claude Code** uses `claude -p` with `stream-json` output, `--restricted`, `--safe-mode`, `--strict-mcp-config` and an explicit tool list. Editing tasks allow reading, searching and editing files. Read-only steps allow reading and searching. Bash, external MCP tools and hooks are disabled. The CLI must support these options. If it rejects them, Rove reports the error and keeps the restrictions in place. See the [Claude Code CLI reference](https://code.claude.com/docs/en/cli-reference) and [programmatic usage guide](https://code.claude.com/docs/en/headless).

### Local history

Rove stores task history, messages, snapshots and working copies in `~/Library/Application Support/Rove/tasks`. Set `ROVE_TASKS_DIR` to choose another location, for example when testing. The session file separately stores workflow templates, including their instructions and commands. See [session storage](guide.md#settings-and-saved-layouts).

On restart, saved unfinished tasks appear stopped. Rove sends no automatic requests to resume them. You can reopen saved results, inspect their files and continue eligible tasks. Drafts and jobs without a prepared copy exist only in memory. The recent history list is limited to 30 saved records. Older copies can still occupy disk space. Cleanup is manual.

## Keyboard reference

These shortcuts apply inside Agents. Text fields keep normal editing keys. `⌘` is Command, `⌥` is Option, `⇧` is Shift and `⌫` is Backspace. See also [workflow editor shortcuts](#customize-a-workflow).

| Shortcut | Action |
| --- | --- |
| `⌘N` | Start a new draft using the current file selection |
| `⌘⌥P` | Switch the draft provider |
| `⌘⌥F` | Open the workflow picker in a draft or show a workflow's steps |
| `⌘L` | Focus a prompt, answer or step input |
| `⌘Enter` | Submit a prompt or answer, or confirm the focused step field |
| `Tab` / `Shift Tab` | Move focus forward / back |
| `Ctrl Tab` / `Ctrl Shift Tab` | Next / previous task section |
| `⌘[` / `⌘]` | Previous / next task |
| `⌘1`–`⌘4` | Set concurrent task limit |
| `⌘⇧P` | Pause or resume the queue |
| `⌘↑` | Move the selected queued task to the front |
| `Ctrl C` | Stop the selected task outside a text field |
| `⌘⌥R` | Toggle auto-review in a draft or request and confirm a review of a completed task |
| `⌘⌥J` | Hand off a result or return review feedback to the author |
| `⌘⌥B` | Open the parent task |
| `↑` / `↓` in Files | Select a file |
| `Enter` in Files | Open the selected file's diff |
| `←` / `→` in Diff | Choose a hunk |
| `Space` in Files or Diff | Include or exclude the file or hunk |
| `⌘⇧Enter` in Files or Diff | Apply all marked changes outside a text field |
| `Space` in Steps | Pause after the current step or resume |
| `Enter` in Steps | Open or close details |
| `⌘⌥I` | Edit the next agent instruction while paused |
| `⌘⌥Enter` in Steps | Pause, resume or retry outside a text field |
| `⌘⌥→` in Steps | Skip a waiting step outside a text field |
| `Esc` / `⌘W` | Back out of details or hide the panel without stopping tasks |
