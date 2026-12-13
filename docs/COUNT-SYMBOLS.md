# Count symbols

Counts retain their centre points and quantities. Explicit markers use a size in PDF points: the maximum nominal symbol dimension, excluding stroke. Stroke width controls boldness independently. Symbols are centred on the count point, preserve aspect ratio, and rotate with the page.

Built-ins: plus, X, circle, square, triangle and diamond. New tools use an explicit 10 pt plus by default; legacy crosses are not a creation option. Existing document markups with missing/null marker settings retain legacy rendering until upgraded.

## Continuing a count

Right-click any marker in a standalone count and choose **Continue count**. Click on the same page to add markers with the existing count’s style. Each click is separately undoable. Press Esc to finish; the next click starts a new count.

## Moving a count

Drag a marker with Select to move just that item. To move an entire count, double-click a marker with Select or right-click it and choose **Select all count items**. Drag any marker in that count to move them together. Only whole-count selection shows the resize/rotate frame. Click a frame handle to switch between resizing and rotating. One undo reverses the whole drag. Click once on a marker to return to individual movement, or click blank space to deselect. This does not create a permanent group.

## Fill and artwork from markups

Circle, square, triangle and diamond symbols have optional fill colour and opacity, independent of the stroke. Plus and X have no interior. Imported SVG filled regions can use a fill-colour override; **No override** retains their original monochrome fill using the stroke colour/opacity. Closed regions generated from markups are optional-fill, like the closed built-ins.

Right-click a supported vector markup, group or same-page selection and choose **Create a count tool…**. Areas (including holes), polylines, pens, rectangles and circles can become one reusable symbol. The tool creator opens with a preview; the original markups, quantities and undo history are untouched. Relative positions and stroke-width proportions are retained, not measurement labels, hatches or multiple source colours. The count tool has one stroke colour and one optional fill colour. Unsupported members or drawings without usable geometry cannot be converted; groups are never silently converted only in part.

## One-call MCP preset creation

Call `kinetic_save_preset` with a name, `measure.count`, and settings:

```json
{
  "name": "Survey targets",
  "group": "Site",
  "kind": "measure.count",
  "settings": {
    "style": {
      "stroke": [0.8, 0.1, 0.1],
      "width": 1.5,
      "opacity": 1,
      "count_marker": {
        "size_pt": 18,
        "symbol": {
          "kind": "svg",
          "svg": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><path d=\"M1 1 L9 9 M9 1 L1 9\" fill=\"none\" stroke=\"black\"/></svg>"
        }
      }
    }
  }
}
```

This saves only: it does not select a tool, place a markup, or change document undo history. Use `replace: true` explicitly to update an existing name/group. A failed validation leaves the preset unchanged.

For a built-in, use e.g. `"symbol": {"kind": "diamond"}`. Add `"fill": [0.2, 0.6, 1.0]` and `"fill_opacity": 0.4` under `settings.style` to colour its interior. Saving a count preset with `"count_marker": null` normalizes it to the explicit default plus; new presets cannot create legacy crosses. Supported size range is 0.1–1000 pt.

SVG imports must use one opaque colour and are recoloured with the count stroke colour. Filled regions retain their fills; boldness affects stroked paths. Imported stroke proportions are normalized at a fixed 10 pt reference size, so changing marker size does not change stroke boldness. Explicit symbols use solid strokes in PDF points. Legacy dash and screen-width behavior is retained only for existing legacy annotations. The shared validator used by UI and MCP accepts only a bounded vector subset, not arbitrary web SVG. Source is limited to 64 KiB; external resources, executable content, raster images, text and unsupported effects are rejected. Invalid imports report an error rather than silently dropping unsupported artwork. Inline artwork is portable with the preset and PDF; no external file is needed after import.

### SVG subset

- Groups, paths (including arcs), rectangles (including rounded corners), circles, ellipses, lines, polylines and polygons.
- Unitless/px coordinates, affine transforms, opaque fill/stroke, `none`, fill rules, stroke widths, caps, joins and miter limits. Stroked transforms must be uniform and unskewed.
- Allowlisted inline presentation styles; `currentColor` follows inherited `color` (black by default). Multicolour artwork is rejected.
- Artwork is fitted to geometric bounds, ignoring viewport whitespace. No external resources, CSS cascade, text, images, clipping/masking, gradients, filters or animation.
- Limits include 512 XML nodes, depth 16, 4096 output commands, 2048 commands per path and 16 transform tokens per element. Shared renderability validation also bounds tessellation at the requested stroke width.
