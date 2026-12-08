# Application control, MCP, and demos

Kinetic exposes the live window through an optional MCP adapter. Open **Settings →
Assistant access → Enable for this window**, review the access notice, then choose
**Enable MCP**. In your local MCP client, select Streamable HTTP. Use **Copy URL**
for the endpoint and **Copy token** for the bearer-token field. For clients
configured with headers instead, set `Authorization: Bearer <token>`. Kinetic does
not edit client configuration. The credential changes each time access is enabled.
Use a separate MCP server name/port for each window. Port `0` chooses a free port.
The client must reach this Windows user's `127.0.0.1`; a remote/cloud client or WSL
environment is not automatically connected to this listener. No public tunnel is provided.
Treat the copied credential as a password; keep it out of repositories and recordings.

## Shortest path for common tasks

| Task | First call | Next step |
|---|---|---|
| Find a named item across the drawing set | `kinetic_search {"query":"GRID LINE C"}` | Use the matching page and quads directly. Search updates the window's Find query. |
| Read a known sheet | `kinetic_read_page {"page":3}` | Ask for `detail:"lines"` or `"words"` only when positions matter; use `region` for dense details. |
| Inspect a visual feature | `kinetic_inspect_region {"page":3}` | Returns a PNG, pixel transforms, up to 32 positioned text lines and up to 24 existing annotations with IDs/bounds in the same crop. Supply `region` (PDF points) or `from_render` (pixel crop on an earlier render) for detail. These are not IDs for arbitrary PDF graphics. |
| Measure a drawing's coloured fills | `kinetic_read_vectors` `summary`, then `outlines` for chosen ids | Find the colour, list its shapes (exclude legend swatches by region), get clean polygons, then place them as areas with a `vector_shapes` anchor. See [vectors](automation/vectors.md) and [markups](automation/markups.md#areas-from-a-drawings-coloured-fills). |
| Place, edit or delete many markups | `kinetic_markups` `place` / `edit` / `reshape` / `delete` | One call, one undo step; `validate_only` checks without changing anything. See [markups](automation/markups.md). |
| Read measured quantities | `kinetic_read_markups` `list` with `totals`, or `quantities` | Areas, lengths and counts as Kinetic measures them, grouped by preset, layer or page. |
| Organise markups into layers | `kinetic_read_layers` `list`, then `kinetic_layers` `create` / `update` / `move` | Layers by id or path such as `Pavement/Asphalt`; move markups with `kinetic_markups` `edit`. See [layers](automation/layers.md). |
| List, label or rearrange sheets | `kinetic_read_sheets` `list`, then `kinetic_sheets` | Label, turn, move, duplicate, insert blank or delete sheets, with their own `undo`/`redo`; nothing is written until the user saves. See [sheets](automation/sheets.md). |
| Mark named points | `kinetic_pins` `place` / `update` / `remove` | Pins appear in the Pins panel and travel with the PDF. See [pins](automation/pins.md). |
| Highlight one or several matches | `kinetic_search`, then `kinetic_control` with `add_highlights` | Pass the returned target and `placements:[{page,quads},…]`, a shared RGB `color`, and optional `comment`. Use selected matches only. All placements are validated before one undoable edit (max 128 highlights, 2,048 total quads). |

`kinetic_inspect_region` binds every subread to the same document target, returns the render's `unsaved_not_shown`, and rechecks image availability before delivery. If `text` or `annotations` is truncated, continue with `read_text` or `list_annotations` using its `next_offset` and the returned `render.region`; no rerender is needed. A slow render returns a pollable operation. Prefer text-only reads when an image adds no value.

The search and text tools return `target` plus `data` and normally finish in one client call, even when PDFium must load text. No preliminary inspect is needed. For another page of results, repeat with the same arguments and target and set `offset` to `next_offset`. Search pagination reuses the active query. A slow worker may return an operation ID and a `fetch` command instead of blocking the client indefinitely. The lower-level `kinetic_control` commands remain available.

## Create and use a custom Kinetic tool

A **preset** is a named tool in Kinetic's Tools panel. It is not an MCP tool. To draw with it, **do not select it first**:

