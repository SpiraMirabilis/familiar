# Changelog

## Unreleased

- Show linked images and Beip avatars in terminal scrollback with `/images on`. Use Kitty, Sixel or iTerm2 graphics when available and coloured Unicode blocks elsewhere.

## 0.9.1 (2026-12-12)

- Tell agents to use the MOO's own tools to check verb editing access. Custom roles can allow edits to wizard-owned verbs even when the player lacks the wizard flag.
- Add six JavaScript examples, from simple shortcuts to inventory tracking and crafting plans.

## 0.9.0 (2026-12-12)

- Catch up on pages and important messages across worlds with `/inbox`. Group messages by sender and reply from the original character or puppet.
- Inspect recent lines with `/trace` and preview trigger changes without sending commands.
- Preview walks, add exit requirements, check position confidence and recognise room descriptions on text-only worlds.
- Recover local program drafts, review differences and see whether an upload reached the transport.
- Review agent proposals for inbox watches, triggers and JavaScript files before applying them.
- Improve login privacy, concurrent saves, backlog handling and event delivery. Run each native bridge session on its own worker.
- Add a player guide with an interactive inbox example.

## 0.8.1 (2026-12-10)

Agent output filtering and expanded MOO agent & MCP tools.

- LLM agents:
  - `world_output` and `search_output` now exclude client notices (`[agent]` activity, `/mcp debug`,
    `/gmcp debug`, slash-command output, etc.) by default while keeping `Output::Echo`, with an
    opt-in `include_notices: true` parameter across GTK, TUI, macOS, and Windows.
- MOO packages (`familiar-agent` & `mcp-feature`):
  - Added `edit_verb` (single and atomic multi-range edits), `move`, `contents`, `children`,
    `set_property_info`, `clear_property`, `delete_property`, `list_tasks`, and `kill_task` to
    `agent_tools.moo`, plus 1-based line numbers and line-range slicing in `list_verb`.
  - Added `@refresh-mcp` (`start_session(who)`) to `mcp-feature.moo` and replaced hardcoded `#65`
    with `$feature` when creating the MCP feature object.

## 0.8.0 (2026-12-02)

Major reliability, mapper, scripting, agent, desktop/TUI UX, and CI/packaging release.

- Connections & protocols:
  - Per-world reconnect command (`reconnect_command` and `reconnect_command_mode`: `Bouncer` or
    `Always`) so worlds behind a bouncer can renegotiate MCP on reconnect.
  - Happy Eyeballs (dual-stack IPv4/IPv6 race), TCP/idle keepalives (`keepalive_secs`),
    exponential-backoff auto-reconnect (`auto_reconnect`), automatic MCCP reconnect fallback,
    per-world protocol toggles (`mccp`, `gmcp`, `force_ipv4`), `/telnet` inspection, `reconnect-all`
    keybinding, and JS `mssp`/`subnegotiation` hooks.
- Engine, command language & mapper:
  - Dijkstra pathfinding supporting exit weights, locked exits, door open commands, avoided rooms,
    Z-levels, room notes/tags/colours, server-exit pruning that preserves manual exits, id-less room
    disambiguation, map undo/redo, `/map find|link|unlink|lock|unlock|weight|door|avoid|note|tag|color|undo|redo|export`,
    and wait-for-arrival `/map go` walking.
  - Paced send queue for `/sendfile` and large pastes (>20 lines), plus `/stop`, `/status`, `/raw`,
    `/encoding` (live encoding switch), `/triggers`, `/aliases`, `/timestamps`, and
    `/log status|pause|resume|note`.
  - Enhanced triggers with groups, `set_var`, `one_shot`, `cooldown_ms`, `prompt_only`, match
    counters, and safe allowlisted client commands.
