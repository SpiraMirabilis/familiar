# Gaps and improvements

Features and refinements a client like this should have but doesn't yet, from the December 2026
code audit. Bugs found in the same audit are tracked separately (fixed in the tree, see the
changelog). Rough priority within each section: most useful first.

## Connection

- Auto-reconnect with backoff; reconnect-all and restoring last session's tabs on startup.
- Keepalive: SO_KEEPALIVE, periodic `IAC NOP` or GMCP `Core.KeepAlive`/`Core.Ping`.
- SOCKS5 / HTTP CONNECT proxy, per world.
- TLS: trust-on-first-use or fingerprint pinning for self-signed servers; client certificates; STARTTLS.
- Happy Eyeballs (IPv4 and IPv6 in parallel) instead of one address at a time.
- Latency and liveness measurement for the UI and scripts; useful answers to `IAC AYT` and TIMING-MARK.
- "Disconnect on compression error" policy and a "reconnect without MCCP" fallback.

## Protocols

- MSDP, MXP, MSP, ATCP, ZMP; MCCP3/4; NEW-ENVIRON/MNES.
- Configurable `Core.Supports` list; expose MSSP and unknown subnegotiations to scripts.
- CHARSET: offer more than UTF-8, initiate REQUEST, add ISO-8859-15, KOI8-R, Big5, GBK;
  decode GMCP payloads in the session's encoding.
- MTTS bits: MSLP, SCREEN_READER, VT100, MOUSE_TRACKING.
- Interpret bare CR, backspace, `CSI K` and `CSI 2J` (progress spinners, clear-screen).
- SGR: underline styles and colour, overline, an option for SGR 21 as "bold off".
- CP437 glyphs for bytes 0x01–0x1F (BBS-style art).
- Linkify `www.`, `mailto:`, `telnet://`, `mud://`.
- Sanitise embedded CR/LF in outgoing lines; configurable line ending.
- A negotiation / protocol debug log.
- MCP: cords, `dns-com-awns-displayurl`, serverinfo, timezone.

## Command language and rules

- Command separator (`;`), speedwalk (`#3n`), repeat (`#5 cmd`).
- Trigger sends that can run client commands and aliases (capture into a variable without JavaScript).
- Multi-line triggers, trigger groups with enable/disable commands, one-shot and temporary
  triggers, per-trigger cooldown, colour- and prompt-only matching.
- Conditionals and arithmetic in expansions; typed variables.
- A global send queue / throttle (for `/map go` and big pastes), with wait-for-arrival.
- Paste safety: a verbatim mode, a configurable command prefix, confirmation for large pastes.
- Delays: wall-clock scheduling, and an option to cancel on disconnect.
- Per-puppet rules, activity flag, bell and restore log.
- Treat typed logins (`connect name pw`) as sensitive: keep them from script hooks and web views.

## Scripting

- API to create and toggle triggers, aliases and named timers; restyle or rewrite the current line.
- Persistent store beyond `mu.vars`; a GMCP state cache; file and HTTP access (with consent).
- Run hooks off the UI thread so a slow hook can't freeze the client.

## Mapper

- Z-levels; exit weights; locked or avoided rooms.
- Remove exits the server stops reporting; don't merge id-less rooms by name.
- Manual room creation without `Room.Info`; undo.

## Logging

- Log typed commands and client notices; HTML and ANSI formats.
- Retroactive logging from scrollback; per-puppet logs.

## Config, secrets and import

- OS keyring for passwords and the bouncer password (now plain text in `config.toml`).
- Cross-instance safety beyond last-writer-wins: change detection and auto-reload in every frontend.
- Config backups and a schema version.
- Import: preview and undo; merge into existing worlds; warn when TLS verification is off.
- Importers for MUSHclient, Mudlet, TinyFugue, Potato; export.
- Speech settings: voice, rate, volume, language.
- Sound on Linux and macOS: looping and volume.
- 0700 on the data and agent directories.

