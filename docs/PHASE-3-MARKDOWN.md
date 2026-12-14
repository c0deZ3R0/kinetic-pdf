# Phase 3 — Structured document authoring

Plan for [#31](https://github.com/c0deZ3R0/kinetic-pdf/issues/31), issues #42–47. Proposed behaviour, not shipped features.

**Goal:** Paste Markdown into a resizable box or import a report across several pages. Edit the source after reopening. The same source, theme, page settings and fonts should produce the same layout from the desktop and MCP.

## Local review: editing, themes and linked frames

- Select a Markdown frame once to show source in an already open Markdown dock. Double-click for a scrollable source editor on the clicked frame. Ctrl+Enter commits; Esc restores the opening source. The linked story has one editable source, on its first frame.
- **Theme** in the dock: preview Kinetic, Compact, Report or a profile style. Visual edits append explicit overrides; CSS supports body, p, h1–h6, li, blockquote, code, font family/weight/style, point sizes and margins below, unitless line height and six-digit hex colours. Back discards the preview. Apply changes the frame/story or the whole document in one undo step. Saving a named copy/default writes `markdown-themes.json` separately. Every frame carries a snapshot. No live profile lookup while rendering.
- **Flow**: create empty destinations with **Keep empty frame**. Link them in reading order on the same or later sheets. `<!-- pagebreak -->` on its own line skips the rest of a sheet. Use **Continue on new page** or **Add pages until text fits**. Automatic layout never deletes a page or inserts breaks into the source. Unlink leaves the full text in the head. Removing the head promotes its successor. Rearranging pages must preserve every member exactly once in order, or remove the entire story.
- MCP: `kinetic_read_markups` exposes `list_themes`, `markdown_flow` (ordered IDs and overflow) and `list` with `markdown_head`, `markdown_source` and `markdown_theme`. Use `kinetic_markups` `place` with `kind: text.markdown`, `label` as source or empty destination and optional `settings.markdown_theme: {name, css?}`. `edit` updates `markdown_source` on the head. `link_markdown` takes ordered `ids`; `unlink_markdown` and `continue_markdown` take any member `id`. Continuation supports `size: [width,height]`, `margin` in points, `automatic` and `validate_only`. `apply_theme` takes `ids` or `document: true`; `save_theme` explicitly changes the user library. No operation saves a PDF implicitly.
- The planner accepts up to 256 ordered frames. Continuation uses plain pages with a uniform margin (48 pt by default), not arbitrary templates. Native pipe tables, standalone `.md` import and single-call report generation are separate tasks. For #44: move rows that fit a fresh frame whole; if a row exceeds one usable frame, consume complete lines per cell, record each cell’s next line, leave finished cells blank, repeat only the header, and stop with overflow if no cell advances. Never split the Markdown source.

## Implementation order and review checkpoints

1. **#42 — Prove native output first.** Parse a small fixture with a maintained Rust CommonMark parser (evaluate `pulldown-cmark` with source offsets). Map blocks to `crates/text-layout` lines and runs. Draw the same layout in egui and on a real PDF page. Before building an editor, select, copy and search the saved text in Kinetic and an external reader. Change one word, save twice and verify the old word is gone and unchanged words occur only once.
2. **#43 — Editable Markdown box.** Add a distinct Markdown tool, not automatic interpretation of existing text boxes. Drag a frame, edit source in a dedicated editor with live page preview, double-click to reopen. Show overflow at the lower edge; resizing reflows without shrinking type. Commit through session commands; Cancel discards the draft. Add MCP source read/write by object ID. Review a rotated, cropped sheet through edit, undo, redo and reopen.
3. **#46 — Named themes.** Resolve a small CSS subset to native styles before building tables and pagination. Start with body, headings, lists, quotes and code. Add table styles in #44 and page margins in #45. Report missing fonts and test fallback.
4. **#44 — Tables.** Enable pipe tables with left/centre/right alignment. Compute column widths before wrapping cells; row height follows the tallest cell plus padding. Paint borders and header fills separately from text. Return legal breaks and per-cell continuation positions. Test escaped pipes, empty cells, long tokens, uneven rows, very narrow frames and PDF extraction order.
5. **#45 — File import and pagination.** Preview a UTF-8 `.md` file with page size, margins, destination and page count before applying. Keep headings with the following line where possible, repeat table headers and split oversized rows without repeating body text. Validate all pages before insertion. Review a multi-page report with a long table and undo the whole import.
6. **#47 — MCP generation.** Route Markdown, destination, theme and pagination settings through the same planner as import. Support validation without mutation. Return page numbers, editable IDs and warnings with source locations. Reject stale destinations, locked targets and invalid settings before applying. Never save automatically. Compare UI and MCP page plans on the same fixture.

**Review stops:** one searchable page (#42), one editable box (#43), one styled box (#46), a paginated schedule (#44–45), then a themed report generated both ways (#47). Keep ordinary text tools and documents unaffected throughout.

## Theme editor constraints (#46)

- **No permanent UI expansion.** One compact Theme menu in the Markdown pane only. Open Edit theme on demand in the same pane, with Back to source. No main toolbar button, Details controls or extra dock. Keep advanced CSS behind a separate view, not alongside the visual controls.
- **Stable documents.** User defaults seed new documents. Save a snapshot with the document; later profile edits must not silently reflow existing PDFs. Apply document or frame overrides explicitly. No browser, script execution, remote assets or CSS imports.
- **No work on the viewing path.** Ordinary PDFs must not initialise the theme editor or parse styles. Compile CSS only when it changes. Coalesce preview edits, invalidate only affected layouts, and reuse layout on pan and zoom. Colour-only changes must not rewrap text.
- **Release check.** Compare ordinary and styled documents before and after on the same hardware. Record median and p95 frame times for scrolling and zooming, typing latency and peak memory. Investigate any repeatable regression before shipping; verify no parser or reflow calls during steady-state navigation.

## Decisions to prove before expanding scope

- **PDF ownership (#42):** prototype a uniquely identified page-content segment with a private, versioned source record. Test reliable replacement and deletion without touching unrelated streams, fonts, annotations or external edits. Avoid drawing a second visible copy in an annotation appearance. Verify the viewer can hide the previous rendering while editing. If ownership cannot be verified after an external edit, preserve the PDF content and warn rather than overwriting it.
- **Source ownership (#43–45):** a standalone frame or the first frame of an ordered chain owns its source. Continuations reference the head by stable markup ID and ordinal. Source, frame bounds and sheet identity reconstruct the transient flow after reopening. Editing a report should preview changed page count before replacing generated content. Never remove sheets containing unrelated user edits. Prove the behaviour for duplicated, moved and deleted sheets before enabling report reflow.
- **Undo and save (#45):** `src/session.rs` and `src/arrange.rs` have separate histories. Prototype coordinated apply/undo/redo for sheet insertion plus content before exposing import. Test failed validation, cancellation, save/reopen, failed replacement and edits during save. Do not promise atomicity by applying two unrelated commands.
- **Performance:** parse only on source changes. Cache layout by source revision, width, theme and font metrics, not zoom. Paint visible fragments only. Keep long imports off the UI thread, discard stale results and keep PDFium worker-owned. Measure typing latency, first layout, peak memory and 10%–800% zoom in release on short and 100-page fixtures. Compare against the same machine and display settings before and after; include ordinary non-Markdown PDFs.

## Proposed first-release boundaries

- Start with fixed boxes on existing sheets and file import into a new document. Add insertion into an existing document once coordinated undo is proven. Keep saving explicit in both paths.
- Keep the editor source-first, not a second rich-text editor. No remote assets, executable content, live external file synchronisation, arbitrary CSS, merged table cells or automatic restyling when a saved theme changes.
- Dynamic fields, page numbering, templates and master pages stay in Phase 4 (#48–50).

## First subset (#42)

Use CommonMark block and inline rules for the following constructs. Preserve the original UTF-8 source separately from display text; never reconstruct it from positioned lines.

| Source | Native output |
| --- | --- |
| `#` through `######` headings and Setext headings | Heading level retained for theme selection |
| Paragraphs | Soft breaks become spaces; explicit hard breaks start a new line in the same paragraph |
| Emphasis, strong emphasis, nested combinations | Styled runs, preserving surrounding formatting |
| Ordered and unordered lists | Hanging markers, nesting depth and ordered start number; restart numbering for each list |
| Block quotes | Indented blocks that keep their inner paragraph structure |
| Inline, fenced and indented code | Monospaced text, literal punctuation and preserved code indentation; wrap long lines without losing characters |

No HTML renderer, script execution, file reads or network requests from document content. Show raw HTML as literal text. Show link labels as text and image descriptions as placeholders, with no active actions or asset resolution. Unknown extensions remain readable as text. Report unsupported constructs with source ranges where possible. Keep pipe tables readable until the table layout in #44 is available.

## Shared layout boundary

- Parse into blocks and inline spans before resolving fonts, colours or margins. Keep source ranges on blocks so the editor, overflow warnings and pagination can refer back to source.
- Resolve styles into native runs. Existing `TextBox.flow` applies to a whole box, so a mixed document needs block-local flow. Do not apply list markers or indentation to unrelated paragraphs.
- Use the same measured lines for preview and PDF output. Verify selectable text by extracting it from saved pages, not just by comparing screenshots. A raster preview or annotation appearance alone is not evidence of selectable page text.
- In a fixed box (#43), report overflow without deleting source. For import (#45) and MCP (#47), paginate at line and row boundaries, splitting oversized rows with continued cells. Require progress on every page or return a layout error before editing.
- Theme changes (#46) invalidate layout, not source. UI and MCP must use the same validation and layout, with explicit saving.

## First regression fixture

```markdown
# Site notes

A **bold and *emphasised*** phrase with `literal *stars*`.

3. First item
4. Second item

> Check the north elevation.

Plain paragraph after the list and quote.

![Plan](https://example.invalid/plan.png)

<script>do_not_run()</script>
```

Assert numbering starts at 3, indentation and emphasis do not leak, the image has a visible placeholder, HTML stays inert, and all supported text survives wrapping and PDF extraction in reading order.
