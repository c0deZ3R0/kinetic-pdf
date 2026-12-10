# Kinetic PDF

A small, fast PDF reader for Windows that does one thing: highlight text and
attach a note to it.

- Highlights, notes and markups (pen, box, ellipse, line, arrow) are saved into
  the PDF as standard annotations, so they show up in Edge or any
  other viewer.
- To group drawings or measurements on one page, Ctrl-click them with Select,
  then press **Ctrl+G** or right-click **Group**. Drag the group's outer handles to resize it;
  click the selected group again to switch to rotation handles. In **Quantities**,
  double-click the group name to rename it or expand the row to see its members.
  **Ctrl+Shift+G** ungroups and restores individual editing without undoing the transforms.
  **Ctrl+L** focuses the page number.
- Search, zoom, and quick scrolling, even through large drawing sets.
- PDFs with detected digital signatures open read-only to protect signed content.
  The Windows signing preview creates/imports encrypted `.pfx` digital IDs, places
  multi-page signature drafts, and certifies a new PDF copy. Optional remembered
  passwords use Windows credential storage. Verification separates signature
  integrity from current-time Windows certificate checks. Offline/cache misses
  remain indeterminate. See [scope and limitations](docs/SIGNATURES.md).
- At 20% zoom or further out, select pages (Ctrl-click for separate pages,
  Shift-click for a range), then right-click and choose **Extract to new PDF…**.
  The new file includes unsaved markups and the pages' current rotations;
  the original stays open and unchanged.
- One `.exe`: nothing to install, no account, no extra files. It updates
  itself from this repo's releases.

## Download

Get `kinetic-pdf.exe` from
[Releases](https://github.com/c0deZ3R0/kinetic-pdf/releases/latest) and run it.
It isn't code-signed yet, so Windows may warn the first time.

## Build

Needs [Rust](https://rustup.rs) and the Visual Studio C++ build tools.

```
powershell -ExecutionPolicy Bypass -File get-pdfium.ps1
cargo run --release
```

How it works, releasing, and benchmarks: [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## Assistant access and demos

Optional local MCP access lets a connected assistant inspect and control the
app. Enable it per window in Settings; document content read by the assistant
may be sent to its AI provider. Commands, safe retries, replayable demo scripts,
and experimental markup proposals are described in
[docs/AUTOMATION.md](docs/AUTOMATION.md).

## Licence

MIT or Apache-2.0, at your option. Kinetic PDF sends no telemetry; see the
[privacy policy](PRIVACY.md). Third-party licences are in
[assets/THIRD-PARTY-NOTICES.txt](assets/THIRD-PARTY-NOTICES.txt).

Built on [pdfium](https://pdfium.googlesource.com/pdfium/) and
[egui](https://github.com/emilk/egui). Portions of this software are copyright ©
1996-2002, 2006 The FreeType Project (www.freetype.org). All rights reserved.
This software is based in part on the work of the Independent JPEG Group.
