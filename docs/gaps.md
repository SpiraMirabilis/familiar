# Gaps and improvements

Features and refinements a client like this should have but doesn't yet, from the December 2026
code audit. Bugs found in the same audit are fixed in the tree (see the changelog). Rough priority
within each section: most useful first. Items marked with `*` are deferred as low-value, niche, or
carrying significant risk/complexity.

## Connection

- Restoring last session's tabs on startup.
- Keepalive: optional GMCP `Core.KeepAlive`/`Core.Ping` alongside existing `SO_KEEPALIVE`,
  `IAC NOP` and bouncer `Ping`/`Pong`.
- TLS: trust-on-first-use or fingerprint pinning for self-signed servers; certificate inspection
  (fingerprint, subject, expiry); `*` client certificates; `*` STARTTLS.
- Per-world `force_ipv6` and connect-timeout toggles (alongside existing `mccp`, `gmcp`,
  `force_ipv4` and reconnect-without-MCCP fallback).
- SOCKS5 / HTTP CONNECT proxy, per world (and OS system proxy support).
- Latency and liveness measurement for the UI and scripts; `*` answer `IAC AYT`.
- Bouncer: multiple named bouncers, session browser/attach/close from the Connect dialog, wired
  `expect`-based login steps, and multiplexing multiple characters over one bouncer socket.

## Protocols

- Standard GMCP packages: built-in HUD/gauges fallback for `Char.Vitals`/`Char.Status`,
  `Comm.Channel.*` routing to spawn/channel panes, `Core.Goodbye`, `Char.Login`,
  `IRE.Composer` (into the code editor), `External.Discord.*`.
- Full `Client.Media` (MCMP) fields: `type` (`sound`/`music`), `tag`, `key`, `priority`,
  `fadein`/`fadeout`, `start`/`finish`, and HTTP cache revalidation.
- CHARSET: offer more than UTF-8, initiate `REQUEST` (after upgrading `crates/telnet` to RFC 1143
  Q-method), add `ISO-8859-15`, `ISO-8859-2`, `Windows-1251`, `KOI8-R`, `Shift_JIS`, `Big5`, `GBK`;
  decode GMCP/MSSP payloads with UTF-8-first fallback to session encoding.
- `*` Configurable outgoing line ending (embedded CR/LF is now sanitised).
- MTTS `MSLP` (requires `OSC 68`, not `OSC 8`); `*` `VT100` and `MOUSE_TRACKING` (dangerous
  without full terminal emulation).
- MSDP and NEW-ENVIRON/MNES; `*` MXP (safe link/colour subset only), `*` MSP (guarded against
  in-band spoofing), `*` ATCP, `*` ZMP, `*` MCCP3/4.
- MCP: `dns-com-vmoo-client-screensize`, `dns-com-vmoo-userlist`, `dns-com-vmoo-smartcomplete`,
  `dns-com-awns-displayurl` (as a clickable link/prompt), `serverinfo`, `timezone`; `*` MCP cords.
- Linkify `www.`, `mailto:`, `telnet://`, `mud://`, `muds://` (case-insensitive, with
  `follow_link` support).
- Expose existing `AnsiParser::reset_each_line` and `Palette::bold_is_bright` settings, plus a
  minimum-contrast option for unreadable colours.
- Interpret bare CR, backspace, `CSI K`, and opt-in `CSI 2J` (progress spinners, clear-screen).
- `*` SGR underline styles and colour, overline, an option for SGR 21 as "bold off".
- `*` CP437 glyphs for bytes 0x01–0x1F (BBS-style art, preserving BEL/BS/TAB/LF/CR/ESC).

## Command language and rules

- Trigger sends that can expand aliases; multi-line triggers, temporary triggers, colour-aware
  matching, and trigger debug trace (structured `set_var`, allowlisted safe client commands, groups
  with `/triggers enable|disable`, `one_shot`, `cooldown_ms`, `prompt_only`, and match counters are
  implemented).