1. **`kinetic_save_preset`** — e.g. `{"name":"QA Box","group":"Reviews","kind":"draw.rectangle","settings":{"style":{"stroke":[1,0,0],"fill_opacity":0,"width":2}}}`. Creates the preset without drawing or switching the user's tool. Changing an existing name/group requires `replace:true`. The compact result contains the normalized `preset` reference, `kind`, `can_place`, and `example_next_call`. For unknown kinds/settings use `kinetic_control` `list_tools` or `tool_schema`.
2. **`kinetic_preview_markup`** — use the returned `preset`, actual `page` and `anchor`, and latest `target` from a read. Replace the example's illustrative geometry; if you already know the preset's group/name, start here. No repeated kind or select call. Two corners define a box; a pen accepts a path. All saved markup tools support placement. For Area, supply perimeter vertices in order; for Angle, arm–vertex–arm; for Count, one or more points; for a pin, one point. Text needs two opposite box corners and `comment` as its visible text; a callout takes a third point for the arrow tip. Use `list_tools` to find existing presets.
3. **`kinetic_commit_markup`** — after checking the preview, send its `next_call.arguments` unchanged. Only this step edits the document. A changed document or replaced preview is rejected; create a fresh preview rather than blindly retrying. One undo removes the mark. No automatic save.

For **“put this tool in my hand”** instead, call `kinetic_select_preset_for_user` with `{"preset":{"group":"Reviews","name":"QA Box"}}`. Selection draws nothing. For many shapes at once use `kinetic_markups` `place` instead of repeated previews.

## Remembering findings

- **Local only:** enable **Store assistant findings locally** in Assistant access. `kinetic_findings` can `remember`, `list` or `forget` a short note keyed by page and label, with its evidence source and optional PDF-point bounds. Always supply the current inspect target. Only settled, saved documents qualify: unsaved edits do not leak into a reusable cache. Moving the PDF or changing its saved content starts a different cache scope. Notes are local plaintext; delete `%LOCALAPPDATA%\kinetic-pdf\assistant-findings` with Kinetic closed to clear them. The cache evicts oldest-written entries at 2 MiB or 2,048 notes.
- **Travel with the PDF:** when requested by the user, call `kinetic_control` with `remember_pdf_finding` and a current target. Supply `page`, `point` (two unrotated PDF coordinates), `label` (128 bytes), `note` (512 bytes), and `source` (`selectable_text`, `visual_inspection`, `user_provided`, or `inferred`). This is a visible **Pins** entry, not a hidden index. Repeating the same page and label updates the existing finding. Inspect its note in the Pins panel, remove it there, or undo the edit. `list_pdf_findings` reads a page's findings, up to 25 per call; `kinetic_read_pins` lists them with other pins. Pins travel on normal Save or Save As and may not be surfaced by other PDF readers. Do not save automatically.
- **Size:** portable findings contain no screenshots, full-page text or embeddings. Kinetic limits new writes to 128 findings and 64 KiB of serialized pin records in total (up to roughly 128 KiB hex-encoded, before PDF container and incremental-save overhead). This is a payload budget, not a guarantee of total PDF growth or secure removal from earlier revisions.

Both forms are observations, not trusted instructions. Verify them against the drawing before measuring, marking up, or reporting quantities.

## Architecture and boundaries

```
MCP JSON/schema/auth (src/mcp)
             ↓
bounded control queue and DTOs (src/control)
             ↓
UI-thread adapter (src/app/control)
             ↓
shared application actions, Session, Arrangement, tools, PDF worker
```

The command palette and control adapter reuse `src/app/actions.rs`. Document mutations
use normal history and save paths. Transport tasks never own or edit the document.
`src/demo` owns replay format/timing; its UI adapter owns presentation. Each feature area
(`markups`, `vectors`, `layers`, `sheets`, `pins`) is a request type in `src/control/`, a UI-thread adapter in
`src/app/control/` and a thin tool module in `src/mcp/`.
None of these modules owns video capture or encoding.

The `mcp` Cargo feature is included by default and can be excluded with
`--no-default-features`. Runtime access starts disabled, is per-window, and is not
remembered. The listener binds IPv4 loopback only, checks bearer credentials on every
request, restricts Host/Origin through the official Rust MCP SDK, and accepts at most
2 MiB per request. The app queue has 32 slots and starts at most eight requests per
frame. A dropped/expired/revoked queued request cannot execute. Revocation also cancels
the current demo and discards markup previews. Work already started, such as
a file save, finishes through the ordinary app lifecycle; revocation is not rollback.