## LLM agents

- A permission model: read-only mode, per-tool or `send_command` approval, allowlist, rate limit.
- An option to exclude other players' speech from what the agent sees.
- A persistent audit log of agent actions.
- Keep the pane open after the agent exits, so a startup error can be read.
- Warn when a user-defined agent puts `{url}` (the token) on its command line.

## Output and input (all clients)

- Per-line timestamps in the view, as a toggle.
- Find: regex, case and whole-word toggles; search puppet tabs, spawn panes and terminal panes.
- Tab-completion of words and names from recent output (GTK), and after punctuation everywhere.
- Up/Down move by display row on a wrapped line before recalling history.
- Copy with colours / as HTML; save scrollback to a file; link context menu.
- Font zoom shortcuts; apply scrollback, history and spellcheck changes without a new tab.
- Animated inline images and an in-app viewer.

## GTK client

- "More below" indicator, jump-to-bottom button, or split scrollback while scrolled up.
- Confirm before closing a connected tab, quitting with live connections, or deleting a world,
  trigger, alias, macro or map room; undo for those.
- Reorder triggers and aliases (order is semantic); groups, search, and export/import of rule sets.
- Persist window size, dock width and dock visibility.
- Server media: per-world opt-in, mute, master volume, a list of what's playing. An off switch for avatars.
- Web views: show the URL/origin, list and revoke "Always Allow", per-world storage.
- Side-dock tabs that can be closed, reordered or detached; tear-off tabs and multi-window.
- Urgency hint and unread count when the window is in the background; notifications that raise
  the right tab when clicked.
- Search in the Connect dialog's world list and the directory.
- ANSI palette editor, light theme, high-contrast option.
- Accessibility: announce incoming lines to screen readers, caret review of scrollback,
  accessible roles for the map, tilemap and stat bars, keyboard operation of the map.

## Terminal client

- Undo/redo in the input; clearing with Ctrl+C or Esc-Esc should keep the text in the kill buffer.
- Mouse in the input box (click to place the cursor), word/line selection in output, click paste.
- Terminal title with world name and unread count.
- Truecolor detection with a 256-colour fallback; a light-background theme.
- Ctrl+L forced redraw; Ctrl+Z suspend.
- A keyboard way to close a hung editor or agent tab.
- Show the sidebar (map, stats) while an editor or agent is docked.
- Scrollbar or position indicator in scrollback.
- Resizable sidebar; keyboard scrolling of spawn panels; overflow handling for panel tabs.
- Pty panes: cursor shape, focus reporting, OSC 52 copy from the child, bell, strikethrough.
- Notifications where the terminal doesn't report focus (tmux default).
- Clipboard fallback on Windows consoles without OSC 52.
- Confirm before discarding a half-filled rule form.
- Show a link for inline images instead of dropping them.
- Synchronized-output (mode 2026) frames.
- A screen-reader-friendly linear mode; `familiar-cli` with line editing, history and password hiding.

## Windows and macOS apps

- Update check or auto-update.
- `telnet://` and `mud://` URL handlers (and in the Linux desktop file).
- Windows: crash logging in release builds; WebView2 hardening (downloads, external schemes,
  DevTools, autofill); settings UI for the bouncer and agents; arm64 build; signing; winget/MSIX.
- macOS: VoiceOver announcements of new lines; a Reconnect affordance in the window; close
  controls for docked web views and the agent pane; JS alert/confirm and file-picker delegates;
  Rules: duplicate, search; map zoom-to-fit; notarize the `familiar-tui` tarball.
- Both: agent terminal font and colours follow settings changes; blink style; show the
  "folders were migrated" message; individually accessible map rooms.

## Packaging and CI

- Check that the release tag matches the Cargo version.
- Pin third-party actions to SHAs and narrow `contents: write` to the jobs that need it.
- Build the Flatpak in CI.