- Additional built-in slash commands: `/trigger`, `/alias`, `/gag`, `/highlight`, `/reload`
  (`/triggers on|off|groups|enable|disable|unsuspend`, `/aliases on|off`, `/sendfile <path>`,
  `/stop`, `/status`, `/log <path|status|pause|resume|note>`, `/encoding`, and `/raw` are
  implemented).
- Paste safety: a verbatim mode, a configurable command prefix, and confirmation for large pastes
  (large pastes >20 lines are automatically paced via the send queue and cancellable with `/stop`).
- Per-world opt-in command separator (`;`), speedwalk (`#3n` / `/walk`), and repeat (`#5 cmd` /
  `/repeat`) — must be opt-in so MOO/MUSH `;` poses and `#123` dbrefs aren't broken.
- Rule & variable ergonomics: named aliases with a safe `script` hook, named/toggleable macros,
  scoped & ephemeral variables (`/set -g|-w|-t`), built-in read-only vars (`%world%`, `%room%`,
  `%area%`), persistent `[[timer]]` definitions with jitter/repeat count, and custom notification
  templates.
- Delays: wall-clock scheduling (surviving OS sleep), and an option for repeating/one-shot delays
  to cancel or survive disconnect.
- Per-puppet rules, aliases, `/` commands, script hooks, activity flag, bell and restore log.
- `*` Conditionals and arithmetic in expansions; typed variables (prefer QuickJS / `mu.store` over
  a second DSL).

## Scripting

- JS module loading (`import` / synchronous `mu.load`), input-box read, puppets API, and `/script
  edit` with auto-reload on save (runtime `mu.trigger`/`mu.alias`/`mu.setTimer`, `mu.once`/`mu.offAll`,
  line rewrite/restyle in `on_line`, per-world `mu.store` JSON persistence, `mu.getGmcp`/`mu.gmcpData`,
  `mu.mssp`, `mu.mcpActive`, `mu.map`, `mu.notify`/`mu.clear`/`mu.statusText`/`mu.log`/`mu.stripAnsi`,
  and `/script status` are implemented).
- Move the per-session `Engine` (including QuickJS) off the UI thread onto an async worker so slow
  hooks can't freeze the UI while preserving synchronous gag/rewrite semantics.
- `*` File and HTTP access from scripts (async, sandboxed, with per-origin/per-world consent).

## Mapper

- Global teleport exits (`recall`), unexplored-stub finder, area rename/merge/delete, and visual
  Z-level / lock / door / tag editing in the GUI map panels (Dijkstra exit weights, locked exits,
  avoided rooms, door open commands, `z`/`environment` storage, notes/tags/colours, server-exit
  pruning with manual-exit preservation, id-less room disambiguation, `/map find|link|unlink|lock|unlock|weight|door|avoid|note|tag|color|undo|redo|export`,
  and `/map go` disambiguation + wait-for-arrival walking are implemented).
- Additional map importers (Mudlet XML, TinTin++).

## Logging and history

- Log typed commands (skipping secrets/logins) and client notices; HTML and ANSI formats.
- Retroactive logging from scrollback; per-puppet logs; world/global autolog.
- Size-based log rotation, compression of rotated logs, configurable timestamp format, in-app log
  viewer/search, and trigger-routed channel logs.
