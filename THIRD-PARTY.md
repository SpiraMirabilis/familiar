# Third-party material

Familiar is its own code. It is inspired by [BeipMU](https://github.com/BeipDev/BeipMU)
and imports BeipMU's files, but it isn't a port of BeipMU and isn't affiliated with its developers.
"BeipMU" is the name of their project.

These files come from BeipMU, which is under the MIT licence (Copyright (c) 1998-2019 Bennet; the full
text is in `crates/config/LICENSE-BeipMU`):

- `crates/config/Worlds.xml`: the built-in directory of public worlds.
- `crates/import/tests/data/SampleConfig.txt`, `Fluff.atlas` and `Arx_Map_by_Precisi.atlas`: test
  data for the BeipMU importer.

Familiar's own licence is in `LICENSE`. Rust dependencies keep their own licences; `cargo about` or
`cargo license` lists them. The terminal client uses
[ratatui-image](https://github.com/ratatui/ratatui-image) (MIT) for terminal graphics and
[image](https://github.com/image-rs/image) (MIT or Apache-2.0) to decode and resize pictures.

The Windows zip and installer also contain what the Windows app runs on: Microsoft's .NET runtime
(MIT), Windows App SDK and WinUI (MIT, with Microsoft's licence terms for the runtime files),
Win2D (MIT), the Windows Community Toolkit (MIT),
[TextControlBox](https://github.com/FrozenAssassine/TextControlBox-WinUI) (MIT), which the code
editor is built on, and [xterm.js](https://github.com/xtermjs/xterm.js) (MIT, the xterm.js
authors), the terminal LLM agents run in, which is in `windows/Familiar/Terminal/`.

The macOS app contains [SwiftTerm](https://github.com/migueldeicaza/SwiftTerm) (MIT, Copyright (c)
2019-2026 Miguel de Icaza, and the xterm.js authors), the terminal LLM agents run in.
