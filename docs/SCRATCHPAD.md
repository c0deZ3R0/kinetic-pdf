# Scratchpad and live drawing frames

- In single-column view, middle-drag to pan. Draw anywhere on the gray canvas, including between pages and below the last sheet. Middle-drag to extend the canvas in any direction. The ordinary page gap stays the same. Work started in a gap belongs to the sheet above it. Artwork crossing into another row continues behind that row’s paper, without printing on it. At 20% and below, Select sorts sheets. Scratchpad marks, live views and Markdown embeds remain visible. Choose a drawing tool to draw instead of sorting.
- **View → Show sheets side by side** hides the scratchpad without deleting it. Each markup remains attached to its original sheet. Paper dimensions do not change. Fully off-paper annotations are hidden, non-printing and excluded from the generated Markdown search layer. Straddling marks use the normal PDF page clip. **This is not redaction:** a reader can still inspect the original data.
- Draw an axis-aligned rectangle around a detail. Right-click its border with Select, choose **Define or place drawing frame…**, enter a name and click **Define frame**. Draw a second rectangle, open the same menu and click the source name. You can also use **Tools → Drawing frames…** with a rectangle selected. The view fits inside that rectangle. Resize, rotate and move the resulting clip independently. Repeat for multiple views. Use **Detach snapshot** for a static copy.
- Frame captures use the source rectangle's PDF-space bounds and include visible editable geometry, pictures and text. The source outline and linked projections are excluded to prevent cycles. A local annotation stays separate from the captured source unless drawn inside the actual source region. Source changes refresh asynchronously after the gesture; wait for refresh before saving or printing. The current limits are 32 named frames and 64 MiB of captured artwork.
- To embed a view, put `![[#frame=Courtyard]]` in a Markdown paragraph of its own. `![[Drawing.pdf#frame=Courtyard]]` also uses the current document only. There is no external file access. Renames retain old names as aliases. Unresolved names are marked in the viewer; a missing source is not a valid snapshot.

## Reports

Use **File → Import Markdown…** in an editable document. Select a UTF-8 file of up to 100,000 bytes, insertion position (zero prepends), page dimensions, margin and named style. The dialog previews source and page count. Insert creates one editable story on up to 256 new sheets, with one undo step. No PDF is saved automatically.

Pipe tables support alignment, wrapping, padding, native rules, shaded headers and `th` / `td` CSS typography. Headers repeat when the table continues. Rows which fit a fresh frame move intact; oversized rows continue at complete lines per cell. A standalone `<!-- pagebreak -->` advances to the next sheet. The same engine handles linked columns, imported documents and MCP reports.

## MCP

- `kinetic_read_workspace` → `preferences` reports `scratchpad`. Set `side_by_side` via `kinetic_workspace` → `set_layout`. There is no separate scratchpad switch.
- `kinetic_markups` → `place` / `reshape` accepts explicit `scratchpad_points` in PDF coordinates relative to any edge of the indicated sheet. Ordinary `pdf_points` stays paper-only. MCP bounds extreme coordinates to protect numeric precision.
- `kinetic_read_markups` → `drawing_frames` returns `names`, `views`, `missing` and `ready`. Wait for `ready` before placement or publication. `kinetic_markups` → `define_frame` takes a rectangle `id` and `name`; `place_frame` takes a different destination rectangle `id` and the source `name`; `detach_frame` takes the view ID. Use `validate_only` for dry runs.
- `kinetic_markups` → `markdown_report` takes `source`, optional `after`, `size`, `margin`, `theme`, `css`, `validate_only`. It appends by default and returns displayed sheet numbers, warnings and (after insertion) editable IDs. Saving is separate.
