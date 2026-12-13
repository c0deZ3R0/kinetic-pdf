//! Count tools from markups - Snapshot selected vector artwork into a tool draft.
//!
//! Groups are taken whole, in page paint order. This never changes source annotations,
//! selection, document dirty state or undo. Older drawings need real geometry;
//! their stroke-padded fallback bounds are not a substitute for their artwork.
//!
//! PATH: src/app/count_from_markup.rs
//! CONSUMED BY: app context menus and count-tool creation tests.

use markup_model::{Geometry, Markup, MarkupKind, Pt};
use markup_model::count::CountMarker;

use super::context::Target;
use super::quantities::RowId;
use super::tools::{ToolKey, ToolSettings};
use super::{App, Session};

const MAX_SOURCES: usize = 256;

fn rows(session: &Session, target: Target, picked: &[RowId]) -> Option<Vec<RowId>> {
    let initial = match target {
        Target::Measurement(id) => vec![RowId::Measure(id)],
        Target::Drawing(uid) => vec![RowId::Drawing(uid)],
        Target::Picked => picked.to_vec(),
        _ => return None,
    };
    if initial.is_empty() || initial.len() > MAX_SOURCES { return None; }
    let mut result = Vec::new();
    for row in initial {
        if result.contains(&row) { continue; }
        result.push(row);
        if let RowId::Measure(id) = row {
            let members = session.group_members(id);
            if members.len() > MAX_SOURCES { return None; }
            for member in members {
                let row = RowId::Measure(member);
                if !result.contains(&row) { result.push(row); }
            }
        }
        if result.len() > MAX_SOURCES { return None; }
    }
    Some(result)
}

fn older_supported(m: &crate::domain::Markup) -> bool {
    use crate::domain::MarkupKind as K;
    matches!(m.kind, K::Pen | K::Rectangle | K::Ellipse | K::Line)
        && m.points.len() >= 2
        && m.points.iter().flatten().all(|v| v.is_finite())
}

/// Cheap eligibility for the menu: full bounded compilation happens on click.
pub(super) fn can_create(session: &Session, target: Target, picked: &[RowId]) -> bool {
    let Some(rows) = rows(session, target, picked) else { return false };
    let mut page = None;
    rows.into_iter().all(|row| {
        let source_page = match row {
            RowId::Measure(id) => {
                let Some(m) = session.measures().get(id) else { return false };
                if !CountMarker::supports_markup(m) { return false; }
                m.page as usize
            }
            RowId::Drawing(uid) => {
                let Some(entry) = session.markup(uid) else { return false };
                if !older_supported(&entry.markup) { return false; }
                entry.markup.page
            }
            RowId::Note(_) => return false,
        };
        match page {
            None => { page = Some(source_page); true }
            Some(page) => page == source_page,
        }
    })
}

fn older_markup(m: &crate::domain::Markup) -> Option<Markup> {
    if !older_supported(m) { return None; }
    use crate::domain::MarkupKind as K;
    let points: Vec<_> = m.points.iter().map(|&[x, y]| Pt::new(f64::from(x), f64::from(y))).collect();
    let a = points[0];
    let b = *points.last()?;
    let rect = markup_model::Rect::from_corners(a, b);
    let (kind, geometry) = match m.kind {
        K::Pen => (MarkupKind::Pen, Geometry::Ink { strokes: vec![points] }),
        K::Line => (MarkupKind::Line, Geometry::Line { a, b }),
        K::Rectangle => (MarkupKind::Box, Geometry::Polygon { pts: rect.corners().to_vec(), holes: Vec::new() }),
        K::Ellipse => (MarkupKind::Ellipse, Geometry::Ellipse { rect }),
        _ => return None,
    };
    let mut source = Markup::new(m.page as u32, kind, geometry);
    source.style = ToolSettings::of_drawing(m).style;
    source.meta.name = m.name.clone();
    Some(source)
}