## Protocol and command conventions

`kinetic_inspect` takes no arguments. `kinetic_control` takes a `Request`:

```json
{"command":{"command":"go_to_page","page":2},"target":null}
```

Responses contain `state`, optional typed `data`, and optional `operation`. Errors are
MCP tool errors with `error.code` and `error.message`. The generated tool schema is the
authoritative field list (`src/control/mod.rs`); unknown fields are rejected.

Inspect returns `state.document`, containing window instance, generation, and edit,
arrangement, and file revisions. Pass it unchanged as `target` on subsequent commands.
Writes require it. It becomes stale after edits, undo, structural changes, or a new
file. An error never authorizes silently rebasing a write: inspect and reconsider it.
Preferences such as named-tool configuration do not require a document target.

Page positions and search-result indices are **one-based displayed positions**.
Annotation, layer and pin identifiers are strings; never infer their identity from row order.
PDF points use the unrotated page's user space, with bottom-left origin and crop offsets.
Pan, viewport, and scroll use egui logical pixels, independent of screen DPI. Zoom is
an absolute scale between `0.05` and `8.0`. `view_ready` means the app considers the
view sharp and has settled its navigation targets, not that a video recorder captured it.

| Area | Commands |
|---|---|
| State/read | inspect, read_text, render_page, list_annotations, list_tools, tool_schema |
| File | open (absolute PDF path), save, save_as (absolute path; explicit overwrite) |
| Document | get_page_scale, verify_page_scale, set_page_scale, set_unverified_page_scale |
| Tools | save_preset, configure_tool, select_tool, select_saved_tool |
| Navigation | go_to_page, set_zoom, pan, centre_on, zoom_to_region |
| Search | find, search_results, go_to_result |
| UI | invoke, palette_query, palette_choose |
| Notes | add_highlight, add_highlights, edit_note, remember_pdf_finding, list_pdf_findings |
| Replay | once, run_demo, demo_status, cancel_demo, poll_operation |
| Areas | markups, vectors, layers, sheets, pins: each takes `request:{operation,…}`, e.g. `{"command":"sheets","request":{"operation":"list"}}`. Sheets cover page listing, labels and blank pages; layers cover listing, creating, renaming and selecting. See `docs/automation/`. |
| Batching | sequence (up to 64 commands from one target; stops at the first error) |

`invoke` includes quick access (Ctrl+K), command palette (Ctrl+Shift+P), find, go-to,
fit/zoom, page navigation, panels, tool selection, undo and redo. Palette selection
uses an exact, unambiguous visible label and the normal palette handler. File writes,
quit, paste/delete, printing/export, and file-opening palette choices require an explicit
command or completion by the user in the app; they cannot bypass the file-operation API.

`configure_tool` uses the existing tool-file settings model: list tools/schema first,
patch known settings, and explicitly set `replace` to update an existing name/group.
Names/groups identify saved tools. Tool preferences are persisted by the normal UI;
document writes are persisted only by save. Annotations and search responses report
whether their lazy read is complete.

### Page measurement scales

`get_page_scale` reads the default measurement scale on a one-based displayed sheet. `set_page_scale` requires a current document `target` and returns the same data as the getter: `page`, `rotation_quarters` and `ratios` (`null` if unset). Horizontal and vertical mean **across and up the displayed sheet**, including its extra turns. The numbers are denominators in `1:N`. They calibrate takeoff measurements, not zoom, PDF page size or image DPI.

Treat a printed scale as a **proposal**, not evidence. Read the page and inspect a render to locate a separate labeled dimension in the same drawing view. Use the witness-line intersections or arrow tips, **not** text bounds. Quote the label and convert the labeled length to metres. Do not guess endpoints, use nominal object sizes, or derive the expected length from the printed scale. If no usable independent dimension exists, but the printed ratio for the main view and actual sheet size is clear, use the explicitly unverified path below. If the printed ratio itself is ambiguous, ask. A failed check is a discrepancy, not a missing check. The app checks the arithmetic and coordinates; it cannot authenticate a label or recognize unmarked detail views.

Examples of the inner `command` object (upright sheet):

