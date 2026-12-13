//! Verify that saved split pieces carry independent identities, editable curves and recalculated quantities.
//!
//! PATH: crates/pdf-io/tests/split_persistence.rs
//! CONSUMED BY: Cargo's pdf-io integration tests.

use markup_model::{split::{split_markup, SplitResult}, Geometry, Markup, MarkupKind, Pt, ScaleStore};
use pdf_content::{fixtures::blank_page_pdf, lopdf::Document};
use pdf_io::{append, read, write::{Changes, Removal}};

#[test]
fn split_foreign_line_can_save_then_remove_one_piece_without_affecting_its_sibling() {
    let p = Pt::new;
    let scales = ScaleStore::default();
    let mut source = Markup::new(0, MarkupKind::Line, Geometry::Line { a: p(10., 40.), b: p(90., 40.) });
    source.extras.foreign_nm = Some("foreign-line-123".into());
    source.style.width = 4.;
    let mut layers = markup_model::LayerStack::default();
    source.layer = layers.add("Takeoff");
    let bytes = append(blank_page_pdf(100, 100), &scales, &Changes { markups: &[&source], layers: Some(&layers), ..Default::default() }, 0).unwrap();
    let load = |bytes: &[u8]| read(&Document::load_mem(bytes).unwrap()).markups;
    let source = load(&bytes).pop().expect("saved source");
    let SplitResult::Pieces(parts) = split_markup(&source, &[p(30., 0.), p(30., 80.)]) else { panic!("expected a split") };
    assert_eq!(parts.len(), 2);
    let remove = |nm| Removal { page: 0, nm };
    let bytes = append(bytes, &scales, &Changes {
        markups: &[&parts[0], &parts[1]], removed: &[remove(source.extras.foreign_nm.unwrap())], ..Default::default()
    }, 1).unwrap();
    let saved = load(&bytes);
    assert_eq!(saved.len(), 2);
    for part in &parts {
        let restored = saved.iter().find(|m| m.id == part.id).expect("independent PDF name");
        assert_eq!(restored.kind, MarkupKind::Line);
        assert_eq!(restored.geometry, part.geometry);
        assert_eq!(restored.style.width, 4.);
        assert_eq!(restored.layer, source.layer);
    }
    let bytes = append(bytes, &scales, &Changes { removed: &[remove(parts[0].id.to_nm())], ..Default::default() }, 2).unwrap();
    let saved = load(&bytes);
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, parts[1].id);
}

#[test]
fn split_saved_curves_keep_editable_controls_after_an_independent_edit_and_reopen() {
    let p = Pt::new;
    let scales = ScaleStore::default();
    let load = |bytes: &[u8]| read(&Document::load_mem(bytes).unwrap()).markups;
    for (kind, geometry) in [
        (MarkupKind::Polylength, Geometry::CurvedPath { anchors: vec![p(10., 40.), p(90., 40.)], controls: vec![Some(p(50., 80.))] }),
        (MarkupKind::Area, Geometry::polygon_with_controls(vec![p(10., 10.), p(90., 10.), p(90., 40.), p(10., 40.)], vec![None, None, Some(p(50., 80.)), None], vec![], vec![])),
    ] {
        let source = Markup::new(0, kind, geometry);
        let bytes = append(blank_page_pdf(100, 100), &scales, &Changes { markups: &[&source], ..Default::default() }, 0).unwrap();
        let loaded = load(&bytes).pop().unwrap();
        let SplitResult::Pieces(parts) = split_markup(&loaded, &[p(50., 0.), p(50., 90.)]) else { panic!("saved {kind:?} did not split") };
        assert_eq!(parts.len(), 2);
        let removal = |m: &Markup| Removal { page: 0, nm: m.id.to_nm() };
        let bytes = append(bytes, &scales, &Changes { markups: &[&parts[0], &parts[1]], removed: &[removal(&source)], ..Default::default() }, 1).unwrap();
        let mut edited = load(&bytes).into_iter().find(|m| m.id == parts[0].id).unwrap();
        let controls = match &mut edited.geometry {
            Geometry::CurvedPath { controls, .. } | Geometry::CurvedPolygon { controls, .. } => controls,
            _ => panic!("curve became a sampled outline"),
        };
        controls.iter_mut().flatten().next().unwrap().y += 2.;
        let bytes = append(bytes, &scales, &Changes { markups: &[&edited], removed: &[removal(&edited)], ..Default::default() }, 2).unwrap();
        let restored = load(&bytes);
        assert_eq!(restored.len(), 2);
        for expected in [&edited, &parts[1]] {
            assert_eq!(restored.iter().find(|m| m.id == expected.id).unwrap().geometry, expected.geometry);
        }
    }
}

#[test]
fn split_volume_writes_each_pieces_area_depth_volume_and_new_perimeter() {
    use markup_model::{Scale, ScaleId, ScaleRef};
    let p = Pt::new;
    let mut scales = ScaleStore::default();
    let scale = Scale::from_ratio(ScaleId::new(), 100.).unwrap();
    let metres = scale.metres_per_point_x;
    let mut m = Markup::new(0, MarkupKind::Volume, Geometry::Polygon {
        pts: vec![p(10., 10.), p(30., 10.), p(30., 20.), p(10., 20.)], holes: vec![],
    });
    m.scale_ref = ScaleRef::Override(scale.id);
    m.extras.depth_m = Some(3.);
    scales.set_scale(scale);
    let SplitResult::Pieces(parts) = split_markup(&m, &[p(20., 0.), p(20., 30.)]) else { panic!("expected two squares") };
    let refs: Vec<_> = parts.iter().collect();
    let bytes = append(blank_page_pdf(100, 100), &scales, &Changes { markups: &refs, ..Default::default() }, 0).unwrap();
    let doc = Document::load_mem(&bytes).unwrap();
    let annots = doc.get_page_annotations(doc.get_pages()[&1]).unwrap();
    assert_eq!(annots.len(), 2);
    for annot in annots {
        let private = annot.get(b"KPDF").unwrap().as_dict().unwrap();
        let q = private.get(b"Q").unwrap().as_dict().unwrap();
        assert_eq!(private.get(b"Depth").unwrap().as_float().unwrap(), 3.);
        for (key, expected) in [(b"Area".as_slice(), 100. * metres.powi(2)), (b"Perim", 40. * metres), (b"Volume", 300. * metres.powi(2))] {
            let value = f64::from(q.get(key).unwrap().as_float().unwrap());
            assert!((value - expected).abs() < 1e-6, "{key:?}: {value} != {expected}");
        }
    }
}
