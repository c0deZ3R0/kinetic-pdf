# Layers over MCP

Two tools take `{"target": …, "request": {"operation": …}}`:

- **`kinetic_read_layers`** (read-only): `list`.
- **`kinetic_layers`** (writes): `create`, `update`, `select`, `move`, `delete`.

The same requests run through `kinetic_control` as `{"command": "layers", "request": …}`.

## Conventions

- **Naming:** a layer is named by its id (`list` gives it) or its path, such as
  `Pavement/Asphalt`. A `/` typed in a name becomes `-`.
- **One undo step** per change, as the Layers panel makes it. Choosing the active layer
  (`select`) is not a document edit and needs no target; every other write needs the
  latest target.
- **Guards:** writes need an editable document with its layers loaded; signature-protected
  documents can be listed but not changed.
- **Markups between layers:** use `kinetic_markups` `edit` with `layer`; pins use
  `kinetic_pins` `update` with `layer`.

## List

```json
{"name": "kinetic_read_layers", "arguments": {"request": {"operation": "list"}}}
```

Front first, as the panel shows them: id, name, path, parent, depth, visible, locked,
colour, `active` (where new markups go), and how many markups and pins each holds. Up to
1,000 per call (default 200); follow `next_offset`.

## Create

```json
{"name": "kinetic_layers", "arguments": {"target": {…}, "request": {
  "operation": "create", "name": "Asphalt", "parent": "Pavement", "select": true}}}
```

Adds the layer at the front of `parent` (or the top level). A name already used there
gets a number (`Asphalt 2`). `select: true` also makes it the active layer.

## Update

```json
{"name": "kinetic_layers", "arguments": {"target": {…}, "request": {
  "operation": "update", "layer": "Pavement/Asphalt", "visible": false, "colour": [0.4, 0.4, 0.4]}}}
```

Any of `name`, `visible`, `locked`, `colour` (RGB 0 to 1; it only tells layers apart in
lists) or `clear_colour: true`, applied together as one step. Hiding or locking a layer
lets go of anything picked out on it.

## Select

```json
{"name": "kinetic_layers", "arguments": {"request": {"operation": "select", "layer": "Pavement/Asphalt"}}}
```

## Move

```json
{"name": "kinetic_layers", "arguments": {"target": {…}, "request": {
  "operation": "move", "layer": "Kerbs", "to": {"position": "into", "layer": "Pavement"}}}}
```

`position` is `above` (in front of), `below` (behind) or `into` another layer, as dragging
in the panel does. A layer cannot go inside itself or a layer inside it; the default layer
stays at the top level.

## Delete

```json
{"name": "kinetic_layers", "arguments": {"target": {…}, "request": {
  "operation": "delete", "layer": "Temporary", "confirm": true}}}
```

Without `confirm: true` the reply is `needs_confirmation` and says what would move. On
delete, the layer's markups and pins move in front onto the layer it was inside (or the
default layer), keeping their order, and layers inside it move out to where it was. The
default layer cannot be deleted. Undo puts everything back.
