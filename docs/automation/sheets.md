# Sheets over MCP

Two tools take `{"target": …, "request": {"operation": …}}`:

- **`kinetic_read_sheets`** (read-only): `list`.
- **`kinetic_sheets`** (writes): `set_label`, `rotate`, `move`, `duplicate`,
  `insert_blank`, `delete`, `undo`, `redo`.

The same requests run through `kinetic_control` as `{"command": "sheets", "request": …}`.

## Conventions

- **Sheets are displayed pages**, named by one-based position. Several sheets can show
  one page of the file (a duplicate); a blank inserted since opening shows no file page.
- **Nothing is written until the user saves.** Order, turns, duplicates and blanks change
  a list; saving writes them into the file in one step (see `docs/PAGE-ARRANGE.md`).
- **Two undo histories, as in the app:** sheet changes undo with `undo`/`redo` here;
  page labels belong to the file's pages and undo with markup edits.
- **Guards:** every change needs the latest target and an editable document, and is
  refused while the app is saving or opening.
- Changes act on the named sheets exactly as picking them out in the sheet view and
  using its menu does, so they also leave those sheets picked out.

## List

```json
{"name": "kinetic_read_sheets", "arguments": {"request": {"operation": "list"}}}
```

Each sheet: `page` (position), `file_page` (absent for an inserted blank), `label`,
`size` in points as displayed, `turns` added on the sheet, and `rotation_quarters` in all
once the page geometry is known. Up to 1,000 per call (default 200).

## Set a label

```json
{"name": "kinetic_sheets", "arguments": {"target": {…}, "request": {
  "operation": "set_label", "page": 3, "label": "A-101"}}}
```

`label: null` clears it. At most 1,024 bytes. Every sheet showing that page shows the label.

## Turn, move, duplicate

```json
{"name": "kinetic_sheets", "arguments": {"target": {…}, "request": {
  "operation": "rotate", "pages": [2, 3], "quarters": 1}}}
```

`quarters` is 1 to 3 clockwise or -1 to -3 anticlockwise. `move` takes `pages` and `to`,
the gap before sheet `to` as numbered now (sheets + 1 is the end); the sheets keep their
order. `duplicate` puts a copy of each straight after the last of them. Replies give the
affected sheets' new positions and the sheet count.

## Insert a blank sheet

```json
{"name": "kinetic_sheets", "arguments": {"target": {…}, "request": {
  "operation": "insert_blank", "at": 2, "size": [595, 842]}}}
```

`size` in PDF points, 1 to 14,400 per side; `at` from 1 to sheets + 1.

## Delete

```json
{"name": "kinetic_sheets", "arguments": {"target": {…}, "request": {
  "operation": "delete", "pages": [4], "confirm": true}}}
```

Without `confirm: true` the reply is `needs_confirmation`. At least one sheet must remain.
The file's page is only dropped when the user saves; `undo` puts the sheet back.

## Undo and redo

```json
{"name": "kinetic_sheets", "arguments": {"target": {…}, "request": {"operation": "undo"}}}
```

Not covered: adding pages from another PDF, which has no reusable path in the app yet.
