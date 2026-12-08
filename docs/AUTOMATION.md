# Application control, MCP, and demos

Kinetic exposes the live window through an optional MCP adapter. Enable **Settings →
Assistant access → Enable for this window**, then copy its Codex connection settings
into your local Codex `config.toml`. The credential changes each time access is enabled.
Use a separate MCP server name/port for each window. Port `0` chooses a free port.
The app does not edit your Codex configuration.

The copied configuration uses Streamable HTTP with an Authorization header, supported
by [Codex's MCP configuration](https://learn.chatgpt.com/docs/extend/mcp?surface=cli).
The client must reach this Windows user's `127.0.0.1`; a remote/cloud client or WSL
environment is not automatically connected to this listener. No public tunnel is provided.
Treat the copied credential as a password; keep it out of repositories and recordings.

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
`src/demo` owns replay format/timing; its UI adapter owns presentation. `src/experiment`
owns experimental placement resolution; its UI adapter owns proposals and commits.
None of these modules owns video capture or encoding.

The `mcp` Cargo feature is included by default and can be excluded with
`--no-default-features`. Runtime access starts disabled, is per-window, and is not
remembered. The listener binds IPv4 loopback only, checks bearer credentials on every
request, restricts Host/Origin through the official Rust MCP SDK, and accepts at most
2 MiB per request. The app queue has 32 slots and starts at most eight requests per
frame. A dropped/expired/revoked queued request cannot execute. Revocation also cancels
the current demo and discards experimental proposals. Work already started, such as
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
Annotation/layer identifiers are strings; never infer their identity from row order.
PDF points use the unrotated page's user space, with bottom-left origin and crop offsets.
Pan, viewport, and scroll use egui logical pixels, independent of screen DPI. Zoom is
an absolute scale between `0.05` and `8.0`. `view_ready` means the app considers the
view sharp and has settled its navigation targets, not that a video recorder captured it.

| Area | Commands |
|---|---|
| State/read | inspect, list_pages, read_text, render_page, list_annotations, list_layers, list_tools, tool_schema |
| File | open (absolute PDF path), save, save_as (absolute path; explicit overwrite) |
| Document | set_page_label, insert_blank_page, create_layer, rename_layer, select_layer |
| Tools | configure_tool, select_tool, select_saved_tool |
| Navigation | go_to_page, set_zoom, pan, centre_on, zoom_to_region |
| Search | find, search_results, go_to_result |
| UI | invoke, palette_query, palette_choose |
| Notes | add_highlight, edit_note |
| Replay | once, run_demo, demo_status, cancel_demo, poll_operation |
| Experiments | experiment (requires separate local Settings opt-in) |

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
current target to newer requests. To propose markup from pixels, use experiment preview
with `anchor: {space:"render_pixels",render_id,points:[[x,y],…]}` and the same displayed
page. The existing local experimental opt-in and preview/commit checks still apply.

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
    "write": {"command":"insert_blank_page","at":2,"size":[595,842]}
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
Use the token value from the copied settings, without the `Bearer ` prefix.

Scripts support shared commands, pauses, sharp-view waits, smoothstep zoom/pan animation,
window sizing, captions, shortcut badges, and a pointer cue relative to the viewer.
The pointer cue is visual; no global input is synthesized. Use `wait_view` after
navigation and before a hold that must show a sharp page. Delayed rendering causes
a wait or a reported timeout rather than silently skipping ahead. Zoom animation keeps
the scroll origin specified by the script; it does not imply mouse-centred zoom.

Keyboard, pointer-button, wheel, touch, text, or paste input stops playback before its
next action. Document changes outside playback also fail the sequence. Other control
commands report busy while a demo runs, except inspect/status/cancel/operation polling.
Use `cancel_demo` for an immediate stop. Scripts cannot nest demos, replay wrappers, experiments, or blocking native file
dialogs. Use explicit file commands when a sequence needs to open/save a file. They leave any intentional document edits in normal undo history.

Capture the app window with your usual recorder, then use the existing Remotion project
for editing/encoding if desired. Start recording before playback and stop after
`demo_status` reports complete. Pin display scaling, fonts, window size, document,
preferences, and capture frame rate for repeatable footage. The player is clock-driven,
but page preparation and OS capture make this live playback rather than offline,
frame-exact rendering. Encoding and automated narration are outside this interface.

## Experimental markup placement

Enable **Allow experimental markup proposals for this window** locally. Version 1
supports drawing tools (pen, rectangle, ellipse, line, arrow) and highlights. Preview
accepts PDF points, displayed-page fractions (top-left origin, rotation/crop aware), or
an exact selectable-text quote and one-based occurrence (highlights only). Scanned PDFs
without selectable text need a geometric anchor; no OCR is implied.

Preview returns resolved geometry, an ID, and a snapshot of effective tool settings,
and displays an amber placement guide. It does not edit the document. The guide shows
placement bounds/path rather than the final styled appearance. A saved tool may supply
the proposal's configuration. Commit requires the exact preview ID and a current
document target; changed document/active layer, locked/hidden layer, invalid extent,
or a replaced/discarded proposal is rejected. A successful commit consumes the proposal,
uses normal Session history, and can be saved/undone. Discard abandons it.

Keep this API experimental while testing real drawings: compare coordinate approaches,
text accuracy, rotations/crop boxes, scanned/vector pages, zoom/DPI, preset/layer behaviour,
undo/redo, and saved appearance in other viewers. Do not build a permanent public markup
contract on the version-1 proposal format. Measurement/text-box automation and automatic
semantic placement are intentionally open future experiments.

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
box that cuts through a line, blank insertion, Unicode labels,
Save As, structural reload, file reopening, and the actual PowerShell demo runner. Library tests cover stale targets,
queue bounds/expiry, revoked queued requests, credentials/origins, retries, operation
failure, demo timing/readiness/cancellation, and experimental geometry/undo.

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
