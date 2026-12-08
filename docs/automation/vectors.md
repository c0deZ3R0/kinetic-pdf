# Reading a drawing's vectors

`kinetic_read_vectors` reads the filled and stroked shapes a sheet's own drawing
paints, so takeoff needs no PDF export or outside geometry tools. It never
changes the PDF.

- **Covered:** paths drawn by the page content, including those inside forms.
- **Not covered:** text, images and annotations. Use `kinetic_read_page`,
  `kinetic_inspect_region` and `kinetic_read_markups` for those.
- **Hidden content:** drawing on PDF layers that are off when the file opens is
  left out.
- **Coordinates:** PDF points in the page's unrotated user space, with the origin
  at the bottom left and crop offsets included. This is the same space
  `kinetic_read_page` and the markup tools use.
- **Drawing order:** shapes come in painting order. A higher `order` is drawn
  over a lower one.

The first read of a sheet happens in the background; the tool waits up to
25 seconds. Later reads of that sheet are immediate until the file changes on
disk (for example, after a save).

Each call takes `{"request": {...}, "target": ...}`. The `target` is optional.
When given, the call is refused if the document has changed since then.

## Find a colour: `summary`

Start here. It returns one row per paint (fill or stroke), colour and opacity,
with:

- shape count;
- total area for fills or total length for strokes, in points;
- square metres or metres where the sheet has a scale at every shape;
- overall bounds and up to five sample ids.

Fills come first, largest first.

```json
{"request": {"operation": "summary", "page": 3, "filter": {"paint": "fills"}}}
```

The same colour at different opacities is reported as separate rows, because
they often mean different things. The default page size is 50 groups; the
maximum is 200.

## List shapes: `list`

```json
{"request": {"operation": "list", "page": 3,
  "filter": {"colour": {"hex": "#e66666", "opacity": 0.7},
             "exclude": [{"left": 480, "bottom": 680, "right": 560, "top": 740}]}}}
```

Each shape has:

- an `id`;
- its painting `order`;
- `fill` and `stroke` colours, opacity, fill rule and stroke width;
- `bounds`;
- `area_pt2` and `area_m2` for fills;
- `length_pt` and `length_m` for strokes;
- `rings`, the number of subpaths as drawn.

Optional flags:

- `clipped`: a clip hides part of the shape.
- `off_page`: the shape lies outside the crop box. These shapes are listed only
  with `off_page: true`.

Filters, all optional:

| Field | Meaning |
|---|---|
| `region` | Only shapes whose bounds overlap this rectangle. |
| `exclude` | Leave out shapes wholly inside any of these rectangles (≤16), such as legend swatches in the plan's colours. |
| `paint` | `all` (default), `fills` or `strokes`. |
| `colour` | `hex` `#rrggbb`; `tolerance` per channel 0–255 (default 8); `opacity` 0–1, matched within 0.02. |
| `min_area_pt2` | Only fills painting at least this area. |
| `off_page` | Also list shapes outside the crop box. |

Use `offset` and `limit` to page through results. The default page size is 100
shapes; the maximum is 500. Continue from `paging.next_offset`.

## Clean outlines: `outlines`

```json
{"request": {"operation": "outlines", "page": 3, "ids": ["v12-3fa9c01e", "v14-3fa9c01e"]}}
```

This returns simple, non-crossing polygons for up to 64 ids. Each polygon has an
anticlockwise `outer` ring and clockwise `holes`, valid as an area markup's
outline and cutouts.

**How shapes are cleaned:**

- Fills follow their own nonzero or even-odd rule.
- Subpaths closed by returning to their start are closed.
- Repeated points, moves that go nowhere and spikes doubling back are removed.
- Self-crossing rings are split; resulting pieces under 0.1 pt² are dropped.

**Areas reported:**

- `painted_area_pt2`: the area as drawn.
- `area_pt2`: the area after cleaning.
- `area_m2`: the cleaned area in square metres, where scaled.
- `repairs`: counts of what was changed.

**Per-shape errors:** a shape that cannot become polygons gets an `error`
instead. This happens when:

- a stroke-only path is not closed;
- separate rings overlap and would need a union;
- a ring runs back along itself.

A reply stops at `max_points` points (default 5,000; maximum 50,000). Continue
from `next_offset`, an index into `ids`.

## Rules worth knowing

- **Ids:** shape ids belong to one sheet of one file revision. After a save,
  or when using another sheet, list again. An old id is refused with
  `stale_document`, not matched to a different shape.
- **Painting order:** a later fill drawn over an earlier one (for example, a
  driveway over a footpath) is not subtracted. Compare `order` and `bounds` to
  see what overlaps.
- **Unsaved erasures:** a sheet with an unsaved erasure is refused with
  `unavailable` until saved. Its file content still holds what was erased.
- **Large pages:** a page is read up to 200,000 paths or 4,000,000 points.
  Beyond that, `facts.truncated` is true.
- **Content not read:** `facts.not_read` names drawing content that could not be
  followed, such as shadings.
