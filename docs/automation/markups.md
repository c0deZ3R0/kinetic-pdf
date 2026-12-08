# Markups and measurements over MCP

Two tools cover the markups area. Both take `{"target": …, "request": {"operation": …}}`.

- **`kinetic_read_markups`** (read-only): `list` and `quantities`.
- **`kinetic_markups`** (writes): `place`, `edit`, `reshape`, `delete`, `select`,
  `export_csv`, `preview`, `commit`, `discard`.

The same requests run through `kinetic_control` as `{"command": "markups", "request": …}`.

## Conventions

- **Coordinates:** PDF points in unrotated user space, bottom-left origin, crop offsets
  included. `page` is the one-based displayed sheet.
- **Ids:** measurement, shape and text-box ids look like `KPDF-…`. `delete` and `select`
  also accept the numeric ids that `list_annotations` gives highlights and imported drawings.
- **Target:** writes need the latest document target and return the new one. A
  `validate_only` batch, `list`, `quantities`, `select` and `discard` do not.
- **One undo step per batch.** Every item is checked first; if any item fails, nothing
  changes and the error names each failing item (`Item 3: …`). Use `validate_only: true`
  to get a per-item report without editing.
- **Guards:** the same as the UI. Items on hidden or locked layers are refused (`select`
  skips them), signature-protected documents refuse writes, and nothing is saved.
- **Limits:** `list` and `quantities` return up to 500 items per call (default 100) within
  a 64 KiB budget; follow `next_offset`. Batches take up to 200 items and 20,000 vertices
  in all; `delete` and `select` up to 500 ids. Labels up to 100,000 bytes.

What this area does not cover: highlights and drawings imported from other programs are
listed by `list_annotations` and noted with `add_highlight`/`edit_note`; pins are in
[pins](pins.md) and layers in [layers](layers.md).

## Read markups with quantities

```json
{"name": "kinetic_read_markups", "arguments": {"request": {
  "operation": "list", "page": 3, "kinds": ["measure.area"], "preset": "Asphalt",
  "totals": "preset"}}}
```

Each item has its id, page, `kind` (`area`, `count`, `box`, `text`, …), `tool`
(`measure.area`), Name (`name`, the preset name), description (`label`), item code,
author, layer, extent `bounds`, and `quantities` in metres, m², m³, counts and degrees.
`uncalibrated` means the page has no scale. `problem` is the Quantities panel's reason when
a shape cannot be trusted (for example a self-crossing outline). Filters: `page`, `region`
(needs `page`), `layer` (id or path), `kinds` (item or tool kinds), `preset` (exact Name)
and `label` (case-insensitive text). `vertices: true` adds each item's points: outline
first, then cutouts. `totals` groups every match by `preset`, `layer`, `page` or `kind`;
uncalibrated or invalid items are counted in `excluded`, not summed.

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

Each item names a built-in `kind` from `list_tools`, a saved `preset`, or both when they
agree. Anchors: `pdf_points`, `page_fractions` (top-left origin of the sheet as displayed),
`render_pixels` (from `render_page`, needs the target) or `text` (a quote, highlights
only). Points per kind: rectangle and ellipse take opposite corners; line, arrow, length,
radius (centre first) and diameter take two ends; an area takes 3 or more vertices that
do not cross; an angle takes arm, vertex, arm; a count takes each mark; pen and polylength
take the path; a text box takes two corners (a callout adds the arrow tip) and its words
as `label`; a pin takes one point. The reply lists the new ids in request order.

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
patch is validated as presets are), then `label`, `name`, `item_code`, `layer` (id or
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

## Export the Quantities table

```json
{"name": "kinetic_markups", "arguments": {"target": {…}, "request": {
  "operation": "export_csv", "path": "C:\\Takeoffs\\site.csv"}}}
```

Writes the panel's CSV to an absolute `.csv` path. An existing file is replaced only with
`"overwrite": true`; otherwise the reply is `needs_confirmation`. The PDF is not changed.
