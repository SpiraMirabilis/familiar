# Catch-up, troubleshooting and drafts

These commands work in a main character tab in the desktop and terminal clients. Enter one command per line. The [player guide](../site/tutorial.html) has a practice inbox.

## Inbox

An important trigger or named spawn copies an incoming line into the inbox. A watch can also copy a line. Existing gags still apply. A line routed exclusively to a named pane can appear here. Completely hidden lines and lines excluded from logging stay out. Restore only redraws saved scrollback. Bouncer replay contributes matches silently. These protocols do not give each chat message a stable ID, so two identical messages stay separate.

- Try `/inbox watch Pages ^(\w+) pages you`. Patterns are regular expressions. Use `(?i)` at the start to ignore case. The first capturing group separates conversations by sender. The first matching watch in alphabetical order wins, followed by the first spawn or Important.
- Use `/inbox watches` and `/inbox unwatch Pages` to manage the watches for this world and character. Up to 64 watches are saved locally.
- Type `/inbox` for unread messages across the app, or `/inbox all` to include read messages. Select a message or type `/inbox show 42` to see the saved line with up to two surrounding lines on each side. Use `/inbox read 42` to mark the corresponding conversation read.
- In the original tab use `/inbox reply 42` to see the sender identity and prepare the input. Supply the full game command, including the recipient. The game determines its syntax. Familiar applies the original puppet prefix when appropriate. A closed tab cannot send replies.

Messages stay in memory, up to 500 per running app. Rules persist. The inbox has no separate transcript file.

## Trace

Use `/trace on` before reproducing a problem. Type `/trace` to list recent events, including gagged lines. Select an event or type `/trace 42` to see the decisions. Use `/trace clear` to erase the sample and keep recording, or `/trace off` to stop and erase it.

The trigger editor offers **Test against recent play**. In the terminal use `/recent` in the test field. Each traced session contributes up to 100 original lines. A proposed rule replaces the first rule with the same name, or the same pattern for an unnamed rule. Otherwise it is appended. The report gives change counts and up to ten examples per session. This is a declarative preview of replacements, sends, gags, stops and spawn routing. Variables remain placeholders. Scripts, timer state, disabled groups, cooldowns and one-shot state are outside the simulation.

The trace skips password mode, recognised login lines, sensitive variable values, unlogged lines and lines over 4 KiB. It cannot identify every secret inside arbitrary game text. Turn it off before private exchanges. Reports use side panes and stay outside the main transcript exposed to agents.

## Map

`/map position` distinguishes server confirmation, an estimate and an unknown location. `/map preview #12` shows each step, door, cost and the source of the exit. `/map go #12` starts walking. After a diversion use `/map replan` to preview another route to the previous goal. Use `/stop` to cancel.

At the relevant room try `/map require n key`, `/map require n guild=miners` or `/map require n coins>=3`. These check your session variables. Keep them current with `/set` or a trigger. Use `/map require n` to clear the condition. Server reports can make an annotated exit unavailable without deleting its annotations.

For a text-only world, first trace a few moves. Configure `/map recognize title ^Room (.*)$`, `/map recognize exits ^Exits (.*)$` or `/map recognize failure #42`. A trace ID supplies an exact line. A pattern's first group supplies the title or a comma- or space-separated list of directions. Run `/map recognize test`, inspect the Trace pane, then use `/map recognize on`. Patterns are session-local. `/map recognize off` returns to normal tracking. Prefer a room number when names repeat.

## Editing

`/draft` lists private local drafts. Use `/draft diff #1:test` and `/draft open #1:test` with the actual program reference. Scratch editors share the name `scratch` within a character. Native editors autosave. Terminal recovery sees what the external editor has written to its file. Draft files contain plaintext. Account for them when sharing or backing up the data directory.

Uploads progress from queued to written after transport flush. A matching server copy confirms the attempt. A recent unambiguous compiler error indicates rejection. Overlapping saves can yield unassigned diagnostics. If a newer server copy changes different lines, Familiar combines them. Overlaps and more complex changes can produce conflict markers. Review both versions and remove the markers before sending.

## Agent proposals

An agent can call `propose_client_change` with a name and a kind of `inbox`, `trigger` or `script`. Patterns can be tested with an array of examples. For a trigger pass additional options in `rule`. For a script pass `code`. Read-only mode blocks this tool. The agent gets match flags for its examples and an ID. It does not get the private inbox or trace through this tool.

```json
{"kind":"inbox","name":"Pages","pattern":"^(\\w+) pages you","examples":["Mira pages you, Hello","Mira waves"]}
```

Type `/proposal` to list pending IDs, then `/proposal show 7`. Use `/proposal apply 7` or `/proposal discard 7`. An approved trigger goes into the most specific saved scope. An approved script is saved in the data directory under proposed-scripts without overwriting existing files or running the code. Review it before using `/script load`. A coding agent's other permissions, including shell or file access, are controlled separately.

## Save failures

Keep the tab open and use `/retry` after resolving a disk or lock issue. This retries configuration, map and pending script-store saves. Check editor drafts separately.