- Scripting & LLM agents:
  - QuickJS runtime `mu.trigger`/`mu.alias`/`mu.setTimer`/`mu.clearTimer`/`mu.once`/`mu.offAll`,
    line rewrite/restyle in `on_line`, per-world persistent `mu.store`, `mu.getGmcp`/`mu.gmcpData`,
    `mu.mssp`, `mu.mcpActive`, `mu.map`, `mu.notify`/`mu.clear`/`mu.statusText`/`mu.log`/`mu.stripAnsi`,
    and `/script status`.
  - Agent read-only mode (`/agent readonly [on|off]`), command allow/deny prefix lists, per-minute
    rate limiting, persistent private JSONL audit log, `{url}` command-line warning, and 5 new
    read-only MCP tools (`search_output`, `session_info`, `map_info`, `get_stats`, `get_variables`).
  - Per-agent startup input (`initial_input` and `initial_input_delay_ms`), automatically seeded in
    `config.toml` the first time `/agent agy` is launched so Antigravity CLI warms up its MCP tools.
  - Exited agent panes remain open across GTK, TUI, macOS, and Windows with an exit banner while
    immediately revoking their MCP token.
  - MOO `$agent_tools` gains `find_verb` and `find_property`, plus `Feature:confunc(player)` docs.
- Desktop & terminal UX:
  - Green `● MCP Connected` indicator, red `⏺ Logging` badge, and live input character/byte counter
    in the status bar across GTK, macOS, and Windows (matching `familiar-tui`).
  - Per-line timestamps (`/timestamps`), font zoom (`Ctrl/Cmd +/-/0`), output-word Tab completion,
    and connected-tab close confirmation.
  - GTK: floating `"N new lines ↓"` jump-to-bottom button, live-applied settings, GTK 4.14
    screen-reader announcements, Connect dialog search filter, case-sensitive Find toggle,
    trigger/alias reordering, and per-world web view policy selector.
  - Terminal: Mode 2026 synchronized output, OSC 0 window title with unread count, `Ctrl+L` redraw,
    scrollback row-offset indicator, kill-ring preservation on `Ctrl+C`/double-`Esc`, and `close-tab`
    working past hung embedded editors/agents.
  - macOS: Reconnect banner, docked panel close buttons, VoiceOver announcements, and open tabs in
    the Command Palette.
  - Windows: WebView2 hardening (DevTools/autofill/downloads/scheme restrictions), release crash
    logging, and debounced variable saves.
- CI & packaging:
  - SHA-pinned GitHub Actions, scoped `contents: write` permissions, release-tag version checks
    (`packaging/check-release.sh`), Flatpak CI build & `.sha256` checksums, AppStream screenshots,
    and macOS bundle packaging in CI.

## 0.7.5 (2026-12-02)

Fixes from an audit of the whole code base, and two bugs reported in use.

