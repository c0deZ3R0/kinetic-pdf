//! Generate an editable two-column story and a full-width second sheet on stdout.
//!
//! PATH: crates/pdf-io/examples/markdown_columns.rs
//! CONSUMED BY: developers reviewing linked-frame interaction and independent text extraction.

use markup_model::{story, text::MarkdownTheme, Geometry, Markup, MarkupKind, Pt, ScaleStore, TextBox};
use pdf_content::lopdf::{Document, Object};
use std::io::Write;

const SOURCE: &str = r#"# Site inspection

**North courtyard** · Building 03

The new paving is ready for final inspection. Confirm finished levels and check the drainage before approving handover.

## Access

Leave a clear route to the main entrance throughout the works. Check the edge restraint around the planting beds and the joints at the entrance screens.

## Materials

Check the sample panel against the installed paving. Record substitutions and keep a photograph of each agreed finish with the inspection notes.

## Outstanding items

1. Compare levels with the latest survey.
2. Confirm the joint layout and drainage falls.
3. Photograph completed work.

> Keep temporary barriers in place until the handover is signed.

<!-- pagebreak -->

# Survey reference

This section always starts on the next sheet, even when a column has space left.

Use `GRID_NORTH` for the set-out. The readings below are in metres.

```
Point    Easting    Northing    Level
N-01     112.340     250.120    14.02
N-02     126.880     250.120    13.98
```

**Prepared by:** Site team"#;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let page = pdf_io::markdown::Page::new("", [595.,842.], 48.)?;
    let mut doc = Document::load_mem(page.bytes())?;
    let first = doc.get_pages()[&1];
    let parent = doc.get_dictionary(first)?.get(b"Parent")?.as_reference()?;
    let second = doc.add_object(doc.get_object(first)?.clone());
    let pages = doc.get_dictionary_mut(parent)?;
    pages.set("Count", 2);
    pages.set("Kids", vec![Object::Reference(first), Object::Reference(second)]);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    let mut chain = Vec::new();
    for (page,x,y,right) in [(0,48.,519.,287.), (0,308.,402.,547.), (1,48.,48.,547.)] {
        let pts = vec![Pt::new(x,y), Pt::new(right,y), Pt::new(right,794.), Pt::new(x,794.)];
        let mut m = Markup::new(page, MarkupKind::Text, Geometry::Polygon { pts, holes: vec![] });
        m.style.width = 0.; m.style.fill = None;
        let mut text = TextBox::markdown(if chain.is_empty() { SOURCE } else { "" });
        text.markdown_theme = Some(Box::new(MarkdownTheme { name: "Report".into(), css: include_str!("../../../assets/themes/report.css").into(), document: true, inherited: None }));
        m.extras.text = Some(text);
        chain.push(m);
    }
    story::bind(&mut chain)?;
    let refs = chain.iter().collect::<Vec<_>>();
    let bytes = pdf_io::append(bytes, &ScaleStore::default(), &pdf_io::write::Changes { markups: &refs, ..Default::default() }, 0)?;
    let read = pdf_io::read(&Document::load_mem(&bytes)?);
    assert_eq!(read.markups.len(), 3);
    for m in &read.markups {
        let words = story::words(m).unwrap();
        let laid = text_layout::markdown::linked(words).unwrap();
        assert!(!laid.overflow && !laid.lines.is_empty());
    }
    std::io::stdout().lock().write_all(&bytes)?;
    Ok(())
}