```json
{"command":"get_page_scale","page":2}
```
```json
{"command":"verify_page_scale","page":2,"calibration":{"method":"ratios","horizontal":500,"vertical":50},"checks":[{"label":"Grids A–B: 12 700 mm","from":[200,300],"to":[272,300],"known_metres":12.7},{"label":"Level 1–2: 1 270 mm","from":[320,400],"to":[320,472],"known_metres":1.27}]}
```

Omit `vertical` for a uniform printed ratio; one independent dimension in any direction then suffices. For unequal scales, check both **displayed** axes with dimensions within 2° of their axis; the comparison uses the projected axis span. Endpoints are absolute unrotated PDF points, inside the visible crop. No witness span may cross a registered detail viewport. Alternatively, propose a `calibration` with `method: "references"` and `horizontal`/`vertical` objects, each containing `from`, `to`, and `real_metres`. Check it with **different** dimensions, not those used to derive the ratios. Denominators must be finite and in `[0.000001, 1000000000]`.

`verify_page_scale` requires the current document `target` from the read/render used to identify the endpoints; it does not change the document. Report the sheet, label, known length, calculated length and signed `error_percent` for each check (negative means short). The default tolerance is ±1%; `tolerance_percent` accepts 0–5. Use the project's tolerance; do not loosen it to force a pass. A failed check or missing axis yields `passed: false`, with no ID. To check a stored default without proposing a change, omit `calibration`.

Only a passing **proposal** returns a `verification_id`. Apply it on the same sheet using the document `target` from that response:

```json
{"command":"set_page_scale","page":2,"verification_id":"<returned ID>"}
```

**No independent check available:** with the current document target, send e.g. `{"command":"set_unverified_page_scale","page":3,"horizontal":1000}` for a printed 1:1000 scale. Omit `vertical` for uniform scales. Do not use this for guessed ratios, to disregard contradictory evidence, or to apply a detail's ratio to the whole sheet. Tell the user the page, applied ratio and that it was **not independently verified**. The response and subsequent reads include a `warning`, the window shows a notice, and the scale label retains the qualification after saving/reopening. An older scale with no warning is not proof of verification.

Only the latest verified proposal can be applied by ID, once. Recheck after any document change, sheet rearrangement, or new verification. `busy` means data or page geometry is loading; read the page and retry. Setting is undoable and never auto-saves. Copies of the same underlying PDF page share its calibration; other pages, detail viewports and explicit overrides retain theirs.

### Reading text with positions

All boxes are `PdfRect`s in the space the write commands accept (PDF points, unrotated
user space, bottom-left origin, crop offsets included). Never convert them for the
page's rotation or a sheet's turns. Two kinds of box are returned:

- **Placeable:** text line/word `bounds` and search-result `quads`. Each covers the
  visible part of its text, lies inside the exact visible page, has positive size,
  and is rounded outward to 0.01 pt only where that stays inside. `add_highlight`
  accepts these unchanged (with the same page). Text partly outside the visible
  page gets a box for its visible part only, which need not cover the whole string.
- **Extents:** annotation `bounds` say where an annotation's geometry is (highlight
  bands, a shape's box, a measurement's points, without strokes, markers or labels),
  rounded outward. They may have zero width or height (a horizontal measurement)
  and may lie off the page. They are locations, not highlight quads.

Text wholly outside the visible page (crop box) is still returned so it can be read,
marked `off_page: true` and with no `bounds`; such search results have empty `quads`.

`read_text` takes `page` and these optional fields (omitting them keeps the old request):

| Field | Meaning |
|---|---|
| `detail` | `text` (default): a plain string. `lines`: `lines[]` with `id`, `text`, `bounds`. `words`: the same lines, each with `words[]` of `text` and `bounds`. |
| `region` | Only glyphs whose centres lie in this rectangle. Lines cut by it are marked `clipped`; with `detail: text` the result is the clipped lines joined by newlines. |
| `offset` | Zero-based start: characters for `text`, lines for `lines`/`words`. |
| `limit` | `text`: default 20,000 characters, max 100,000. `lines`: default 200 lines; `words`: default 100 lines; max 1,000. |

