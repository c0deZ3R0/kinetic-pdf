use std::time::Instant;
#[test]
fn breakdown() {
    let path = std::env::var("KINETIC_RENDER_SAMPLE").unwrap();
    let t = Instant::now();
    let bytes = std::fs::read(&path).unwrap();
    println!("read {:?}", t.elapsed());
    let t = Instant::now();
    let copy = bytes.clone();
    println!("copy {:?}", t.elapsed());
    let t = Instant::now();
    let doc = pdf_content::lopdf::Document::load_mem(&copy).unwrap();
    println!("lopdf load_mem {:?} ({} objects)", t.elapsed(), doc.objects.len());
    let t = Instant::now();
    let pages = doc.get_pages();
    println!("get_pages {:?} {}", t.elapsed(), pages.len());
    use markup_model::{Geometry, Markup, MarkupKind, Pt};
    let mut area = Markup::new(0, MarkupKind::Area, Geometry::Polygon { pts: vec![Pt::new(150., 150.), Pt::new(250., 150.), Pt::new(250., 250.)], holes: vec![] });
    area.style.fill = Some([0., 0., 1.]);
    let mut changes = kinetic_pdf::domain::Changes::default();
    changes.measures.written.push(area);
    let t = Instant::now();
    let out = kinetic_pdf::annots::append_unsaved(bytes.clone(), &changes).unwrap();
    println!("append_unsaved {:?} -> {} bytes (+{})", t.elapsed(), out.bytes.len(), out.bytes.len() - bytes.len());
}