fn settings_from(session: &Session, target: Target, picked: &[RowId]) -> Result<(ToolSettings, String), String> {
    if !can_create(session, target, picked) {
        return Err("Choose supported vector markups on one page. Groups must contain only supported shapes.".into());
    }
    // Match pages.rs: older drawings in session order, then modern shapes
    // back-to-front. Selection order must not change occlusion or width ratios.
    let selected = rows(session, target, picked).unwrap();
    let mut modern = Vec::new();
    let mut drawings = std::collections::HashSet::new();
    for row in selected {
        match row {
            RowId::Measure(id) => modern.push(session.measures().get(id).ok_or("Missing source markup")?),
            RowId::Drawing(uid) => { drawings.insert(uid); }
            RowId::Note(_) => return Err("Notes cannot be converted to count tools".into()),
        }
    }
    session.layers().sort_back_to_front(&mut modern);
    let mut sources = Vec::with_capacity(drawings.len() + modern.len());
    if !drawings.is_empty() {
        for entry in session.markups().iter().filter(|entry| drawings.contains(&entry.uid)) {
            sources.push(older_markup(&entry.markup).ok_or("Missing drawing geometry")?);
        }
    }
    sources.extend(modern.into_iter().cloned());
    let marker = CountMarker::from_markups(&sources).map_err(|e| e.to_string())?;
    let first = &sources[0];
    let mut settings = ToolSettings::new(ToolKey::Measure(super::scale::MeasureTool::Count));
    settings.style.stroke = first.style.stroke;
    settings.style.opacity = first.style.opacity;
    // The generated SVG carries the source's relative stroke widths.
    settings.style.width = 1.0;
    settings.style.width_unit = markup_model::markup::WidthUnit::Points;
    if let Some(filled) = sources.iter().find(|m| m.style.fill.is_some()) {
        settings.style.fill = filled.style.fill;
        settings.style.fill_opacity = filled.style.fill_opacity;
    }
    marker.validate_for_width(settings.style.width).map_err(|e| e.to_string())?;
    settings.style.count_marker = Some(marker);
    let name = if !first.group_name.is_empty() { first.group_name.clone() }
        else if !first.meta.name.is_empty() { first.meta.name.clone() }
        else { format!("{} count", if sources.len() > 1 { "Group" } else { first.kind.label() }) };
    Ok((settings, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Command;

    #[test]
    fn a_count_tool_draft_keeps_source_geometry_and_style_separate() {
        let (mut app, _) = super::super::tests::app_with_a_document();
        let mut source = Markup::new(0, MarkupKind::Area, Geometry::Polygon {
            pts: vec![Pt::new(100.0, 100.0), Pt::new(140.0, 100.0), Pt::new(140.0, 120.0)], holes: Vec::new(),
        });
        source.style.stroke = [1.0, 0.0, 0.0];
        source.style.fill = Some([0.0, 0.0, 1.0]);
        source.style.fill_opacity = 0.4;
        source.meta.name = "Valve".into();
        let id = source.id;
        let session = &mut app.doc.as_mut().unwrap().session;
        session.apply(Command::AddMeasure(Box::new(source)));
        let before = session.measures().get(id).unwrap().clone();
        let (settings, name) = settings_from(session, Target::Measurement(id), &[]).unwrap();
        assert_eq!(name, "Valve");
        assert_eq!(settings.style.stroke, before.style.stroke);
        assert_eq!(settings.style.fill, before.style.fill);
        assert_eq!(settings.style.fill_opacity, 0.4);
        assert_eq!(settings.style.count_marker.as_ref().unwrap().size_pt, 10.0);
        assert_eq!(session.measures().get(id), Some(&before));
        let saved = app.tools.saved_count();
        let selection = app.picked_rows();
        app.create_count_tool_from(Target::Measurement(id));
        assert!(app.tool_creator.is_some());
        assert_eq!(app.tools.saved_count(), saved);
        assert_eq!(app.picked_rows(), selection);
    }

    #[test]
    fn overlapping_sources_follow_page_stacking_not_selection_order() {
        let (mut app, _) = super::super::tests::app_with_a_document();
        let session = &mut app.doc.as_mut().unwrap().session;
        let ids = [10.0, 20.0].map(|x| {
            let mut shape = Markup::new(0, MarkupKind::Box, Geometry::Polygon {
                pts: markup_model::Rect::from_corners(Pt::new(x, 0.0), Pt::new(x + 30.0, 30.0)).corners().to_vec(), holes: vec![],
            });
            shape.style.fill = Some([0.0, 0.5, 1.0]);
            let id = shape.id;
            session.apply(Command::AddMeasure(Box::new(shape)));
            id
        });
        let mut ordered = ids.map(|id| session.measures().get(id).unwrap());
        session.layers().sort_back_to_front(&mut ordered);
        let expected = CountMarker::from_markups(&ordered.map(Clone::clone)).unwrap();
        for rows in [ids, [ids[1], ids[0]]] {
            let (settings, _) = settings_from(session, Target::Picked, &rows.map(RowId::Measure)).unwrap();
            assert_eq!(settings.style.count_marker.as_ref(), Some(&expected));
        }
    }

    #[test]
    fn selection_conversion_requires_every_member_on_one_page() {
        let (mut app, _) = super::super::tests::app_with_a_document();
        let ids = [0, 1].map(|page| {
            let m = Markup::new(page, MarkupKind::Polylength, Geometry::Polyline { pts: vec![Pt::new(10.0, 10.0), Pt::new(20.0, 20.0)] });
            let id = m.id;
            app.doc.as_mut().unwrap().session.apply(Command::AddMeasure(Box::new(m)));
            id
        });
        let session = &app.doc.as_ref().unwrap().session;
        assert!(!can_create(session, Target::Picked, &ids.map(RowId::Measure)));
        assert!(can_create(session, Target::Measurement(ids[0]), &[]));
        assert!(!can_create(session, Target::Picked, &[RowId::Measure(ids[0]), RowId::Note(123)]));
        assert!(!can_create(session, Target::Page, &[]));
    }

    #[test]
    fn older_drawings_need_real_points_not_padded_bounds() {
        let mut drawing = crate::domain::Markup {
            key: None, page: 0, kind: crate::domain::MarkupKind::Rectangle,
            points: vec![[10.0, 20.0], [30.0, 40.0]],
            bounds: crate::domain::PdfBox { left: 8.0, bottom: 18.0, right: 32.0, top: 42.0 },
            color: [0.0; 3], width: 2.0, style: Default::default(), name: String::new(), comment: String::new(), author: String::new(),
        };
        for kind in [crate::domain::MarkupKind::Rectangle, crate::domain::MarkupKind::Ellipse, crate::domain::MarkupKind::Pen, crate::domain::MarkupKind::Line] {
            drawing.kind = kind;
            let m = older_markup(&drawing).unwrap();
            assert_eq!(m.geometry.bounds().unwrap(), markup_model::Rect::from_corners(Pt::new(10.0, 20.0), Pt::new(30.0, 40.0)));
            CountMarker::from_markups(&[m]).unwrap();
        }
        drawing.points.clear();
        assert!(older_markup(&drawing).is_none());
    }
}

impl App {
    pub(super) fn create_count_tool_from(&mut self, target: Target) {
        let picked = self.picked_rows();
        let result = self.doc.as_ref().ok_or_else(|| "Open a document first".to_owned())
            .and_then(|doc| settings_from(&doc.session, target, &picked));
        match result {
            Ok((settings, name)) => self.open_tool_creator_from(ToolKey::Measure(super::scale::MeasureTool::Count), settings, name),
            Err(error) => self.toast(format!("Can't create a count tool: {error}")),
        }
    }
}
