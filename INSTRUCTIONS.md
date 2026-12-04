# Docket quick guide

Docket is a fixed four-pane terminal cockpit for the working moment: scan unread and recent email, glance at calendars and feeds, and capture next steps. It is for quick catch-up, not long-term email management. People and coding agents share the same notes; Herdr opens and closes the dashboard with a shortcut.

## Connect sources

Start docket and press `s` for settings. `Tab` switches settings pages; arrows select fields; `Enter` edits; `a` adds a source/account; `x` removes one; `Ctrl+S` saves. Credentials belong in docket’s private `credentials/` directory. Use provider app passwords, never primary passwords.

- **Email:** Gmail uses IMAP at `imap.gmail.com:993` with TLS and a Google app password. Other IMAP providers need their server, username, and app password.
- **Google Calendar:** add the calendar’s private **Secret address in iCal format** as an ICS source. It is read-only. Keep the URL private. [Google instructions](https://support.google.com/calendar/answer/37648).
- **CalDAV:** use the server URL, account name, and an app password. Local `calendar.ics` is available by default.
- **Feeds:** add RSS or Atom URLs in Feeds settings and assign each source to a topic. Sources in a topic are combined into one stream; a second row lets you narrow to one source. Use `t` to cycle topics and ←/→ to cycle sources. Settings → Feeds has a topic picker; all topics start selected. Plugin updates leave feed settings untouched. Choose **Reset starter feeds** in Settings → Feeds to restore the bundled list. For agent setup, `docket setup feed add NAME URL --topic AI` groups a source under AI; without `--topic` it goes under Other.

## Set up with an agent

Use this prompt:

> Read https://github.com/nicococo/docket/blob/main/INSTRUCTIONS.md. Help me set up Gmail and Google Calendar in docket. Find and verify the installed docket CLI first. Check existing sources and preserve them. Ask for needed details one at a time. Never ask me to share passwords or private calendar URLs in chat; have me enter each secret in a hidden local prompt. Configure one account at a time, then help me verify that email and calendar data load.

Agent procedure:

1. Find the CLI. Herdr’s managed plugin keeps the executable under its plugin root rather than on `PATH`; resolve it from Herdr’s registry if no standalone binary is installed:

   ```sh
   docket=$(command -v docket || true)
   if [ -z "$docket" ]; then
   plugin_root=$(python3 -c 'import json,os,pathlib; p=pathlib.Path(os.environ.get("XDG_CONFIG_HOME",pathlib.Path.home()/".config"))/"herdr/plugins.json"; d=json.loads(p.read_text()); print(next(x["plugin_root"] for x in d if x["plugin_id"]=="nicococo.docket" and x["enabled"]))')
   docket="$plugin_root/target/release/docket"
   fi
   "$docket" setup --help
   ```

   Use `"$docket"` for subsequent commands. Do not build a second copy if the installed binary exists.
2. Ask for an account label and email address. Use the same label for that account’s calendar, unless the user prefers otherwise. Check configured names without displaying credentials.
3. For Gmail, confirm 2-Step Verification and direct the user to create an app password at <https://myaccount.google.com/apppasswords>. In the user’s terminal, use:

   ```sh
   python3 -c 'import getpass,sys; sys.stdout.write(getpass.getpass("Google app password: ").replace(" ", ""))' | "$docket" setup email add personal --host imap.gmail.com --username you@gmail.com
   ```

4. Have the user copy **Secret address in iCal format** from Google Calendar settings. Enter it locally, hidden:

   ```sh
   python3 -c 'import getpass,sys; sys.stdout.write(getpass.getpass("Secret ICS URL: ").strip())' | "$docket" setup calendar add personal --kind ics
   ```

   Replace `personal` and `you@gmail.com` with the confirmed values. Never put secrets in chat, command arguments, environment variables, scripts, or shell history.
5. Check the `Added …` responses, then open docket and verify both sources load. If setup fails, request only the redacted error. Do not claim a connection works from a successful config write alone.

For other sources, use `docket setup feed add|remove`, `docket setup email add|remove`, and `docket setup calendar add|remove`. Use `--help` for exact options. Email and CalDAV app passwords and ICS URLs are read from stdin. See the relevant provider’s own help page for server details.

## Install the agent skill

For compatible coding agents, install Docket's reusable instructions once per machine:

```sh
npx skills add nicococo/docket --skill docket -g
```

The skill helps agents find the installed CLI and use Docket's setup, notes, memory, and read-only data commands. It does not install the Herdr plugin or grant access to accounts. The installer supports only some harnesses; for others, copy [`skills/docket/SKILL.md`](skills/docket/SKILL.md) into the agent's project or user instructions. This guide remains the source for provider setup steps.

## Notes and agent memory

Notes are plain Markdown under the notes folder configured in Settings (`~/.config/docket/notes/` by default). They work in Obsidian. Docket interprets `>` in a note’s first line as a path, and renders board notes from Markdown headings and task lists. Point `notes_dir` at a folder in a private GitHub repository or Obsidian vault to sync it with Git; Git handles syncing and conflicts, not docket. Avoid editing the same note on two machines at once. Keep credentials out of notes.

In Notes list focus, press `Space` to collapse or expand the selected subtree. `▾` marks an expanded parent, `▸` a collapsed parent, and `·` a leaf note. `j`/`k` move through visible rows; `h`/`l` move to a parent or child and collapse or expand groups; `e` focuses the content pane for the selected row.

Selecting a group that has no note of its own shows the content of every note below it, including collapsed branches, in tree order. Each note starts with its full path as a heading, and a divider separates notes. This combined view is read-only. Press `e` in the list to move focus into it (`h`/`l`/`Enter` still walk the tree), scroll it with `j`/`k`, press `h` to return to the list, copy it with `y`, and select a note to edit or delete it. On a board, `e`/`Enter` on a card linking `[[Work]]` opens the same combined view when no note is titled exactly `Work`; an exact title match still opens that one note.

For a one-time move between computers already connected in Herdr, choose **Copy setup** in Docket Settings → Herdr, or run `docket transfer send <machine-label>`. Docket copies its config, private credential files, calendar file, and Markdown notes over SSH. If destination data exists, Settings asks before replacing it; the CLI flag `--overwrite` confirms explicitly. The copy is one-way. Review the destination config if you use custom file paths.

Agents can use `docket agent notes list|read|add` for shared notes. Use scoped memory for agent knowledge:

```sh
docket agent memory id --role implementer --agent omp
printf 'Release workflow\n\nUse the locked release build.\n' | docket agent memory add --role implementer --agent omp
docket agent memory list --role implementer --agent omp
docket agent memory read 'Agents-docket-implementer-omp-Release workflow'
```

The identity is project/role/agent. Project defaults to the current Git root (or current directory outside Git); `DOCKET_PROJECT`, `DOCKET_AGENT_ROLE`, and `DOCKET_AGENT_ID` or `--project`, `--role`, `--agent` select stable scopes. Role and agent default to `general/shared`, so use explicit stable labels when separating agents. `id` prints the identity and path. `add` and `edit <id>` read Markdown from stdin; `delete <id>` removes only a note in the selected scope. IDs come from `list` output.

Memory titles are stored as `Agents>project>role>agent>title`, using docket’s path grouping. That keeps agent notes apart from human notes and from other projects, roles, and agents while remaining ordinary `.md` files. Docket lists and filters the Markdown files directly; no separate database is needed. Before work, read relevant memories; save durable decisions, constraints, discoveries, and handoff state when useful; edit or delete stale notes. Keep secrets and transient speculation out of memory.

### Dispatch a board task

In Notes VIEW mode, focus the board content and select a task with `h/j/k/l`. Press `a`, then `y` to dispatch it; any other key cancels. Set **Notes agent** in Settings (or `[notes] agent = "claude"` in `config.toml`); the default is `codex`. Use `codex` or `claude`, installed and authenticated on your machine.

Docket must be running inside Herdr with a POSIX-compatible shell. Dispatch creates a managed worker tab in the current workspace, keeps your current tab focused, and gives the worker a private temporary directory. This is a docket-managed workspace worker; Herdr does not expose a native harness-subagent API. The worker receives the selected task, board and column names, and linked Markdown notes from the current notes folder. Links are followed recursively, with cycles deduplicated; aliases (`[[Name|label]]`), headings (`[[Name#section]]`), and `.md` suffixes are supported. Missing notes are identified in the prompt. Dispatches above 48 KiB are refused.

Workers run once and exit: Codex uses `exec` with the workspace-write sandbox and approval requests denied; Claude uses print mode with edits accepted and permission prompts disabled. Routine edits in the private directory require no interaction. Actions requiring further permission are denied; the worker should explain limitations in its result. These settings do not disable all permission checks. Other agent kinds are refused before creating a tab.

Docket saves the final Markdown response as a new `Agent result …` note in the same notes folder, refreshes the Notes list, and opens the result if you are still viewing the dispatched board. If you have switched notes or started editing, your current view is preserved. Docket removes the successful worker's temporary directory, and closes its tab. Failed workers also produce a result note and close their tab, retaining their files and diagnostics at the path recorded in the note. Workers have a one-hour time limit and results are capped at 1 MiB. They continue independently if the dashboard is closed. Source notes and board status are unchanged. If launch or result saving fails, inspect the reported worker tab and files before retrying.