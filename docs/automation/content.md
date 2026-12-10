# Erasing, cutting and clipping page content

`kinetic_content` does what the Erase, Cut and Clip area tools do.

- **What changes:** the page's own drawing: text, linework, fills and images.
  Markups, measurements and highlights over it stay.
- **No separate confirmation:** each change is an ordinary undoable edit, shown
  at once.
- **Saving:** a change is written into the page only when the file is saved;
  nothing saves on its own.
- **Arguments:** each call takes `{"target": ..., "request": {...}}`. Writes
  need the latest target.
- **Regions:** either `{"rect": {"left", "bottom", "right", "top"}}` or
  `{"outline": [[x, y], ...]}` (3 to 1,000 corners, not crossing). Coordinates
  are PDF points in unrotated user space.
- **Size:** a region narrower than 2 pt across or down the sheet as shown is
  refused.

## Erase: `erase`

```json
{"target": {...}, "request": {"operation": "erase", "page": 2,
  "region": {"rect": {"left": 90, "bottom": 90, "right": 210, "top": 210}}}}
```

The region is covered with paper at once and removed from the page when the
file is saved.

- **Overlays:** on a comparison overlay whose slider is at one end, only that
  end's drawing is erased, as with the tool. The reply's `layer` says when.
- **Blank sheets:** an inserted blank sheet has nothing to erase and is
  refused.

**What you can see until the file is saved.** The file still holds the erased
drawing, so for that sheet:

- `render_page`, `kinetic_inspect_region` and `kinetic_content` `clip` with
  `image` are refused (`unavailable`);
- `kinetic_read_vectors` is refused (`unavailable`);
- `kinetic_read_page` text has the erased text removed, as selection does;
- markups are read as usual.

After saving, all of these show the page without the erased drawing. Undo
restores it.

## Cut: `cut`

```json
{"target": {...}, "request": {"operation": "cut", "page": 2,
  "region": {"rect": {"left": 90, "bottom": 90, "right": 210, "top": 210}},
  "place_at": {"page": 2, "at": [400, 300]}}}
```

This does what the Cut tool does:

1. Copies the page's own drawing in the region; markups over it are not copied.
2. Erases it there, as `erase` does.
3. Puts the copy on the clipboard as a clip, ready to paste.

With `place_at`, the piece is also put down as a clip markup, centred on `at`:
moving a piece of the drawing in one call. Leave out `at` to put it back where it
came from.

The copy is lifted in the background. The tool waits for it and replies with
`data.status` `done`, the piece's `size_pt` and the `placed` markup ids. These
are two undo steps, as with the tool: the placing, then the erase.

## Clip: `clip`

```json
{"target": {...}, "request": {"operation": "clip", "page": 2,
  "region": {"outline": [[90, 90], [210, 90], [150, 200]]}, "image": true}}
```

- **What it copies:** the region with everything drawn over it (highlights,
  markups, measurements) to the clipboard, to paste as a clip markup.
- **The page:** unchanged, unless `place_at` puts the clip down.
- **`image`:** the reply also carries a PNG of the region with unsaved markups,
  as `render_page` with `include_unsaved` draws it, so "copy this detail as an
  image" is one call.

### Align an editable detail

For a 1:100 detail on a 1:300 plan, use `place_at: {"page": 2, "source_point": [160,260], "at": [2000,3000], "scale": 0.3333333333333333}`. Each point is in its own page's unrotated PDF space, not relative to the crop box. The scale multiplies paper lengths, not page calibration. The source is unchanged. Add `rotation_degrees` to `clip.place_at` to turn the placed drawing counterclockwise in **destination PDF coordinates**, not screen pixels. With `source_point`, Kinetic subtracts that source landmark, uniformly scales and rotates the offset, then adds `at`. For example, at scale 0.5 and +90°, a point 100 pt to the right of the source landmark lands 50 pt above `at`. With no landmark, zero preserves the source's *displayed* orientation on the destination; rotation is around the placed centre. Omit `at` to retain the existing relative-centre convention. `source_point`, `scale` and `rotation_degrees` apply only to `clip`, not `cut` or `paste`.

Check `clip_scale`, bounds and optional vertices via `kinetic_read_markups`; inspect the destination region with `include_unsaved: true` (including newly inserted sheets). The `clip` tool's `image` shows the **source** region, not the destination. To resize an existing clip without replacing its ID, use `kinetic_markups` → `reshape` with `change: {"type":"set_scale","scale":0.5,"about":[2000,3000]}`. This sets an absolute size about the destination point. `move` still takes a relative offset.

To orient an existing clip, use `change: {"type":"set_rotation","degrees":30,"about":[2000,3000]}`. Unlike placement's relative turn, this is an **absolute** angle from destination PDF +x to the clip art's own right-hand direction. `clip_rotation_degrees` in list readback is that angle in `[0,360)`, calculated from the corners. The art was captured as displayed: with source sheet rotation 90° clockwise, landmark placement at +30° reads back as 120°; without a landmark, the baseline instead follows the destination sheet rotation. Repeating `set_rotation` doesn't add another turn. The pivot is in destination PDF points and need not be the centre. A transform taking any corner off the visible page is refused.

For several placements with one undo and no clipboard change, see [atomic clip batches](content-batch.md).

## Paste: `paste`

```json
{"target": {...}, "request": {"operation": "paste", "place_at": {"page": 3, "at": [200, 200]}}}
```

This puts the clipboard down as new markups, as Ctrl+V does:

- the last cut or clip;
- markups copied in any Kinetic window.

Leave out `at` for Ctrl+Shift+V: the same place on the sheet as where it was
copied from. One undo step.

## Status: `status`

`{"operation": "status", "lift": 3}` says whether a cut or clip has finished.
Use it if the tool's own 25-second wait ran out.

## Clipboard

The piece goes on the system clipboard only while Kinetic's window is in front.
Otherwise:

- what another program put there is left alone;
- `paste` in the same window still uses the piece.
