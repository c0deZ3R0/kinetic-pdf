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

To turn shapes into area measurements without passing points through the
assistant, place them by id: see
[Areas from a drawing's coloured fills](markups.md#areas-from-a-drawings-coloured-fills).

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

## Find repeated symbols: `matches`

```json
{"request":{"operation":"matches","page":1,"example":{"ids":["<first path id>","<second path id>"]},"options":{"mirror":true}}}
```

Use one or two example ids, or `example.region` around 1–8 whole paths. Matches are
unclipped paths on the visible page, with the same paints and subpath topology. Their
vertices and relative offsets must agree after a uniform scale, translation and quarter
turn. `mirror` permits reflections. The vertex tolerance defaults to 0.25 PDF points
(maximum 5). The template itself is included. Distinct sets of path ids count separately.

`paging.total` counts all matches. `variants` counts each size relative to the example
(100 = same size, rounded to the nearest percent), with the actual `min_scale` and
`max_scale` within each bin. `matches` returns centres, exact scale ratios and variant
percents in pages of 100 (maximum 500). Compare variants **before** counting: a resized
copy may or may not be the same object. An overly broad pattern (over 50,000 matches,
200 size groups, or the comparison budget) fails instead of giving a partial count.
This is path matching, not image recognition: different tessellation or subpath order,
text, and raster symbols aren't matched. `facts.truncated` or `not_read` signals incomplete
page extraction. See [count matching symbols](markups.md#count-matching-symbols).

## List shapes: `list`

```json
{"request": {"operation": "list", "page": 3,
  "filter": {"colour": {"hex": "#e66666", "opacity": 0.7},
             "exclude": [{"left": 480, "bottom": 680, "right": 560, "top": 740}]}}}
```

`filter.width_pt`, `height_pt` and `length_pt` take inclusive `{ "min": …, "max": … }`
ranges; either end is optional. Width and height are unrotated bounds; `length_pt`
requires a stroke. To return only the needed fields, add e.g. `"fields":["id","bounds"]`
to the list request. A projected reply has `result: "projected"` and the usual paging.

Without `fields`, each shape has:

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

## Outlines: `outlines`

```json
{"request": {"operation": "outlines", "page": 3, "ids": ["v12-3fa9c01e", "v14-3fa9c01e"]}}
```

This returns simple, non-crossing polygons for up to 64 ids. Each polygon has an
anticlockwise `outer` ring and clockwise `holes`, valid as an area markup's
outline and cutouts. Each outline names the shapes it covers in `ids`.

**How shapes are cleaned:**

- Fills follow their own nonzero or even-odd rule.
- Subpaths closed by returning to their start are closed.
- Repeated points, moves that go nowhere and spikes doubling back are removed.
- Self-crossing rings are split; resulting pieces under 0.1 pt² are dropped.

### What shows, and merged areas: `options`

```json
{"request": {"operation": "outlines", "page": 3, "ids": ["v12-3fa9c01e", "v14-3fa9c01e"],
  "options": {"subtract_above": true, "union": true,
              "subtract_colours": [{"hex": "#808080"}]}}}
```

- `subtract_above`: takes away fills painted later than each shape where they
  cover it. For example, a footpath less the driveways drawn over it, even when
  they share edges exactly. Strokes are never taken away.
- `subtract_below`: also take away fills in `subtract_colours` painted
  *earlier*. Translucent fills don't hide what is beneath them, so painting order
  doesn't always say which item wins: a translucent material can be drawn
  over a separately measured item that should still be taken out of it.
  Requires `subtract_colours`, because what lies beneath includes the page
  background.
- `subtract_colours`: take away only fills in these colours (up to 8). Each
  entry is a colour filter, so `opacity` tells the same colour at different
  opacities apart.
- The chosen ids never cut each other.
- `union`: merge every id into one outline, so touching shapes of one material
  become one polygon. It also resolves a single shape whose own rings overlap.
  With `union`, leave `offset` at 0.

Each outline takes away at most 2,000 fills and combines at most 200,000 points.
Over either limit, it gets an `error` asking you to narrow `subtract_colours` or
outline fewer shapes.

**Areas reported:**

- `painted_area_pt2`: the area as drawn, summed over `ids`.
- `before_pt2`: when combining, the area of the merged shapes before anything
  was taken away.
- `subtracted_pt2`: when combining, the area fills painted on top took away.
- `subtracted_ids`: up to 50 of the fills whose bounds overlap and were taken
  away. `subtracted_count` says how many there were in all.
- `area_pt2`: the final area. `area_m2`: the same in square metres, where
  scaled (a union uses the scale at its first shape).
- `repairs`: counts of what was changed.

**Per-outline errors:** an outline that cannot become polygons gets an `error`
instead. This happens when:

- a stroke-only path is not closed;
- separate rings overlap without `union`;
- a ring runs back along itself;
- fills painted on top cover all of it.

A reply stops at `max_points` points (default 5,000; maximum 50,000). Continue
from `next_offset`, an index into `ids`.

## Rules worth knowing

- **Ids:** shape ids belong to one sheet of one file revision. After a save,
  or when using another sheet, list again. An old id is refused with
  `stale_document`, not matched to a different shape.
- **Painting order:** `list` and `summary` give each fill's area as drawn, even
  where a later fill covers it. Use `outlines` with `subtract_above` for what
  shows.
- **Duplicate shapes:** some drawings paint shapes twice. Counts and painted
  totals in `list` and `summary` include both copies; `union` outlines count the
  area once. With `subtract_above` and no colour limit, the earlier copy is
  `covered` by the later one.
- **Rings that touch at a point:** pinched lobes are returned as separate
  polygons. Holes touching another ring at a corner have that corner moved
  1/1024 pt into the hole (`repairs.points_parted`).
- **Unsaved erasures:** a sheet with an unsaved erasure is refused with
  `unavailable` until saved. Its file content still holds what was erased.
- **Large pages:** a page is read up to 200,000 paths or 4,000,000 points.
  Beyond that, `facts.truncated` is true.
- **Content not read:** `facts.not_read` names drawing content that could not be
  followed, such as shadings.