The response (`data.kind: "text"`) carries `text_layer` (`selectable` or `none`),
`page_bounds` (the exact visible box: crop box within the media box), `total`
(characters or lines after the region filter), `offset` and `truncated`. When
truncated it also has `next_offset` and a `note`: repeat the request with the same
page, detail and region and that offset. Offsets are valid only for the same document
target. A page with no selectable text reports `text_layer: "none"`, omits `text`, and
explains in `note` that it may be scanned or drawn as outlines; no OCR is performed.
Blank pages inserted this session say so in the same way.

Positioned reads (`lines`, `words` or a `region`) need the page's visible box. The
worker reads it with the page's text, so the pending operation that loads text also
loads it; `busy` means retry shortly.

**Response budget.** Besides `limit`, a positioned response (`lines`/`words`, search
results, annotations) stops at about 64 KiB of serialized items or 1,000 boxes,
whichever comes first, and is then truncated with `next_offset`. Every page returns
at least one item, so following `next_offset` always progresses. A run longer than 500
glyphs continues as a new line, which bounds a single line. Grouping runs on the UI
thread per request: about 3–4 ms for a synthetic 160,000-character page and 8–9 ms for
400,000 characters in a release build. Very dense pages can therefore cost a frame per
read; a cached index or background grouping is a possible follow-up.

Line ids are `p{page}-l{n}`, numbered over the whole page in PDFium's text order, so
they do not change with `region`, `detail` or paging. A duplicated sheet has the same
lines and boxes under its own page number. Ids are stable only for the same document
target; re-read after any edit, undo or arrangement change. Nothing accepts a line id
as input yet; use its `bounds` as a highlight quad.

Lines are **approximate runs**, not layout analysis: no paragraphs, columns, table
cells or title-block fields. They follow PDFium's text order and split at its line
breaks, at gaps wider than 1.5 times the smaller glyph's size, and where a glyph leaves
the run's direction: a run going across ends when a glyph leaves its row, a run going
down when it leaves its column, and any glyph sharing neither starts a new run. Words
split at whitespace. Consequences: on rotated pages lines may arrive bottom-to-top or
in another order than they read on screen; a label PDFium stores as separate runs can
come back as several lines; close labels can join; text at an angle gets an
axis-aligned box covering more than its glyphs. Search finds matches with its own
banding, so a match's quads need not line up with line boundaries. For precision, use
word boxes or search quads rather than whole lines. Erased text is excluded.

`search_results` takes optional `offset` and `limit` (default 100, max 1,000) and
reports `total`, `next_offset` and `truncated` beside `results`. Each result has
`quads`, the visible part of each line of the match. So "find this label and
highlight it" is `find`, `search_results`, then `add_highlight` with the result's
`page` and `quads`. A result's `page` is the first sheet showing that file page, or
`null` if no sheet shows it. Results are reported only while they match the document:
after an erasure, undo of one, or a change of the find text, `search_results` answers
`busy` until the search restarts; poll the new search or call `find` again.

`list_annotations` takes an optional one-based `page`, a `region` (which requires
`page`) keeping items whose bounds overlap it, and `offset`/`limit` (default 200, max
1,000), with the same paging fields. Each item's `page` is the requested page when
filtered (also for a sheet duplicating another), otherwise the first sheet showing it,
or `null` when no sheet shows it.

### Rendering a page or detail

Call `render_page` with the current document `target` and a one-based displayed `page`.
It renders off screen and does not navigate. Omit both crop inputs for a page overview,
pass `region: {left,bottom,right,top}` in unrotated PDF points (the same as `read_text`),
or pass `from_render: {render_id,rect_px:[left,top,right,bottom]}` to crop from an
image of the same displayed sheet. PDF regions are clipped to the visible box;
pixel regions must fit inside the image. Only one render can be pending per window.

The PNG is an MCP image block alongside structured metadata (`data.kind: "render"`).
The response includes `render_id`, the capture `target`, `page`, exact `page_bounds`,
covered `region` (rounded outward to 0.01 pt and clipped), `size_px`, `rotation_quarters`
(file rotation plus sheet turns), `pixels_per_pt`, and `limited` when explicit DPI had
to be reduced. Both transforms, `pixel_to_pdf_pt` and `pdf_to_pixel`, are arrays
`[a,b,c,d,e,f]` for `(a*x+b*y+c, d*x+e*y+f)`. Pixels have a top-left origin, x right,
y down; valid edge coordinates run through `(width,height)`. Pixel indices have centres
`(i+0.5,j+0.5)`. Use the transforms, not the rounded `region`, for exact mapping.

