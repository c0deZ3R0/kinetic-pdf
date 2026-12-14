//! Produce a Markdown page on stdout; --editable puts the report in a live frame.
//!
//! PATH: crates/pdf-io/examples/markdown_page.rs
//! CONSUMED BY: developers checking selectable page text in independent readers.

use std::io::Write;
use pdf_io::markdown::Page;

const REPORT: &str = r#"# Site inspection

**North courtyard** · Building 03 · Inspection notes

## Summary

The new paving is **ready for *final inspection***. Check the threshold and drainage before approving the handover.

> Leave a clear route to the main entrance throughout the works.

## Outstanding items

3. Verify the finished levels against the latest survey.
4. Confirm the joint layout:
   - Align the joints with the entrance screens.
   - Check that the edge restraint remains continuous around the planting beds.
5. Photograph the completed work.

## Survey reference

Use `GRID_NORTH` for the set-out. The readings below are in metres.

```
Point    Easting    Northing    Level
N-01     112.340     250.120    14.02
N-02     126.880     250.120    13.98
```

**Prepared by:** Site team\
*For review only*"#;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let editable = std::env::args().any(|arg| arg == "--editable");
    let page = Page::new(if editable { "" } else { REPORT }, [595., 842.], 52.)?;
    if editable {
        use markup_model::{Geometry, Markup, MarkupKind, Pt, ScaleStore, TextBox};
        let pts = vec![Pt::new(48., 305.), Pt::new(547., 305.), Pt::new(547., 794.), Pt::new(48., 794.)];
        let mut frame = Markup::new(0, MarkupKind::Text, Geometry::Polygon { pts, holes: vec![] });
        frame.style.width = 0.;
        frame.style.fill = None;
        frame.extras.text = Some(TextBox::markdown(REPORT));
        let bytes = pdf_io::append(page.bytes().to_vec(), &ScaleStore::default(), &pdf_io::write::Changes { markups: &[&frame], ..Default::default() }, 0)?;
        std::io::stdout().lock().write_all(&bytes)?;
    } else {
        std::io::stdout().lock().write_all(page.bytes())?;
    }
    Ok(())
}
