# Porting notes: Python Freehand → Rust

This crate is a port of the Python [Freehand](https://github.com/microsoft/FreeHand). This file records which
Python version it follows, how the files map, what is ported, and what is not.

## The upstream reference

| What | Value |
| --- | --- |
| Python repository | `https://github.com/microsoft/FreeHand`, git remote `upstream` |
| Local branch with the Python code | **`Upstream`** (tracks `upstream/main`) |
| Ported from commit | `4bfb4f83f31cbc080b4df2388724be999de60efa` (2027-01-01, version 0.2.2) |

The `main` branch holds only the Rust code. The `Upstream` branch holds only the Python code. Use `Upstream` to
read the original and to see what changed upstream since this port.

To find the upstream changes that are not ported yet:

1. `git fetch upstream && git branch -f Upstream upstream/main`
2. `git log --oneline 4bfb4f8..Upstream -- src/freehand/runtime src/freehand/session.py src/freehand/cli.py src/freehand/ui.py src/freehand/connections.py src/freehand/prompt.md`
3. `git diff 4bfb4f8 Upstream -- src/freehand/runtime`
4. Port the changes, with tests (see [AGENTS.md](AGENTS.md)).
5. Put the new commit in the table above, in the same change.

To read a Python file without a checkout: `git show Upstream:src/freehand/runtime/agent.py`.

## Compatibility

Both programs use the same files. A session that one program writes, the other can list, resume, export and
trace. Both read the same sign-in and settings in `$FREEHAND_HOME` (default `~/.freehand`).

The JSON files are byte-identical to Python's `json.dumps`. [src/pyjson.rs](src/pyjson.rs) does this:

| File | Python call | Rust function |
| --- | --- | --- |
| `transcript.json`, `.state/meta.json`, `messages.json`, `config.json` in `$FREEHAND_HOME` | `json.dumps(v, indent=1, ensure_ascii=False)` | `pyjson::write_json` |
| `session.json`, a session's `config.json`, `auth.json` | `json.dumps(v, indent=1)` | `pyjson::write_json_ascii` |
| `log/journal.jsonl` lines | `json.dumps(v, ensure_ascii=False)` | `pyjson` unicode style |

This matters for three reasons:

1. `meta.json` keeps the SHA-256 of `transcript.json`. The runtime uses it to see that the model edited the file.
2. `$FREEHAND_HOME/trace/<session>/requests.jsonl` keeps a hash of each request. `freehand trace --verify` rebuilds
   each request and compares.
3. A person can switch between the Python and the Rust program on one session.

What was checked by hand against the Python code on the `Upstream` branch (2026-12-07):

| Check | Result |
| --- | --- |
| Python `json.dumps` again on the files of a Rust session | same bytes for `transcript.json`, `meta.json`, `session.json`, `config.json` |
| `transcript_sha` in a Rust `meta.json` | equals the SHA-256 of `transcript.json` |
| Python `session.info`, `all_sessions`, `Agent.start` on a Rust session | title, turn count and items read correctly |
| `freehand sessions export` (Rust) and `session.export_markdown` (Python) | identical Markdown |
| `freehand trace --verify`, Python and Rust, on a Rust session | 2 of 2 requests rebuild exactly as sent |
| `tool_specs("root")`, interactive and headless, and `DEFAULT_CONFIG` | equal to Python (run `cargo run -q --example dump_specs`, see AGENTS.md) |

## File map

| Python (`Upstream` branch) | Rust (`main` branch) |
| --- | --- |
| `src/freehand/runtime/agent.py` | [src/runtime/agent.rs](src/runtime/agent.rs) (loop, retries, notes, transcript edits); [src/runtime/images.rs](src/runtime/images.rs); [src/runtime/pricing.rs](src/runtime/pricing.rs) |
| `src/freehand/runtime/providers.py` | [src/runtime/providers/](src/runtime/providers): `mod.rs` (trait, shared code), `responses.rs`, `chat.rs`, `anthropic.rs`, `convert.rs` (transcript conversion between APIs) |
| `src/freehand/runtime/compaction.py` | [src/runtime/compaction.rs](src/runtime/compaction.rs) |
| `src/freehand/runtime/auth.py` | [src/runtime/auth.rs](src/runtime/auth.rs) (ChatGPT sign-in, `auth.json`) |
| `src/freehand/runtime/calltrace.py` | [src/runtime/calltrace.rs](src/runtime/calltrace.rs) |
| `src/freehand/runtime/imagefiles.py` | [src/runtime/imagefiles.rs](src/runtime/imagefiles.rs) (local images kept in the session as `image-blobs/`) |
| `src/freehand/runtime/progress.py` | [src/runtime/progress.rs](src/runtime/progress.rs) |
| `src/freehand/runtime/shellenv.py` | [src/runtime/shellenv.rs](src/runtime/shellenv.rs) |
| `src/freehand/runtime/tcp.py` | [src/runtime/tcp.rs](src/runtime/tcp.rs) (which address of a name to connect to) |
| `src/freehand/runtime/osutil.py` | its POSIX side only, where it was before: `util::FileLock`, `util::which`, the process group in `agent.rs` |
| `urllib` calls in the runtime | [src/runtime/http.rs](src/runtime/http.rs) (`ureq`, cancellable streams) |
| `json.dumps` | [src/pyjson.rs](src/pyjson.rs) |
| small helpers (atomic writes, locks, time) | [src/util.rs](src/util.rs) |
| `src/freehand/session.py`, `connections.py` | [src/session.rs](src/session.rs) |
| `src/freehand/questions.py` | [src/questions.rs](src/questions.rs); the cards over the message box are in [src/gui/questions.rs](src/gui/questions.rs) |
| `src/freehand/cli.py` | [src/cli.rs](src/cli.rs) |
| `src/freehand/ui.py` (`Renderer`, `JsonEvents`, `run_headless`, the REPL) | [src/render.rs](src/render.rs), [src/repl.rs](src/repl.rs), `run_headless` in [src/cli.rs](src/cli.rs) |
| `src/freehand/tui.py` (the input between two rules, the footer, the `/` command menu, the `?` shortcuts, Ctrl-C twice to quit, the model picker) | [src/tui.rs](src/tui.rs), a smaller part of it; the input is pinned to the bottom of the terminal |
| `src/freehand/brand.py` (the logo's f in braille, the name and the slogan in the welcome) | [src/tui.rs](src/tui.rs) (`banner_rows`), in the dark palette's colours only |
| `src/freehand/prompt.md` | [src/prompt.md](src/prompt.md) (the same text) |
| `src/freehand/web/app.js`, `app.css` (the look, the sidebar, the conversation, the composer), `server.py` (project list, pin, archive) | [src/gui/](src/gui): `mod.rs` (window, sidebar, dialogs, settings), `view.rs` (conversation, composer, model menu), `md.rs` (Markdown), `theme.rs`, `icons.rs`, `store.rs` (project list), `models.rs` (model names and icons), `jobs.rs` (`login`/`models` in a child process); [src/chat.rs](src/chat.rs) (one conversation on a thread) |
| `src/freehand/modelicons.py`, `model-icons.json`, `web/assets/logo-*.svg`, `welcome-tagline.svg` | `icon_for` in [src/gui/models.rs](src/gui/models.rs); [assets/](assets) (copied) |
| `src/freehand/safepath.py` (removal that never follows a link) | `std::fs::remove_dir_all` in `freehand sessions rm` ([src/cli.rs](src/cli.rs)) already removes a link itself and follows none inside the tree; `session::locked` ([src/session.rs](src/session.rs)) refuses a session folder that is itself a link; the rest of `safepath` serves undo, `gc` and the workbench, which are not ported |
| `tests/fakes.py`, `tests/fake_providers.py` | [tests/common/mod.rs](tests/common/mod.rs) (fake HTTP server) |

## What is ported

| Area | Status |
| --- | --- |
| The agent loop: one `bash` tool, status line, harness notes, `transcript.json` edits (a rejected one is undone, and what was added after it stays), each call and each result saved as it comes, repair of unanswered calls, cancel | ported |
| Providers: OpenAI Responses, Chat Completions (OpenRouter, DeepSeek, Kimi, Qwen, GLM, …), Anthropic Messages | ported, HTTP + SSE |
| A gateway (setting `gateway`): the model's name or a rule in `gateway.model_providers` picks the API, for a new session and for a change of model; a session keeps the gateway it was started with. Wrong rules stop a new session with a message | ported |
| Retries, error messages (also for a reply that is not in its protocol's format), usage-limit handling, context-full handling, compaction (opt-in, and the last-resort fallback at the edge of the window), another try of a summary that failed (`/retry-compact`, a button in `freehand app`) | ported |
| Local images in the transcript (a path or a `file:` URL): copied once to the session's `image-blobs/`, the same bytes in every later request | ported |
| Anthropic prompt-cache refreshes while a command runs (`cache_keepalive_s`, `cache_keepalive_max`) | ported |
| Call trace (`$FREEHAND_HOME/trace/<session>/`) and `freehand trace` with `--request` and `--verify` | ported |
| ChatGPT sign-in, API keys (`login`, `logout`, `status`), `models`, `skills` | ported |
| Sessions: create, list, resume, continue, fork, rename, delete, Markdown export | ported |
| Headless mode `-p`, with `--json` events (schema 1), a result with an `error_code` for a run that cannot start, and `--fork` to go on in a copy | ported |
| Persistent reasoning (`--effort persistent`: GPT-6.3 Astra with an OpenAI API key, on OpenAI's own address) | ported |
| Interactive mode: an input box with a footer (model, context, cost), `?` for shortcuts, a model picker (`/model`, Alt-P) with the standard prices of the models and the commands `/new /resume /fork /retry-compact /rename /status /usage /model /effort /thinking /context /export /skills /help /quit` and `!command` | ported, simpler than Python |
| Context block of the first message (environment, `AGENTS.md` or the first of the `instruction_fallbacks` files, `CLAUDE.md` by default, skills), project trust | ported |
| Skills from `~/.agents/skills` (default profile only), `$FREEHAND_HOME/skills`, and the folders of a trusted project | ported |
| Rewinds in a session's journal | respected by the Markdown export and by `freehand app`; making a rewind (and with it `Agent.cut_items`) is not ported, nor is saving the context before each message for one (`rewinds.py`): a rewind in Python takes it from the request that carried the message. A fork made here does not copy the saved contexts |
| Preferences for all conversations: progress updates and the model's questions (settings `progress_updates`, `request_user_input`), read before each interactive turn | ported; the switches are in the settings of `freehand app` |
| Questions from the model (`request_user_input`), with and without waiting for the answer | ported in `freehand app`: the model can wait later for a question it has asked (`request_id`) or add new ones (`append`); a question that nobody has begun to answer expires with the reply |
| Going on from a model request that failed ("Try again"), also after a restart, without another message | `Agent::resume`; the button is in `freehand app`. After a failed summary ("Retry compaction and continue") also `/retry-compact` in the terminal |
| Container mode (hidden `freehand run`, `$FREEHAND_SESSION`) | ported |
| Desktop interface (`freehand web` / the desktop app) | `freehand app`, a native egui window with the same look: sidebar of projects (rename a project; pin, rename, archive, delete, fork a conversation), conversation with Markdown and the model's steps, composer with model and effort menu, settings (theme, thinking, progress updates, proactive questions, sign-in). Settings keys `web_theme`, `show_thinking`, `web_projects`, `web_sidebar_limits` are shared with Python |

## What is not ported

| Python feature | Python file | Note |
| --- | --- | --- |
| Questions from the model in the terminal (a card that takes clicks, F2 or the key in the setting `keys`), and the answers shown there as an exchange | `tui.py`, `ui.py` | the terminal takes no input while the model works, so there, as in a headless run, the model does not get the tool `request_user_input` |
| "Send now": stopping the current step to send the waiting messages at once | `control.py`, `ui.py`, `tui.py`, `web/app.js` | Stop, and send the message again |
| `/btw`: a side question to the model, answered beside the conversation without tools | `btw.py`, `control.py`, `ui.py`, `tui.py`, `web/app.js` | |
| A queued message that waits for a turn of its own, with its own model and effort, and the list of queued messages over the message box that shows the next one and folds the rest | `control.py`, `server.py`, `web/app.js` | in `freehand app` a message sent while the model works goes to the model at its next step; the waiting ones stand at the end of the conversation |
| Taking back a message or an answer that the model has not read yet (an answer opens its question again) | `control.py`, `questions.py` (`reopen`), `web/app.js`, `ui.py` | a queued message stays queued; those a failed or stopped turn never took go back to the message box |
| Additional folders for the `@` file completion (`/add-dir`, `/remove-dir`, setting `additional_directories`) | `session.py`, `inputs.py`, `ui.py`, `server.py` | there is no `@` completion; the setting is kept in `config.json`, and so is `additional_directory_file_access`, which lets the previews open files of such a folder |
| The rest of the full-screen TUI: the activity line while the model works, the context bar and its animation, the `@` file menu, Esc to stop, search, rewind, copying a mouse selection, opening a link with a click, the colours of a true-colour terminal | `tui.py`, `meter.py`, `inputs.py`, `style.py`, `terminal_theme.py` | `src/tui.rs` draws only the input and its footer, and only between turns |
| `@file` completion, image paths in a typed message and an image pasted from the clipboard, and the resizing of a large attached image to fit `image_max_bytes` | `inputs.py`, `attachments.py` | images still work when the model adds them to its transcript; the `image_max_bytes` setting, per connection and per model, is ported |
| A preview of a Markdown block in a reply, opening a link to a local file (also one relative to the session's folder) and its menu (show in the folder, copy its path) and the button that copies the address of a web link | `web/md.js`, `web/app.js`, `server.py` | `freehand app` shows the block as source |
| The JSON schema of `config.json` and the button that opens the file | `docs/config.schema.json`, `server.py` | a `$schema` key in the file is kept |
| Math (TeX between `$…$` and `$$…$$`) in Markdown | `web/md.js`, `web/app.css` | `freehand app` shows the formula's source as text |
| Browser interface, workbench, terminals, and in `freehand app`: Activity, attachments, the drawer (diffs, context), full-text search, the display note for images | `server.py`, `session_search.py`, `control.py`, `web/`, `daemon.py`, `workbench*.py`, `terminals.py`, `gitflow.py`, `desktop/` | the window does not show images, so a window session gets no `DISPLAY_NOTE` |
| Opening a long conversation with its recent turns only, and "Load earlier messages" for the rest | `control.py` (`HistoryIndex`), `export.py`, `server.py`, `web/app.js`, `web/timeline.js` | `freehand app` reads the journal itself and shows every turn at once: a conversation of 300 turns and 3000 commands opened in about 0.1 s (release build, 2026-12-18) |
| A model of another saved connection: the connection menu, the search across connections, favorites and the source beside each model in the model menu of `freehand app`; the lists per connection of `/model` in the terminal; moving a running conversation to another connection. Also a choice made while the model works (shown as "High → Low (next turn)") | `connections.py` (`session_route`, `move_session`), `web/app.js`, `server.py`, `control.py`, `ui.py`, `tui.py` | the menu opens only between turns; both lists hold the models of the conversation's own connection; as in Python, a click on a model keeps the menu open for the effort |
| "Mark as unread" in a conversation's menu, and the running and unread counts on Activity | `web/app.js`, `web/index.html` | `freehand app` marks a conversation that finished out of sight with a dot |
| `freehand web`, `acp`, `mcp` (with its browser sign-in, `mcp login`), `stats`, `doctor`, `gc`, `update`, `check` | `cli.py`, `acp*.py`, `mcp.py`, `mcp_oauth.py`, `stats.py` | |
| The daily check for a newer release and its notice in the terminal (setting `update_check`, `FREEHAND_NO_UPDATE_CHECK`), automatic updates (setting `auto_update`), `freehand update --rollback`, and the desktop app's own checks, button and restart for an update | `updates.py`, `managed.py`, `pip_updates.py`, `tool_updates.py`, `ui.py`, `desktop/` | they are for the Python package; the port is updated with Homebrew |
| Snapshots and `/undo`, their size limits and expiry | `snapshots.py` | a headless turn is recorded in `messages.json` with `"commit": null`; deleting a session still respects the `checkpoint.lock` of a Python Freehand that is saving one |
| Native Windows (Git Bash, job objects, a console of its own, the desktop build) | `runtime/osutil.py`, `winpty.py`, `gitpaths.py`, `install.ps1`, `desktop/` | the port needs a Unix system |
| Lifecycle hooks | `hooks.py` | |
| The personal status line above the footer (setting `status_line` or `footer_command` in `config.json`) | `hooks.py`, `ui.py`, `tui.py` | the boolean `status_line` of a session's own `config.json` is ported |
| User slash commands (Markdown files), skills by name with `/`, also in the middle of a message | `usercommands.py`, `tui.py` | `/skills` lists the skills |
| Automatic session titles, next-message suggestions | `ui.py`, `suggestions.py`, `promptcache.py` | the title is the first message; `/rename` sets one; the setting `next_question` is kept and has no effect |
| The interface in 16 languages | `web/i18n.js`, `server.py`, `desktop/` | `freehand app` is in English |
| The connection's name beside Settings, and an icon chosen for a connection | `web/app.js`, `server.py`, `connections.py` | an icon saved in a connection of `config.json` is kept |
| Plan limits display | `limits.py` | |
| Model metadata (efforts per model, effort fitting), models.dev catalog sync (by hand and in the background) and the prices it brings | `modelmetadata.py`, `session.py` | `--effort` is sent as given, except `persistent`, which is refused where it is not offered; the catalog's times in the shared `models.json` are kept |
| HTML export and resume replay from the journal | `export.py`, `html_preview.py` | Markdown export is ported |
| GitHub Copilot provider | `runtime/copilot.py`, `copilot_bridge.py` | |
| Vertex AI (Google sign-in) | `runtime/auth.py` | `"auth": "google"` stops with a message that names the Python Freehand |
| Responses over WebSocket | `runtime/wsclient.py` | HTTP streaming only |
| Harbor benchmark integration | `integrations/harbor.py` | |

## Known differences

1. The interactive mode draws its input with [crossterm](https://crates.io/crates/crossterm), not prompt_toolkit,
   and only between turns: while the model works the terminal is in its normal mode, and Ctrl-C stops the turn.
   It prints the same status line after each turn.
2. A reply that a service sends whole (without text deltas) is printed once at the end of the turn
   (`Renderer::finish_reply`).
3. The Rust program reports its own release in its banner and `--version`, for example `Freehand 0.1.5-r1 (Rust)`
   (see [AGENTS.md](AGENTS.md)). `meta.json` keeps `"version": "0.1.5"`, as in Python.
4. The renderer removes the 8-bit terminal controls (U+0080 to U+009F) too; the Python `ui.clean` removes only the
   7-bit ones.
5. A model request that is abandoned before the service has answered (Ctrl-C, or a prompt-cache refresh whose command
   has ended) is given up at once, but its connection closes only at the read timeout (at most 30 s for a refresh).
   Python closes the socket immediately.
6. For a name with several addresses, the port finds the address that answers with a connection of its own and then
   connects to it again, because ureq takes no connected socket. Python uses the winning connection itself.
7. The sidebar's full lists in `freehand app` are read from memory, not in pages, and the arrow keys do not move through
   them. Conversations outside a project stand under "No project", after the projects.
8. Each group of questions has a card of its own in `freehand app`; Python turns the pages of all groups in one card.
   The answer to a question the model waited for stands in its work, not as a message of the person. While the model
   waits for one card, the others say "Waiting for the answer to another question."; Python names its page.
9. A project is renamed in a dialog in `freehand app`, in Python in its row of the sidebar.
10. The passing notices of `freehand app` appear at the top of the window. In Python they stand above the composer.
11. The error for a refused or missing API key (HTTP 401) shows the name of its variable only when it looks like one
    (capitals, digits, `_`). Python, and the other errors about a key here, show whatever the setting `api_key_env`
    holds, which can be the key itself, written there by mistake.
