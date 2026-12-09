# Place several editable clips in one undo step

Use `kinetic_content` with `operation: "place_batch"` to copy regions between sheets of **one open document**. Supply its current `target`; with more than one shared window, also pass that window's `window_id`. Nothing is cut, saved or put on the clipboard.

```json
{
  "operation": "place_batch",
  "items": [
    {"page": 1, "region": {"rect": {"left": 20, "bottom": 20, "right": 60, "top": 50}}, "place_at": {"page": 2, "at": [100, 120]}},
    {"page": 1, "region": {"rect": {"left": 20, "bottom": 20, "right": 60, "top": 50}}, "place_at": {"page": 2, "at": [180, 120], "scale": 0.5}}
  ]
}
```

Put this object in the tool's `request`. Pages are one-based displayed sheets. The rectangle or outline must fit the source, and all four placed corners must fit the destination. `place_at` uses [single-clip placement](content.md), including landmark alignment. Set an item's optional `layer` to a destination layer ID or path; otherwise it uses the active layer at the start. Every destination layer must remain visible and unlocked.

- **Start:** the tool preflights the whole request and returns a pending `operation`. Sources are captured serially from the initial drawing and its overlays, not from intermediate placements. Repeating a source is valid.
- **Poll:** call `kinetic_control` in the same window with `command: {"command":"poll_operation","id":…}`. On completion, `data.value.items` contains `{index, id, page, bounds}` for each clip in input order; `index` starts at zero. `bounds` encloses the actual corners in destination PDF points. Polling again does not place anything.
- **Cancel:** send `request: {"operation":"cancel_batch","id":…}` to `kinetic_content` in the same window while pending. Use the returned **operation ID**, not a single-clip `lift`. If cancellation races completion, poll before deciding whether to undo. Do not start a second batch just because a reply was lost.
- **Limits:** 1–16 items, at most 1,000 corners per outline and 4,000 source vertices in total (a rectangle counts as four); at most 32 MiB of captured clip PDF bytes. One batch capture at a time per window, with a 60-second operation deadline. A cancelled in-flight capture may need to unwind before the next batch can start.
- **Failure:** a failed capture, stale revision, timeout, retired permission or blocked destination leaves **no placements**. Item-specific errors use `items[index]`. Once all captures succeed the placements commit together. Undo removes them all; redo restores their IDs. To inspect before saving, render the destination with `include_unsaved: true`; batch placement does not change the meaning of `false`.
