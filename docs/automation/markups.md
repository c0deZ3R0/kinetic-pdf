# Markups and measurements over MCP

Two tools cover everything drawn over the pages: measurements, shapes, text boxes,
highlights, and drawings held the older way. Both take
`{"target": …, "request": {"operation": …}}`.

- **`kinetic_read_markups`**: `list`, `quantities` and [`properties`](#read-and-copy-live-properties).
- **`kinetic_markups`**: `place`, `replace`, `edit`, `copy_properties`, `reshape`, `delete`,
  `select`, `copy`, `export_csv`, `preview`, `commit`, `discard`.

Discovery advertises the area tools for direct calls. Nested commands and legacy clients can still send the same requests through `kinetic_control` as `{"command": "markups", "request": …}`.

## Conventions

- **Coordinates:** PDF points in unrotated user space, bottom-left origin, crop offsets
  included. `page` is the one-based displayed sheet.
- **Ids:** measurement, shape and text-box ids look like `KPDF-…`; highlights and older
  drawings have numeric ids (see [Highlights and older drawings](#highlights-and-older-drawings)).
  For `properties`, `replace`, `copy_properties`, `delete`, `select` and `copy`, pass an array of row ids or `"ids":"current_selection"`. Selection is resolved at execution, not when a client builds the request. This does not select vector paths or pins. Use explicit ids when the exact set must stay fixed between calls.
- **Target:** writes need the latest document target and return the new one. A
  `validate_only` batch, `list`, `quantities`, `select`, `copy` and `discard` do not.
- **Placement overrides:** `place` items accept a partial `settings` patch and a separate `name`. The patch applies to the preset or built-in defaults first; explicit `colour` and `name` win. `label` still sets the description or text body. These overrides do not change the saved tool.
- **Capabilities:** `properties` includes `geometry_changes` (for example `move`, `replace`, `set_rotation`). Hidden or locked native items report no geometry changes. Shape validity and document-wide guards are still checked on writes. For read-back use `compact: true` and `fields` on `properties`: `property_values` returns each id, the requested values and mixed/absent paths, without repeating capability lists.
- **One undo step per batch.** Every item is checked first; if any item fails, nothing
  changes and the error names each failing item (`Item 3: …`). Use `validate_only: true`
  to get a per-item report without editing.
- **Guards:** the same as the UI. Items on hidden or locked layers are refused (`select`
  skips them), signature-protected documents refuse writes, and nothing is saved.
- **Limits:** `list` and `quantities` return up to 500 items per call (default 100) within
  a 64 KiB budget; follow `next_offset`. Batches take up to 200 items and 20,000 vertices
  in all; `delete` and `select` up to 500 ids. Labels up to 100,000 bytes.

Elsewhere: pins are in [pins](pins.md), layers in [layers](layers.md), and pasting in
[content](content.md).

## Read markups with quantities

```json
{"name": "kinetic_read_markups", "arguments": {"request": {
  "operation": "list", "page": 3, "kinds": ["measure.area"], "preset": "Asphalt",
  "totals": "preset"}}}
```

Each item has its id, page, `kind` (`area`, `count`, `box`, `text`, `highlight`, `drawing`,
…), `tool` (`measure.area`, `highlight`, `draw.rectangle`), Name (`name`, the preset
name), description (`label`; a highlight's note), item code, author, layer (absent for
highlights and older drawings), extent `bounds` (a location, not a quad), and
`quantities` in metres, m², m³, counts and degrees, when it measures something.
`file_drawn` marks highlights and older drawings the file already draws. `loading: true`
means the file's highlights and drawings are still being read; list again for all.
`uncalibrated` means the page has no scale. `problem` is the Quantities panel's reason when
a shape cannot be trusted (for example a self-crossing outline). Filters: `page`, `region`
(needs `page`), `layer` (id or path), `kinds` (item or tool kinds), `preset` (exact Name)
and `label` (case-insensitive text). `vertices: true` adds each item's points: outline
first, then cutouts; a highlight's bands as four corners each. `totals` groups every match by `preset`, `layer`, `page` or `kind`;
uncalibrated or invalid items are counted in `excluded`, not summed.

## Read and copy live properties

`properties` reads the open session, including unsaved edits. Pass `ids` (1–16) or
omit it to read the selection; ordinary `list` stays compact. Each item reports:

- `supported_fields`: all paths this item can report. `values` uses the same nesting
  as `edit` and contains only single values. Optionally pass `fields` (up to 24 paths)
  to project `values`. Unknown paths are refused; known paths unavailable on an
  item are listed in `absent_fields` when requested.
- `mixed_fields`: readable paths with differing values inside the item, such as
  paragraph alignment. No single value is returned. `null` is different: it is a
  real value for no fill or for a pattern colour that follows the stroke.
- `writable_fields`: paths the item accepts as a destination, even if their current
  values are mixed. Use this rather than the older item-level `writable` flag.
  Hidden and locked layers and file-held appearances have no writable appearance
  paths. Document-wide edit guards still apply.

```json
{"operation":"copy_properties","source":"<area id>","ids":["<rectangle id>"],
 "fields":["settings.style.stroke","settings.style.opacity","settings.style.fill","settings.style.fill_opacity"]}
```

Send this to `kinetic_markups` with the latest target. It copies only those paths
from the live source. A source path must have one readable value and every
recipient must accept it. Use `validate_only: true` for per-destination checks;
if any destination fails, nothing changes. Success is one undo step, without
changing the source, using the clipboard, saving or creating a live link.

**Stroke width:** `settings.style.width_unit` is `Points` (scales with the page)
or `ScreenPixels` (constant on screen). Copying `settings.style.width` alone
requires matching units. To transfer both the width and its unit, name both
paths on a destination with writable `width_unit`. Editable older drawings have
fixed `ScreenPixels` widths: omit `width_unit` when matching another pixel width.
There is no implicit conversion. Legacy width and pattern size are stored at
single precision.

Stroke and fill colours are RGB fractions; their independent opacities are 0–1.
Depth is in metres and slope is in degrees; 0 clears either. Clip artwork has no
restylable stroke or fill. On a file-held drawing or highlight, the recorded
stroke colour is inspectable but may not match its PDF appearance stream. Other
file-held style values are not extracted; run-level rich text formatting is not
part of this property catalog. Notes and author metadata use `edit` directly.

## Read the Quantities table

```json
{"name": "kinetic_read_markups", "arguments": {"request": {"operation": "quantities"}}}
```

Rows are grouped and ordered as the user's panel shows them, including notes and drawings.

## Place many

```json
{"name": "kinetic_markups", "arguments": {"target": {…}, "request": {
  "operation": "place", "items": [
    {"preset": {"group": "Pavement", "name": "Asphalt"}, "page": 3, "label": "Car park",
     "anchor": {"space": "pdf_points", "points": [[100,100],[300,100],[300,220],[100,220]]}},
    {"kind": "measure.count", "page": 3,
     "anchor": {"space": "pdf_points", "points": [[410,300],[420,310]]}}]}}}
```

Each item names a built-in `kind` from workspace `tools`, a saved `preset`, or both when they
agree. A built-in keeps the current style and layer but starts with blank Name, Description,
item code and status; it never borrows those from the user's last item. A named preset keeps
its identity. `label` sets Description, not Name. Preview reports `name`, and commit/place
report `names` in id order (blank for highlights). Anchors: `pdf_points`, `page_fractions` (top-left origin of the sheet as displayed),
`render_pixels` (from `render_page`, needs the target), `text` (a quote, highlights
only), `quads` (highlight bands, such as search `quads` or text line `bounds`) or
`vector_shapes` or `vector_matches` (below). Points per kind: rectangle and ellipse take opposite corners; line, arrow, length,
radius (centre first) and diameter take two ends; an area takes 3 or more vertices that
do not cross; an angle takes arm, vertex, arm; a count takes each mark; pen and polylength
take the path; a text box takes two corners (a callout adds the arrow tip) and its words
as `label`; a pin takes one point; a highlight takes a quote, quads or two corners, with
its note as `label`. `colour` (RGB 0 to 1) replaces the tool's colour. The reply lists
the new ids in request order.

```json
{"name": "kinetic_markups", "arguments": {"target": {…}, "request": {"operation": "place",
  "items": [{"kind": "highlight", "page": 2, "label": "Check this", "colour": [1, 0.9, 0.2],
             "anchor": {"space": "quads", "quads": [{"left": 70, "bottom": 715, "right": 300, "top": 735}]}}]}}}
```

### Replace or split without losing the original on failure

Use `operation: "replace"` with `ids` to remove and `items` exactly as for `place`. A
valid `validate_only: true` reply gives `old` and `new` totals including `plan_area_pt2`
(net area before scale), calibrated quantities and excluded counts. No new ids are allocated
to the session. Repeat with the latest target and without `validate_only` to apply one undo
step. If an old id is missing, locked or repeated, or a placement fails, nothing changes.

### Count matching symbols

Give `measure.count` or a count preset an anchor like
`{"space":"vector_matches","example":{"ids":["<example id>"]},"options":{"mirror":true}}`.
This reruns the same [matches search](vectors.md#find-repeated-symbols-matches) inside
Kinetic. Omit `percent` to count every size or use a reported variant (e.g. `100`).

### Areas from a drawing's coloured fills

Set `numbered: true` on the `vector_shapes` anchor to append a one-based suffix to each
polygon's label. `traced[].sources` lists the contributing shape ids per polygon, even when
union or subtraction changes the number of polygons. It aligns with `traced[].ids` on placement.

Place areas straight from the shapes `kinetic_read_vectors` found, without copying
coordinates. Name each source id once per item: a repeated id is refused rather than
placing the same area twice.

```json
{"name": "kinetic_markups", "arguments": {"target": {…}, "request": {
  "operation": "place", "validate_only": true, "items": [
    {"preset": {"group": "Pavement", "name": "Footpath"}, "page": 2, "label": "Footpath",
     "anchor": {"space": "vector_shapes", "ids": ["v12-3fa9c01e", "v14-3fa9c01e"],
                "options": {"subtract_above": true}}}]}}}
```

- **Same outlines as `outlines`:** `ids` (1 to 64) and `options` (`subtract_above`,
  `subtract_below`, `subtract_colours`, `union`) mean what they do there, so the area
  placed is the area that read reports.
- **One area per polygon:** holes become cutouts. Without `union` each id gives its own
  outline; with it, touching shapes merge.
- **Check first:** with `validate_only` each valid item reports `traced`: `polygons`,
  `area_pt2` and `area_m2` (with the page's scale; absent without one). Compare totals
  before placing. Applied, the reply's `traced` lists the ids each item made; a batch is
  still one undo step.
- **Area measurements only** (`measure.area` or an area preset, which may add a depth).
  Other tools are refused: drawings have no closed-outline tool, and highlights cover text.
  `preview` and `reshape` do not take vector shapes; check with `validate_only`.
- **Refusals per item:** a shape whose outline has an error (an open stroke, rings that
  overlap without `union`, nothing left after subtraction) or that runs off the visible
  page fails its item with the reason. Traced vertices count towards the batch's 20,000.
- **Waiting:** a page's vectors are read the first time they are needed; the tool waits
  up to 25 seconds while that happens rather than answering `busy`.

## Preview, commit, discard

```json
{"name": "kinetic_markups", "arguments": {"request": {"operation": "preview",
  "item": {"kind": "draw.rectangle", "page": 1,
           "anchor": {"space": "page_fractions", "points": [[0.2,0.2],[0.4,0.3]]}}}}}
```

A preview runs the same checks as `place`, shows an amber guide to the user and edits
nothing. `commit` (with the preview `id` and the same target) applies exactly what was
shown; it is refused if the document or active layer changed. `discard` drops it.
`kinetic_preview_markup` and `kinetic_commit_markup` do the same with a flat argument list.

## Edit many

```json
{"name": "kinetic_markups", "arguments": {"target": {…}, "request": {"operation": "edit",
  "items": [{"id": "KPDF-…", "preset": {"group": "Pavement", "name": "Concrete"},
             "label": "Footpath", "depth_m": 0.1, "layer": "Pavement/Concrete"}]}}}
```

Fields, applied in this order: `preset` (its style, Name, description and item code; it
must draw the same kind), `settings` (a patch in the `save_preset` settings schema, such
as `{"style": {"stroke": [0, 0, 1], "width": 2}}`; only the fields given change, and the
patch is validated as presets are), then `label`, `name`, `author`, `item_code`, `layer` (id or
path; both layers must be visible and unlocked), `depth_m` (areas: makes a volume; `0`
clears it) and `slope_degrees` (lengths and areas, 0 to 89; `0` clears it). Depth, slope
and layer are refused inside `settings`; use their own fields.

## Reshape

```json
{"name": "kinetic_markups", "arguments": {"target": {…}, "request": {"operation": "reshape",
  "items": [{"id": "KPDF-…", "page": 3, "change": {"type": "add_cutout",
    "anchor": {"space": "pdf_points", "points": [[150,150],[180,150],[180,180]]}}}]}}}
```

Changes: `replace` (new points read as a placement of the item's own kind; an area keeps
its cutouts), `move` (`by` in points), `add_cutout`, `remove_cutout` (`number`, one-based)
and `add_marks` (counts). The result must stay on the page and pass the placement rules.
Text boxes are moved, not redrawn.

## Highlights and older drawings

Highlights, and drawings held the older way (read from files that keep shapes so, or
pasted from them), are listed with kinds `highlight` and `drawing` and numeric ids. They
change as the Quantities table changes them:

- **`edit`:** `label` (the note) and `author` always. A highlight's `settings` may change
  only `style.stroke`, and only before the file holds it. A drawing this session made also
  takes `name`, `settings` and `preset`.
- **`reshape`:** a drawing this session made can `move` or `replace` its points. Highlights
  follow their text: delete and place a new one.
- **Refused:** anything the file already draws keeps its look, place and shape; those
  changes are refused with that reason. Layer, item code, depth and slope do not apply.

## Delete

```json
{"name": "kinetic_markups", "arguments": {"target": {…}, "request": {
  "operation": "delete", "ids": ["KPDF-…", "17"]}}}
```

## Select for the user

```json
{"name": "kinetic_markups", "arguments": {"request": {
  "operation": "select", "ids": ["KPDF-…"], "reveal": true}}}
```

Picks the items out as clicking them would and, with `reveal`, scrolls to the first. Not
a document edit; the reply lists what was picked.

## Copy

```json
{"name": "kinetic_markups", "arguments": {"request": {"operation": "copy", "ids": ["KPDF-…"]}}}
```

Puts up to 500 items from one page on the clipboard, as Ctrl+C does. Put them down with
`kinetic_content` `paste` on any page, at a point or where they were. Measurements,
shapes and drawings this session made can be copied; highlights and drawings the file
holds cannot. Not a document edit.

## Export the Quantities table

```json
{"name": "kinetic_markups", "arguments": {"target": {…}, "request": {
  "operation": "export_csv", "path": "C:\\Takeoffs\\site.csv"}}}
```

Writes the panel's CSV to an absolute `.csv` path. An existing file is replaced only with
`"overwrite": true`; otherwise the reply is `needs_confirmation`. The PDF is not changed.