- Restore log for character-less worlds with configurable size limit.
- History: non-consecutive dedup/LRU (so movement spam doesn't evict older commands), ignore
  patterns / leading-space ignore, cross-instance merge on save, and deleting individual entries
  from history search.

## Code editor

- Shared syntax tokenizer in `crates/code` (for TUI and non-GTK frontends) and additional MU*
  languages (MUSHcode/Softcode, LPC, JavaScript, Python).
- Pre-send block/bracket balance diagnostics and diff-against-original before uploading.
- Local Save/Load, crash-recovery drafts, Find & Replace, Go-to-Line, line:col indicator, and
  "Open in `$EDITOR`" on desktop apps.

## Config, secrets and import

- OS keyring for passwords and the bouncer password (with headless fallback for `familiar-tui` over
  SSH).
- World organization: folders/groups/tags, favorites/recent worlds, `connect_on_startup`,
  `default_character`, world notes, template/inherited profiles, prompt-matched expect/send
  auto-login, and portable mode (`FAMILIAR_CONFIG_DIR`/`FAMILIAR_DATA_DIR`).
- Cross-instance change detection and auto-reload in every frontend (refreshing in-memory state
  after the existing 3-way merge, plus unnamed-list conflict handling).
- Config backups (`0600`) and a schema version.
- Live world directory refresh (Grapevine / MSSP / MudStats).
- Import: preview and undo; merge into existing worlds.
- Importers for Mudlet, MUSHclient, TinTin++, TinyFugue, Potato; secret-stripped config and
  rule-pack export.
- Speech settings: voice, rate, volume, language; interrupt/queue priority, flood cap, URL/ASCII-art
  filtering, per-world TTS toggle, and native screen-reader bridges (AT-SPI/Orca, NVDA/Tolk,
  `AVSpeechSynthesizer`).
- Sound looping on Linux and macOS (and volume under `aplay`).

## LLM agents

- Interactive per-tool / `send_command` approval prompt in the UI (read-only mode with `/agent
  readonly on|off`, `agent_allowed_commands`/`agent_denied_commands` prefix policy, sliding-window
  rate limit, persistent `0600` JSONL audit log, `{url}` command-line warning, per-agent
  `initial_input`/`initial_input_delay_ms`, keeping exited panes open across all frontends, and
  client tools `search_output`/`session_info`/`map_info`/`get_stats`/`get_variables` are
  implemented).
- MCP `resources`/`prompts`/progress/cancellation.
- Additional MOO `$agent_tools` (`delete_property`/`clear_property`, `set_property_info`, `move`,
  `list_tasks`/`kill_task`, `contents`/`children`, line-range verb edits).
- An option to exclude other players' speech from what the agent sees (regex / trigger flag).

## Output and input (all clients)

- Configurable column wrap width (e.g. 78/80 cols vs pane width), no-wrap horizontal scroll for
  ASCII maps, and hanging indents on wrapped server lines.
- Persistent scratchpad / compose buffer (per-line timestamps toggle, pose/input character & byte
  counter, and green "MCP Connected" + logging status badges are implemented across all 4 clients).
- Interactive spawn/channel panes (type directly with a configurable send prefix, plus close, clear,
  log and pop-out).
- Rich status bar extras: uptime, idle time, lag/RTT, active encoding, MCCP, room name.
- Tab navigation & layout: MRU / last-tab toggle, jump to next unread/important tab, per-tab mute,
  side-by-side split view of two worlds, fullscreen/zen mode, blank-line collapsing.
- Find: regex and whole-word toggles; search spawn panes and terminal panes (case-sensitive toggle
  is implemented in GTK).
- Completion for aliases, `%variables%`, room exits, and slash-command arguments everywhere
  (output-word Tab-completion is implemented across all 4 clients).
- Up/Down move by visual display row on wrapped lines in TUI/macOS/Windows (implemented in GTK).
- Copy with colours / as HTML; save scrollback to a file; link context menu.
- Live-apply input history size changes in GTK/TUI (font zoom shortcuts and live-apply scrollback,
  timestamps, and spellcheck are implemented across desktop/TUI/puppet tabs).
- Settings UI for the bouncer and agents on all desktop frontends.
- `*` Animated inline images and an in-app viewer.

## GTK client

- Split scrollback while scrolled up (floating "N new lines ↓" jump-to-bottom button is implemented).
- Confirm quitting with live connections; undo toasts when deleting a world, trigger, alias, macro
  or map room (confirm closing a connected tab is implemented).
- Groups, search, and export/import of rule sets (trigger & alias Up/Down reordering is implemented).
- Persist window size, dock width and dock visibility (in XDG state, not `config.toml`).
- Server media: per-world opt-in, mute, master volume, a list of what's playing. Separate off
  switch for avatars.
- Web views: show the URL/origin, per-world storage (World dialog now lets users inspect/revoke
  "Always Allow" or "Always Block").
- Side-dock tabs that can be closed, reordered or detached; tear-off tabs and multi-window.
- Urgency / background unread count in the window title; notifications that raise the right tab
  when clicked.
- Search in the Connect dialog's directory; `/` command completion popup in the input box; in-app
  keybinding cheatsheet (saved-worlds search filter in Connect dialog is implemented).
- ANSI palette editor, light theme, high-contrast option; spellcheck language selector & custom
  dictionary.
- Accessibility: caret review of scrollback, accessible roles for the map, tilemap and stat bars,
  keyboard operation of the map (GTK 4.14 `AccessibleExt::announce` is wired for spoken lines).
- Update `StatsPane` in place instead of rebuilding all widgets on every tick; honor configured
  font in agent terminal; map zoom-to-fit (`CodeEditor` honors configured monospace font).

## Terminal client

- Show the sidebar (map, stats) while an editor or agent is docked (`close-tab` now reaches past
  hung editors/agents).
- Undo/redo in the input (clearing with Ctrl+C or Esc-Esc now saves text to the kill buffer for
  Ctrl+Y).
- Truecolor detection with a 256-colour fallback; a light-background theme.
- Ctrl+Z suspend (Ctrl+L forced redraw, OSC 0 window title with world & unread count, mode 2026
  synchronized output, and scrollback row-offset indicator are implemented).
- Clipboard fallback on Windows consoles without OSC 52 (for `copy()`, matching `paste()`).
- Mouse in the input box (click to place the cursor), word/line selection in output, click paste,
  configurable mouse-wheel scroll speed, URL hover preview.
- Resizable sidebar; keyboard scrolling of spawn panels; scrollable stats panel honoring
  `pane.background`.
- Interactive pan/zoom/area-select/search/edit in the map panel.
- Pty panes: OSC 52 copy from the child, cursor shape, focus reporting, full Kitty keyboard
  forwarding, bell, strikethrough.
- Notifications where the terminal doesn't report focus (tmux default), plus `OSC 9`/`OSC 777`.
- Confirm before discarding a half-filled rule or world form.
- A screen-reader-friendly linear mode; `familiar-cli` with config/engine support, line editing,
  history, password hiding, and scripting flags (`--world`, `--plain`, `--send`, `--log`).
- `*` Terminal inline graphics (Kitty/Sixel/iTerm2) for inline images, avatars and tilemaps.

## Windows and macOS apps

- Update check or auto-update.
- `telnet://`, `mud://` and `muds://` URL handlers (and in the Linux desktop file).
- Windows: taskbar flash/badge, toast click-to-focus and Jump Lists; `ITextProvider` on `OutputView`,
  `AutomationPeer` on `MapView` and `TilemapView`, Windows High Contrast theme; Save-to-My-Worlds
  for directory entries; complete hamburger menu; puppet macros/unread dots; `MapView` grid-snap,
  vertical stubs and zoom buttons; arm64 build; signing; winget (`*` MSIX, due to sandbox friction
  with scripts/agents). (Release crash logging, WebView2 hardening, connected-tab close confirmation,
  and bridge `VariablesChanged` save debouncing are implemented.)
- macOS: Dock badge and attention request; notification click-to-focus tab; single-instance CLI
  handoff; `NSWindowRestoration`; Rules duplicate/search; JS alert/confirm and file-picker delegates;
  notarize the `familiar-tui` tarball. (VoiceOver announcements, Reconnect banner, close controls on
  docked webviews/spawns/agents, and open tabs in Command Palette are implemented.)
- Both (and GTK): agent terminal font and colours follow settings changes; map zoom-to-fit;
  individually accessible map rooms; show the "folders were migrated" message; `*` blink style.

## Packaging and CI

- All primary CI & packaging hardening items from the audit are implemented (release tag vs
  `Cargo.toml`/`metainfo.xml`/`PKGBUILD` verification, SHA-pinned third-party actions with scoped
  `contents: write`, Flatpak CI build & `cargo-sources.json` freshness check + `.sha256` release
  checksums, AppStream `<screenshots>`, and `packaging/macos/build.sh` in CI).
- Remaining future enhancements: Flathub submission manifest (git source pinned to release tag),
  Windows ARM64 build / signing / winget, macOS `familiar-tui` notarization.