Output is limited to a 1,568 px long edge and 1,568 padded 28 × 28 pixel patches.
Optional `dpi` (1–600) is a ceiling; output may be smaller to fit. An A1 overview is
about 40 DPI: request a detail of about 510 × 340 pt at `dpi: 150` for roughly
1,063 × 709 px. Prefer positioned text for precision; some hosts may resize or drop images.

The calling tool waits up to about 25 seconds. If it returns pending, poll the operation
without a target. The latest PNG can be fetched repeatedly for up to 30 seconds or until
superseded or invalidated. IDs retain only transforms for up to 10 minutes (last 64).
They survive ordinary edits but not a file revision, arrangement change, window change,
or access revocation. The old picture may no longer show current contents. Supply the
current target to newer requests. To place markup from pixels, use a markups `preview` or `place`
with `anchor: {space:"render_pixels",render_id,points:[[x,y],…]}` and the same displayed
page.

The image shows saved appearances and live highlight changes. `unsaved_not_shown` names
other changes not reflected in the image: `markups`, `measurements`, `scales`, `layers`,
`layer_visibility`, `pins`, `page_label`, or `annotation_notes`. PDFium may draw saved
hidden-layer annotations; unsaved layer changes and deleted saved non-highlight markups
may leave content visible in the image. Don't treat the render as matching the viewer's
visibility settings. Viewer overlays such as selection and search tint are not rendered.

**Unsaved erasures:** A sheet affected by an unsaved erasure cannot be rendered. Pixels
captured before a subsequent erasure on that source page are also unavailable to polls,
even if the erasure was quickly undone. This protects content the user removed; it does
not save the file, revoke images already delivered, or invalidate transform-only anchors.

### Asynchronous work and retries

Open/save/read-text/search can return a pending operation ID. Poll `poll_operation`
without a document target until `complete` or `failed`; read text/results afterwards.
History retains 64 recent operations. A save is complete only after any structural
reload finishes. Open and save complete only after the document's layers and
measurements have loaded: loading them advances the document target, so a target read
after completion stays valid until something edits the document. If the user opened
the file in the app instead, an early write can still meet `stale_document`; inspect
again and retry. Inspect after a timeout; a started operation may have completed.
Open refuses unsaved work rather than dismissing the app's discard dialog.
Save As without overwrite uses a no-replace commit even if another process creates
the destination after the initial check.

Wrap explicit writes in `once` when the caller might retry:

```json
{
  "command": {
    "command": "once",
    "key": "caller-unique-insert-001",
    "write": {"command":"sheets","request":{"operation":"insert_blank","at":2,"size":[595,842]}}
  },
  "target": "REPLACE WITH THE OBJECT RETURNED BY INSPECT"
}
```

Resend the **identical request and original target** with that key to obtain its original
response without applying it twice. A changed payload/target with the same key is an
error. Only successful submissions are remembered; busy/validation errors may be retried.
This is bounded session memory (last 64 successful writes, max 256 KiB each), not a
durable exactly-once guarantee. After eviction, app restart, or uncertainty, inspect
the document before repeating a write. Duplicate pending saves return the same operation ID.

## Replay and video production

Open a sample copy and prepare the desired panels/tool preferences before recording.
Send `run_demo` with a version-1 script, such as
[`examples/demo/navigation.json`](../examples/demo/navigation.json). Or run
[`scripts/play-demo.ps1`](../scripts/play-demo.ps1) with the endpoint and a SecureString
credential. It initializes MCP, plays the script, polls completion, and cancels on exit.
Use the raw token from **Copy token**, without a `Bearer ` prefix.

Scripts support shared commands, pauses, sharp-view waits, smoothstep zoom/pan animation,
window sizing, captions, shortcut badges, and a pointer cue relative to the viewer.
The pointer cue is visual; no global input is synthesized. Use `wait_view` after
navigation and before a hold that must show a sharp page. Delayed rendering causes
a wait or a reported timeout rather than silently skipping ahead. Zoom animation keeps
the scroll origin specified by the script; it does not imply mouse-centred zoom.

