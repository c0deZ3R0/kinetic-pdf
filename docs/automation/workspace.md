# Workspace over MCP

Two tools take `{"request": {"operation": …}}`:

- **`kinetic_read_workspace`** (read-only): `preferences`, `list_tools`, `tool_schema`.
- **`kinetic_workspace`** (writes): `new_pdf`, `set_layout`, `set_preferences`,
  `save_preset`, `rename_preset`, `delete_preset`, `select_tool`, `select_preset`.

The same requests run through `kinetic_control` as `{"command": "workspace", "request": …}`.

## Conventions

- **Nothing here edits the open document**, so no operation needs a target.
- **Remembered:** preferences and presets last beyond the session, as the app's own
  Settings and Tools panel keep them. Preference and preset changes can be wrapped in `once`.
- **Not reachable:** Assistant access and the local findings opt-in. Only the user can
  change them, in Settings.
- **Presets** are named by `{"group": …, "name": …}` as `list_tools` gives them. A
  preset's name is also the name its measurements carry in the Quantities table.

## Preferences

```json
{"name": "kinetic_read_workspace", "arguments": {"request": {"operation": "preferences"}}}
```

Returns:
- `units` (`metric` or `imperial`), the units new scales use, and their `precision`
  (`0.01` or `1/16`);
- `author`, empty when new work is signed "me";
- `side_by_side` and `shrink_wide`;
- `recent_files`, most recent first.

```json
{"name": "kinetic_workspace", "arguments": {"request": {
  "operation": "set_preferences", "units": "imperial", "author": "A. Surveyor"}}}
```

- **Units** apply to scales set from now on. An existing scale keeps its own units and
  precision, which are changed in the Scale panel.
- **Author:** at most 60 characters on one line; empty signs new work "me".

## Layout

```json
{"name": "kinetic_workspace", "arguments": {"request": {
  "operation": "set_layout", "side_by_side": true, "shrink_wide": false}}}
```

- `side_by_side` lays sheets out in a row.
- `shrink_wide` shows oversized sheets at the usual page width.
- Zoom and fit are `kinetic_control` `invoke` (`fit_page`, `fit_width`) or `set_zoom`.

## New PDF

```json
{"name": "kinetic_workspace", "arguments": {"request": {
  "operation": "new_pdf", "size": [595.28, 841.89], "pages": 2}}}
```

- **Limits:** page size 1 to 14,400 points each way; 1 to 1,000 pages.
- **Opening:** the tool waits for the blank document to open. If it is still opening,
  the reply includes an `operation` to poll.
- **Refused** while the open document has unsaved work or unsealed signature drafts.
- **Saving:** the new PDF is untitled; save it with `save_as`.

## Tools and presets

```json
{"name": "kinetic_read_workspace", "arguments": {"request": {"operation": "list_tools"}}}
```

`available` lists the built-in tools with the user's current settings; `saved` lists the
presets. `tool_schema` gives the JSON schema of every setting.

```json
{"name": "kinetic_workspace", "arguments": {"request": {
  "operation": "save_preset", "name": "Slab", "group": "Concrete", "kind": "measure.area",
  "settings": {"style": {"fill": [0.6, 0.6, 0.6]}}}}}
```

- **`save_preset`:** patches only the settings given. Changing an existing preset needs
  `replace: true`. `kinetic_save_preset` is the same operation with a suggested next call.
- **`rename_preset`:** takes `preset` with a new `name` and/or `group` (empty for none).
  A name already used in the group is refused.
- **`delete_preset`:** needs `confirm: true` because it cannot be undone. Markups drawn
  with the preset stay.
- **`select_tool` and `select_preset`:** put a built-in tool (`kind`) or a preset in the
  user's hand to draw with. They draw nothing. To place markups, use `kinetic_markups`.