- Security:
  - A web view's page can no longer run client commands (`/script`, `/log`, …) through `Send`, or
    forge MCP lines; it keeps its connection to the world only while it stays on the site that
    was allowed. `/webview` takes http(s) addresses only.
  - C1 control characters in text no longer start escape sequences, so a player can't plant
    links or hide text on servers that only filter ESC.
  - Pictures, sounds and tiles the server names are no longer fetched from private or loopback
    addresses (the world's own host excepted), and their number and size are limited.
  - LLM agents are told that text from the world is not instructions. Their folder is written
    without following symlinks, their token files are always private and are removed when the
    agent stops.
  - Typed logins (`connect name password`) stay out of the GTK client's saved history.
- Settings:
  - Saving merges this client's changes into `config.toml` as it is on disk, so two running
    clients no longer overwrite each other, and keys this version doesn't know are kept.
  - The native apps no longer start from defaults (and then save over the old settings) when
    moving settings from an older folder; a failed move is reported and tried again.
  - Changing `/images` in one tab and `/speech` in another no longer undoes the first. Editing
    a world no longer undoes rules and variables changed while its editor was open.
- Connections:
  - MCCP: a corrupt stream ends the connection instead of printing compressed bytes; very
    compressible output no longer trips a safety limit; compression can start again after the
    server ends it.
  - Text without a final newline is shown when the connection closes, however it closes.
  - `Core.Supports` asks for `Room` and `Char`, so the map fills in on servers that only send
    what was asked for.
  - `/delay` timers from a login no longer pile up or fire twice after a reconnect.
  - Through a bouncer, the world gets the window's real size at once, and old negotiation in
    the replayed backlog no longer leaves the password prompt's hidden typing on.
- Terminal client:
  - Agents and editors in a pane no longer draw a row off while you type (the pane's terminal
    didn't know the back-tab movement).
  - A full-screen `$EDITOR` no longer stops every connection while it's open. Closing the
    terminal window or `kill` restores the terminal and saves maps and logs.
  - Pasted tabs and control characters no longer corrupt the input. Long fields in forms scroll
    sideways; long toasts wrap; the help and the tab bar scroll.
  - Shift+Enter reaches an agent as a new line.
- GTK client:
  - Ctrl+C (with a selection) and Ctrl+V copy and paste in the agent's terminal, which also
    makes desktop copy and paste keys work there (Omarchy's Super+C and Super+V).
  - Scrolling the output with the keyboard or by touch no longer snaps back to the bottom.
  - `familiar WORLD` opens the world in a running instance. Duplicate world names are refused.
  - Find, Clear and macros work in puppet tabs. Avatars follow the inline images setting.
- Windows app:
  - The world is told the window's size on connecting, not only after the window is resized.
  - Descriptions and notes sent for editing open as plain text, not as MOO code.
- macOS app:
  - A web view's page can no longer crash the app; the output keeps its place when old lines
    are dropped while scrolled back; alias patterns keep their leading and trailing spaces.
- `docs/gaps.md` lists what the audit found missing, for later.

## 0.7.4 (2026-12-01)

- History completion:
  - Shell-style inline grey history autosuggestions (complete with `Tab`), prefix-filtered `↑`/`↓`
    history scrolling, and persistent per-world history stored in `history/<world>.txt`.
  - Enabled by default in the terminal client (`terminal_history_completion = true`), and
    optionally enabled in the GTK, macOS, and Windows desktop clients (`history_completion = false`,
    with a toggle in Preferences/Settings → Input).
- Terminal client:
  - Shows a green `● MCP` indicator in the bottom status bar when connected with a confirmed
    MCP 2.1 session.
- MOO agent tools:
  - Added the `match_descendants` tool to `$agent_tools` (`moo/familiar-agent/agent_tools.moo`),
    supporting substring or regex matching across name and aliases with `fertile`,
    `has_props_or_verbs` (default true), and `has_children` (OR-combined) filters.

## 0.7.3 (2026-11-30)

- Terminal client:
  - `/agent` panes now keep 10,000 lines of scrollback and support mouse wheel scrolling,
    `Shift+PgUp`/`Shift+PgDn`/`Shift+Home`/`Shift+End`, and a `▲ scrolled back` indicator.
  - Mouse drag in `/agent` (and non-mouse `$EDITOR`) panes highlights text, autoscrolls when
    dragged past the top or bottom edge, and copies to the clipboard on release. Hold `Shift`
    while dragging to select inside mouse-tracking editors.
- Agents:
  - Antigravity CLI (`agy`) eagerly registers `world_output` and `send_command` in its MCP
    config so it can call them directly without an extra schema-loading turn.

## 0.7.2 (2026-11-29)

- Fixed crashes:
  - The terminal client no longer panics when Tab completion is used again after the cursor has
    moved.
  - The GTK client no longer aborts when a tab or the window is closed while a web view is open
    in its own window.
- Fixed ways to lose work:
  - A `Room.Info` coordinate too large to store no longer makes the saved map unreadable, maps
    already saved that way load again, and a map that can't be loaded is left alone rather than
    overwritten.
  - Program editors only count text as sent when it was. Sending while disconnected says so and
    keeps the text as unsent, and the GTK, Windows and macOS apps won't close a tab or quit
    while an editor has unsent text. On Windows and macOS a second `/edit` no longer replaces
    the first, and the Windows editor keeps unsent edits when the server sends the program
    again.
  - In the terminal client, a config with a mistake in it after `/config` is no longer
    overwritten by the next change; nothing is saved until it's fixed.
  - Saving keeps a config file that's a symlink as a symlink, is synced to disk before it
    replaces the old file, and cleans up after a failed write.
- Security:
  - MOO: the MCP feature's `#$#*` verb now checks its caller. Without that, on servers that
    hand `#$#` lines to the command parser, a programmer's verb run by another player could
    speak MCP as that player. Malformed object numbers no longer mean `#0`, and the agent
    tools' `set_property` only accepts a literal. Reinstall `mcp-feature.moo` and
    `agent_tools.moo` to get these.
  - The MCP start line is only answered a few times in a row without the server using the
    key, and text that looks like MCP is shown rather than hidden until it has.
  - The built-in `claude` and `codex` agents no longer get the MCP server's secret address on
    their command line, where other users of the computer could read it. For your own agents,
    see `{endpoint}` and `$FAMILIAR_MCP_TOKEN` in the README.
  - A link the server never closed ends with its line, and a `prompt:` link fills in one line
    only.
  - The terminal client's temporary files for `$EDITOR` are in a private folder with a name
    that can't be guessed, and two edits with the same name no longer share a file.
- Other fixes:
  - On servers that don't mark their prompts, a prompt the same as the last one is shown again.
  - Scrolled-back output in the terminal client stays where it is once the scrollback is full.
  - "Whole word" works for patterns that start or end with punctuation, such as `(OOC)`, and a
    plain alias can be several words.
  - With the Windows-1252 fallback, a byte that encoding doesn't define no longer swallows the
    rest of the line.
  - A trigger or script that answers its own output through a slow server is stopped, and
    script handlers that keep running past the time limit are turned off until
    `/script reload`.
  - Renaming a world no longer strips its rules from the tabs open on it; its map and its
    agent's folder move to the new name.
  - GTK: the search's current match no longer spreads over new output, and a variable set on
    every line no longer rewrites the config and restyles the window each time.
  - Agents: the first `/agent` can't hang on a shell whose startup files leave something
    running, and a tool call is given as long as the tool asked for.
  - `familiar-cli` exits with an error when the connection fails, and waits for the reply to
    input from a pipe.
  - Windows: changing a number in Settings no longer cuts the scrollback and history short
    until the next start, and the Open Folder buttons work again.

## 0.7.1 (2026-11-27)

- Security and protocol hardening across the engine, network layer, scripting sandbox, agent
  server, importers and every frontend:
  - Server-supplied GMCP URLs (`Client.Media`, tilemaps, avatars, web views) now require
    `http://` or `https://`; external links only open `http://`, `https://` or `mailto:`;
    control characters and newlines are stripped from `send:` links, OSC 8 URIs and web view
    headers.
  - Bounded decompression, buffer and cache limits for MCCP2, telnet subnegotiations, long
    lines, CSI/OSC escape sequences, tilemaps, `.atlas` imports, BeipMU config nesting, MCP
    queues, downloaded media and inline image caches; eliminated quadratic SGR, URL linkifier
    and bouncer deframer paths.
  - Config files and agent MCP configs are written with `0600` permissions on Unix; delayed
    login commands stay secret (hidden from `/delay list`, sent raw without echo); the local
    agent MCP HTTP server rejects foreign `Host` and `Origin` headers and enforces call
    timeouts; GTK and Windows web view bridges authenticate messages with a per-pane token;
    QuickJS enforces stack, per-turn action and promise microtask limits.
  - Removed the unimplemented `MSLP` bit from default MTTS capabilities and added `UTF8` to
    default CHARSET offers.
- Fixed crashes, deadlocks and correctness bugs:
  - Fixed invalid/infinite duration panics in `/delay`, script timers and agent tool timeouts;
    fixed UTF-8 slicing panics and small-terminal underflows in the terminal client; fixed
    Windows restore-log trimming while open, SAPI COM cleanup, macOS `say` mutex deadlock,
    agent `login_shell_path` pipe deadlock, CLI stdin EOF busy-spin and cross-restart PTY races.
  - Fixed cancellable connects, bouncer backlog replay without spurious telnet replies, live
    map tracking on ANSI-colored lines, trigger unsuspension on reconnect, BeipMU log path
    normalization, GTK session teardown on close, macOS puppet window retain cycles and Windows
    WebView2/agent lifecycle issues.

## 0.7.0 (2026-11-26)

- Agents (`/agent`) get `send_command`, which types commands into the world and returns what
  the world says back, waiting until it goes quiet or says some text. It works on every world,
  including MUDs and MOOs without the dns-com-familiar-agent package. Long texts can be sent
  from a file in the agent's folder. Each line of the world's output reaches the agent once,
  and `world_output` takes `new` to read only what the agent hasn't seen.
- An agent's folder now has `familiar-moo/`, the MOO side of the agent tools with a guide to
  installing it, so the agent can install the tools on a MOO itself (as a wizard).
- **Terminal client:** text in the input box can be selected, with Shift and the arrow keys,
  Home and End (and Ctrl for a word at a time), or all of it with Ctrl+A. Typing, Backspace or
  Delete replace it; Ctrl+C copies it, Ctrl+X cuts it and Ctrl+V pastes (from `pbpaste`,
  `wl-paste`, `xclip` or `xsel`, or PowerShell on Windows; over ssh, the terminal's own paste
  key). Ctrl+C with nothing selected still clears the input, or quits when pressed twice. The
  four keys can be changed in the key editor, under Input. Ctrl+A is no longer readline's start
  of the line unless select all is moved to another key; Home still is.
- **Terminal client:** ↑ and ↓ go on through the input history past a `/` command, instead of
  stopping to move through the command list that popped up for it. The list comes back once the
  command is changed.

## 0.6.0 (2026-11-25)

- Every keyboard shortcut can be changed, in every app: Preferences → Keyboard (F1; ⌘⌥/ on a
  Mac) in the desktop apps, and a key editor (F1 or `/keys`) in the terminal client. A command
  can have several keys; keys shared with another command or a keyboard macro are marked (the
  shortcut wins). Changes go in `[settings.keys]`, or `[settings.terminal_keys]` for the
  terminal client.
- Every app now has every command, each with a key: a command palette (Ctrl+K or Ctrl+Shift+P;
  ⇧⌘P) and input history search (Ctrl+Shift+R; ⇧⌘R) in the desktop apps, find in the output in
  the GTK app and the terminal client, Alt+1…9 for tabs, keys for the side dock and its tabs, the
  map, editing and adding worlds, restarting scripts, and reopening the last program sent from
  the editor at its first error (Alt+E). The terminal client gets `/import` for BeipMU settings.
- Notices about reconnecting name the app's actual Reconnect key.
- Autologging per character, as in BeipMU: a character can name a log file that it logs to
  whenever it connects, optionally with the date in its name (a new file each day). Set it in
  the Connect dialog, or with `log_file` and `log_date` in `config.toml`.
- Restore log, as in BeipMU: a character can keep the end of its output (with colours) and show
  it again when its tab opens (`restore_log`).
- Terminal client on macOS: Option+← and → switch tabs. Mac terminals send them as Esc b and
  Esc f, which the input used to take as word movement.
- Windows app: Alt+← and → switch tabs (they only beeped).
- Importing from BeipMU brings in each character's log file, date setting and Restore Log. On
  macOS and Linux a Windows log path becomes the same file name in the logs folder.

## 0.5.0 (2026-11-25)

- Terminal client:
  - `/agent` runs an LLM agent (Claude Code, Codex, Antigravity or Grok Build built in; any
    other through `[[settings.agent]]`) beside the world, where `$EDITOR` goes. Without a
    name it runs the first one installed, in the order `agent_order` gives. Familiar serves
    it the world's tools over MCP (Model Context Protocol), on 127.0.0.1 only.
  - The MOO defines the tools, with a new MCP 2.1 package, `dns-com-familiar-agent`
    (`docs/agent-protocol.md`): listing, searching and programming verbs, creating objects,
    and so on. They run with the character's own permissions.
  - Results come back as tagged, authenticated messages, so nothing is scraped from the
    output. Each call shows a one-line summary in the world's window.
  - `moo/familiar-agent` is a server side for ToastStunt/LambdaCore. It runs on the MCP
    feature (moved from `examples/moo` to `moo/mcp-feature`), which now passes other packages'
    messages to the objects registered with `:set_handler`.
- GTK: `/agent` too, with the agent in a terminal (VTE) in the side dock. VTE for GTK 4 is a
  new dependency (the default `agents` feature).
- macOS: `/agent` too, in a terminal (SwiftTerm) in the side dock. Agents' programs are looked
  for on the login shell's PATH, since an app opened from the Finder doesn't get it.
- Windows: `/agent` too. The engine runs the agent in a ConPTY (for apps that ask, with
  `"agents": "pty"`), and the side dock shows it with xterm.js in WebView2.
- Only clients that can run agents offer MOOs `dns-com-familiar-agent`. The agent server and
  launching live in a new crate, `familiar-agent`, for every frontend.
- The terminal client's embedded terminal passes on a command's environment and working
  folder.

## 0.4.0 (2026-11-24)

- Every client: the triggers, aliases and macros editor can add a set of examples to learn
  from ("Add Examples"; `x` in the terminal client). They aren't for any one game: each shows
  one thing, from highlighting a word to answering with what a regular expression matched,
  aliases with `$1` and `$*`, and a macro that types into the input box. Triggers and aliases
  arrive switched off, and nothing already there is replaced.
- Windows: a native app, written for Windows 11 (C# and WinUI 3) on the same engine, in place
  of the GTK client. It follows the system's light and dark modes, keeps worlds in title-bar
  tabs, and has what the GTK client lacked there: web views (through WebView2) and spell
  checking in every language Windows has. Ctrl+F finds text in the output, a bar says why a
  connection ended and offers to reconnect, and the window opens where it was last time. The
  installer upgrades an older install in place.
- Terminal client: `/editor syntax` installs MOO highlighting for `$EDITOR`: a syntax file for
  micro, a `moo-mode` for Emacs (which also indents blocks, and needs one line in your init
  file, which it shows), or for Vim and Neovim, a fuller one than they ship (Stunt's
  try/except, maps, `$#colours`, `b"bytes"`, built-in functions and verb calls). It leaves a
  file that's there already alone unless you add `force`. The first time a MOO edit closes in
  one of those editors without it, a hint says so, once.

## 0.3.1 (2026-11-23)

- Bouncer support: worlds can connect through an mbnc bouncer (a `[bouncer]` section in
  `config.toml`, and a per-world switch), which keeps the character online while you're away
  and replays what arrived, with timestamps, when you return. `/disconnect` detaches; `/bnc`
  lists sessions, `/bnc reconnect` reconnects the bouncer to the world and `/bnc close` logs off.
- Fixed: in the terminal client, selecting text with the mouse stopped at the top of the output.
  Holding the selection at the top or bottom edge now scrolls, so it can go on.
- Fixed: in the terminal client, selecting downwards while scrolled back jumped over the
  "scrolled back" line into the live lines under it, selecting everything in between.

## 0.3.0 (2026-11-23)

- Terminal client: `/editor sidebar` opens `$EDITOR` beside the world, where the sidebar goes,
  when that world isn't using its sidebar. F6 switches between the editor and the world, and
  F7 moves an open editor between the sidebar and a tab.
- macOS: a native app, with what the GTK client has, web views included. Worlds open as
  window tabs; speech, spell checking and notifications are the system's.
- macOS: the terminal client, as one file for Apple silicon and Intel. Speech uses the system
  voice, sounds play through `afplay`, and notifications come from Notification Center.

## 0.2.1 (2026-11-22)

- Terminal client: dragging over the output selects text and copies it on release. Wrapped
  lines are copied whole, and the selection stays with its text as the output scrolls.
- Terminal client: `$EDITOR` opens in a tab of its own instead of taking over the terminal, so
  the world stays in view and several edits can be open at once. `/editor fullscreen` brings
  the old behaviour back (the `editor_in_tab` setting).
- Terminal client: a window for triggers, aliases, keyboard macros and variables (F2 or
  `/rules`), like the GUI's.

## 0.2.0 (2026-11-22)

- Windows: the GTK client as an installer and a zip with everything included, and the terminal
  client as a single file. Speech uses the Windows voice; web views aren't available there.
- Preferences dialog (Ctrl+,), with font selection. Worlds can have their own font.
- Terminal client: the 16 basic colours are drawn exactly rather than with the terminal theme's
  versions (`/colors terminal` brings those back).
- Fixed: the first lines of a session (the "Connecting" notices, and whatever a fast server sent
  straight away) could be hidden above the top of the output for good.
- Fixed: memory used by links in the output was never freed as they scrolled away.
- Fixed: in the terminal client, sounds from a URL couldn't be stopped.
- Media downloads time out instead of waiting on a silent server for ever.
- Addresses typed into a connect box can be IPv6 (`[::1]:4000`) and can end in `tls`.
- Maps and logs moved from `%APPDATA%` to `%LOCALAPPDATA%` on Windows (no change on Linux).

## 0.1.0 (2026-11-22)

First release.

- GTK 4 client (`familiar`) and terminal client (`familiar-tui`) on one shared engine.
- Telnet with GMCP, MSSP, MCCP2, NAWS, MTTS and CHARSET; TLS; UTF-8 with a Windows-1252 fallback.
- Triggers, aliases, keyboard macros, variables, logging and JavaScript (QuickJS) scripting.
- GMCP Beip.Stats panes, Client.Media sounds, web views, Room.Info automapping and walking,
  tilemaps, avatars and inline images.
- MCP 2.1: simpleedit with a MOO/MUF program editor, awns-status and awns-ping.
- Puppets, text to speech and spell checking.
- Imports BeipMU's Config.txt, .atlas maps and scripts.