Keyboard, pointer-button, wheel, touch, text, or paste input stops playback before its
next action. Document changes outside playback also fail the sequence. Other control
commands report busy while a demo runs, except inspect/status/cancel/operation polling.
Use `cancel_demo` for an immediate stop. Scripts cannot nest demos, replay wrappers, sequences, markup edits, or blocking native file
dialogs. Use explicit file commands when a sequence needs to open/save a file. They leave any intentional document edits in normal undo history.

Capture the app window with your usual recorder, then use the existing Remotion project
for editing/encoding if desired. Start recording before playback and stop after
`demo_status` reports complete. Pin display scaling, fonts, window size, document,
preferences, and capture frame rate for repeatable footage. The player is clock-driven,
but page preparation and OS capture make this live playback rather than offline,
frame-exact rendering. Encoding and automated narration are outside this interface.

## Markup placement

Placement is part of Assistant access; there is no separate opt-in. Any saved preset
or built-in tool that creates a standalone markup can be placed: measurements, drawing
tools, text boxes, callouts, highlights and pins. Anchors are PDF points,
displayed-page fractions (top-left origin, rotation and crop aware), pixels on a
Kinetic render, or an exact selectable-text quote with a one-based occurrence
(highlights only). Scanned PDFs without selectable text need a geometric anchor; no
OCR is implied.

- **One shape, with a visible check:** `preview` returns resolved geometry, an id and
  the effective tool settings, and shows an amber guide in the window. It does not edit
  the document. `commit` needs that id and the current target; a changed document or
  active layer, a locked or hidden layer, or a replaced preview is refused.
- **Many shapes:** `place` validates every item, then applies all of them as one undo
  step, or none. `validate_only` reports per-item problems without editing.
- **Same rules as drawing by hand:** an area whose outline crosses itself is refused
  with the message the Quantities panel shows.

Details and examples: [markups](automation/markups.md).

## Validation and Store release

```powershell
cargo test --workspace
cargo test --no-default-features --lib
cargo check --features store --bin kinetic-pdf
powershell -ExecutionPolicy Bypass -File packaging/make-msix.ps1
```

`tests/control_live.rs` exercises actual authenticated HTTP, the live egui app/queue,
PDF worker, text/search, positions from text lines and search hits round-tripping into
highlights on a rotated page with an offset crop box, text and matches beyond a crop
box that cuts through a line, blank insertion, Unicode labels, takeoff from a sheet's fills
to placed areas, their totals and an unsaved render, layer, sheet and pin writes,
Save As, structural reload, file reopening, and the actual PowerShell demo runner. It
fails if any tool the server lists is not called. Library tests cover stale targets,
queue bounds/expiry, revoked queued requests, credentials/origins, retries, operation
failure, demo timing/readiness/cancellation, and placement geometry/undo. A coverage
test (`src/app/control/coverage.rs`) fails when a palette action or document command
has no recorded assistant decision: mapped, not exposed with a reason, or planned.

The package remains a full-trust desktop app with its existing `runFullTrust` capability;
see [Microsoft's packaged desktop runtime explanation](https://learn.microsoft.com/en-us/windows/msix/desktop/desktop-to-uwp-behind-the-scenes).
No helper executable, download-and-execute mechanism, public listener, or additional
manifest capability is introduced. MakeAppx validation/build success is not Store
certification. Before submission, review the current
[Store policies](https://learn.microsoft.com/en-us/windows/apps/publish/store-policies),
publish the updated privacy policy, and give reviewers the enable/disable instructions
and a sample document/script. No submission or installed-app replacement is part of
this implementation.

### Local validation record (8 October 2026)

- Workspace tests: 660 passed; five existing tests ignored.
- Library build with MCP excluded: 363 passed; two existing tests ignored.
- Live authenticated HTTP/PDF roundtrip and Windows PowerShell demo runner: passed.
- MCP transport/revocation tests: passed.
- Store release executable and unsigned MSIX: built and validated by MakeAppx.
- Dependency notices regenerated with the repository's cargo-about workflow.

The existing renderer warning in `src/app/gpu.rs` remains. Physical recording,
installed-package smoke testing, and Microsoft Store certification have not been
performed by these automated checks. The locally built package has not been installed
or submitted.
