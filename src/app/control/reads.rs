//! Positioned reads - read_text, search_results and list_annotations.
//!
//! Answers the read commands that return geometry. Text boxes and search quads
//! are clipped to the page's exact visible box and are valid `add_highlights`
//! input; annotation bounds are geometry extents. Work is bounded: filters and
//! paging run before response objects are built, and each response has an
//! item, box and byte budget (`crate::control::text`). Runs on the UI thread;
//! text and geometry come from the worker, never from PDFium here.
//!
//! PATH: src/app/control/reads.rs
//! CONSUMED BY: src/app/control.rs (control_dispatch)
use super::*;
use crate::control::text;
use crate::domain::MeasureMarkup;
use crate::session::MarkupEntry;

const DEFAULT_RESULTS: u32 = 100;
const DEFAULT_ANNOTATIONS: u32 = 200;
const MAX_ITEMS: u32 = 1_000;

fn checked_items(limit: Option<u32>, default: u32) -> std::result::Result<usize, Error> {
    let limit = limit.unwrap_or(default);
    if limit == 0 || limit > MAX_ITEMS {
        return Err(invalid(format!("limit must be between 1 and {MAX_ITEMS}")));
    }
    Ok(limit as usize)
}

fn overlaps(b: &PdfBox, r: &PdfBox) -> bool {
    b.left <= r.right && b.right >= r.left && b.bottom <= r.top && b.top >= r.bottom
}

fn paging(command: &str, offset: usize, total: usize, next: Option<usize>, same: &str) -> api::Paging {
    api::Paging {
        total,
        offset,
        next_offset: next,
        truncated: next.is_some(),
        note: next.map(|end| text::continuation(command, "items", offset, end, total, same)),
    }
}

enum Entry<'a> {
    Highlight(&'a HighlightEntry),
    Markup(&'a MarkupEntry),
    Measure(&'a MeasureMarkup),
}

impl App {
    pub(super) fn control_read_text(&mut self, page: u32, options: text::Options) -> std::result::Result<(Option<api::Data>, Option<api::Operation>), Error> {
        self.control_idle()?;
        let sheet = self.control_page(page)?;
        text::checked_limit(&options)?;
        let doc = self.doc.as_ref().unwrap();
        let file_page = doc.sheet_page(sheet).unwrap();
        // A sheet's extra turns leave its visible box unchanged.
        let geometry = doc.sheet_geometry(sheet);
        if !doc.in_file(file_page) {
            return Ok((Some(api::Data::Text(text::read(page as usize, None, geometry, options)?)), None));
        }
        if let Some(chars) = doc.selectable_text(file_page) {
            // Erasures are already removed, matching what selection offers.
            // The worker reads a page's geometry with its text, so both are here.
            return Ok((Some(api::Data::Text(text::read(page as usize, Some(&chars), geometry, options)?)), None));
        }
        self.control.operation_slot()?;
        self.tx
            .send(Request::ExtractText { generation: doc.generation, page: file_page })
            .map_err(|_| Error::new(ErrorCode::Unavailable, "PDF worker has stopped"))?;
        Ok((None, Some(self.control.begin(Wait::Text(file_page), doc.generation))))
    }

    pub(super) fn control_search_results(&mut self, offset: u32, limit: Option<u32>) -> std::result::Result<api::Data, Error> {
        let limit = checked_items(limit, DEFAULT_RESULTS)?;
        let doc = self.control_document()?;
        // Results must match the document they are reported against: a
        // changed erasure set or find text restarts the search next frame.
        if self.search.erasures != doc.session.erasures() || self.search.query != self.search.sent {
            return Err(Error::new(ErrorCode::Busy, "The search is restarting after a document or query change; call find or retry search_results shortly"));
        }
        let hits = &self.search.hits;
        let geometry = |page: usize| doc.geometry.get(page).copied().flatten();
        let window = offset as usize..hits.len().min((offset as usize).saturating_add(limit));
        if hits.get(window.clone()).is_some_and(|w| w.iter().any(|h| geometry(h.page).is_none())) {
            return Err(Error::new(ErrorCode::Busy, "Page geometry for these results is still loading; retry shortly"));
        }
        let (results, next) = text::window(hits.len(), offset as usize, limit, |i| {
            let hit = &hits[i];
            let crop = geometry(hit.page).unwrap().bounds;
            let quads: Vec<_> = hit.quads.iter().filter_map(|&q| text::placeable(q, crop)).collect();
            let boxes = quads.len();
            let result = api::SearchResult {
                index: i + 1,
                page: doc.first_sheet_showing(hit.page).map(|p| p + 1),
                matched: hit.matched.clone(),
                before: hit.before.clone(),
                after: hit.after.clone(),
                off_page: quads.is_empty(),
                quads,
            };
            (result, boxes)
        })?;
        Ok(api::Data::Search {
            results,
            complete: self.search.done,
            paging: paging("search_results", offset as usize, hits.len(), next, "query"),
        })
    }

    pub(super) fn control_annotations(&mut self, page: Option<u32>, region: Option<api::PdfRect>, offset: u32, limit: Option<u32>) -> std::result::Result<api::Data, Error> {
        self.want_measurements();
        let limit = checked_items(limit, DEFAULT_ANNOTATIONS)?;
        if region.is_some() && page.is_none() {
            return Err(invalid("A region filter needs a page"));
        }
        let region = region.map(checked_rect).transpose()?;
        let sheet = page.map(|p| self.control_page(p)).transpose()?;
        let doc = self.control_document()?;
        let only = sheet.and_then(|s| doc.sheet_page(s));
        let measure_box = |m: &MeasureMarkup| {
            m.geometry.bounds().map(|r| PdfBox { left: r.min.x as f32, bottom: r.min.y as f32, right: r.max.x as f32, top: r.max.y as f32 })
        };
        let union = |quads: &[PdfBox]| {
            quads.iter().copied().reduce(|a, b| PdfBox { left: a.left.min(b.left), bottom: a.bottom.min(b.bottom), right: a.right.max(b.right), top: a.top.max(b.top) })
        };
        let place = |entry: &Entry| -> (usize, Option<PdfBox>) {
            match entry {
                Entry::Highlight(e) => (e.hl.page, union(&e.hl.quads)),
                Entry::Markup(e) => (e.markup.page, Some(e.markup.bounds).filter(|b| !b.is_empty())),
                Entry::Measure(m) => (m.page as usize, measure_box(m)),
            }
        };
        // Filter on references first; only the returned window is cloned.
        let entries: Vec<(Entry, usize, Option<PdfBox>)> = doc
            .session
            .highlights()
            .iter()
            .map(Entry::Highlight)
            .chain(doc.session.markups().iter().map(Entry::Markup))
            .chain(doc.session.measures().iter().map(|(m, _)| Entry::Measure(m)))
            .map(|entry| {
                let (file_page, bounds) = place(&entry);
                (entry, file_page, bounds)
            })
            .filter(|(_, file_page, bounds)| {
                only.is_none_or(|p| p == *file_page) && region.is_none_or(|r| bounds.is_some_and(|b| overlaps(&b, &r)))
            })
            .collect();
        let (items, next) = text::window(entries.len(), offset as usize, limit, |i| {
            let (entry, file_page, bounds) = &entries[i];
            // A filtered read names the sheet asked for, even when an earlier
            // sheet duplicates the same page.
            let page = match sheet {
                Some(s) => Some(s + 1),
                None => doc.first_sheet_showing(*file_page).map(|p| p + 1),
            };
            let (id, kind, comment, can_reshape) = match entry {
                Entry::Highlight(e) => (e.uid.to_string(), "highlight".to_string(), e.hl.comment.clone(), false),
                Entry::Markup(e) => (e.uid.to_string(), e.markup.kind.label().to_string(), e.markup.comment.clone(), e.markup.key.is_none()),
                Entry::Measure(m) => (m.id.to_nm(), format!("{:?}", m.kind), m.meta.label.clone(), true),
            };
            let item = api::Annotation { id, page, kind, comment, can_reshape, bounds: bounds.map(text::extent) };
            (item, 1)
        })?;
        Ok(api::Data::Annotations {
            items,
            complete: doc.highlights_done && doc.measurements == MeasureRead::Ready,
            paging: paging("list_annotations", offset as usize, entries.len(), next, "page and region"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::tests::app_with_a_document;
    use super::*;
    use crate::domain::Erasure;
    use api::{Command as C, PdfRect, TextDetail};

    const CROP: PdfBox = PdfBox { left: 30.0, bottom: 40.0, right: 570.0, top: 760.0 };

    fn run(app: &mut App, command: C) -> api::Result {
        app.execute_control(api::Request { command, target: app.control_state().document })
    }
    fn glyphs(s: &str, x: f32, y: f32) -> Vec<TextChar> {
        s.chars()
            .enumerate()
            .map(|(i, ch)| TextChar { ch, bounds: Some(PdfBox { left: x + 7.0 * i as f32, bottom: y, right: x + 7.0 * (i + 1) as f32, top: y + 14.0 }), ink_bounds: None })
            .collect()
    }
    fn page_text() -> Vec<TextChar> {
        let mut chars = glyphs("GRID C", 100.0, 700.0);
        chars.push(TextChar { ch: '\n', bounds: None, ink_bounds: None });
        // Runs off the visible box's right edge at 570.
        chars.extend(glyphs("EDGE", 545.0, 400.0));
        chars.push(TextChar { ch: '\n', bounds: None, ink_bounds: None });
        // Wholly left of the visible box.
        chars.extend(glyphs("GONE", 0.0, 10.0));
        chars
    }
    fn read(page: u32, detail: TextDetail) -> C {
        C::ReadText { page, detail, region: None, offset: 0, limit: None }
    }
    fn text_of(response: api::Response) -> text::TextRead {
        match response.data {
            Some(api::Data::Text(read)) => read,
            other => panic!("expected text, got {other:?}"),
        }
    }
    fn annotations(app: &mut App, page: Option<u32>, region: Option<PdfRect>) -> (Vec<api::Annotation>, api::Paging) {
        match run(app, C::ListAnnotations { page, region, offset: 0, limit: None }).unwrap().data {
            Some(api::Data::Annotations { items, paging, .. }) => (items, paging),
            other => panic!("expected annotations, got {other:?}"),
        }
    }
    fn highlight(app: &mut App, page: u32, quads: Vec<PdfRect>) -> String {
        match run(app, C::AddHighlights { placements: vec![api::HighlightPlacement { page, quads }], comment: String::new(), color: [1.0, 1.0, 0.0] }).unwrap().data {
            Some(api::Data::Identifiers(ids)) => ids[0].clone(),
            other => panic!("expected an id, got {other:?}"),
        }
    }
    fn load(app: &mut App, page: usize) {
        let doc = app.doc.as_mut().unwrap();
        doc.geometry[page] = Some(PageGeometry { rotation: 1, bounds: CROP });
        doc.text.insert(page, page_text());
    }

    #[test]
    fn read_positions_round_trip_into_highlights_on_rotated_cropped_pages() {
        let (mut app, _) = app_with_a_document();
        let chars = page_text();
        for rotation in 0..4 {
            load(&mut app, 0);
            app.doc.as_mut().unwrap().geometry[0] = Some(PageGeometry { rotation, bounds: CROP });
            let read = text_of(run(&mut app, read(1, TextDetail::Words)).unwrap());
            assert_eq!(read.page_bounds, Some(text::rect(CROP)));
            let texts: Vec<_> = read.lines.iter().map(|l| l.text.as_str()).collect();
            assert_eq!(texts, ["GRID C", "EDGE", "GONE"]);
            assert_eq!(read.lines[1].bounds.unwrap().right, 570.0, "clamped so add_highlights accepts it");
            assert!(read.lines[2].off_page && read.lines[2].bounds.is_none(), "off-page text is readable but not placeable");
            let word = read.lines[0].words.as_ref().unwrap()[1].bounds.unwrap();
            for (quad, expected) in [(read.lines[0].bounds.unwrap(), "GRID C"), (read.lines[1].bounds.unwrap(), "EDGE"), (word, "C")] {
                let id = highlight(&mut app, 1, vec![quad]);
                let stored = &app.doc.as_ref().unwrap().session.highlight(id.parse().unwrap()).unwrap().hl.quads;
                assert_eq!(crate::selection::text_in_quads(&chars, stored), expected);
                let (items, _) = annotations(&mut app, Some(1), Some(quad));
                let item = items.iter().find(|a| a.id == id).expect("listed by page and region");
                assert_eq!((item.bounds, item.page), (Some(quad), Some(1)));
            }
        }
        let (items, _) = annotations(&mut app, Some(2), None);
        assert!(items.is_empty());
        let unpaged = C::ListAnnotations { page: None, region: Some(PdfRect { left: 0.0, bottom: 0.0, right: 1.0, top: 1.0 }), offset: 0, limit: None };
        assert!(run(&mut app, unpaged).is_err());
        app.doc.as_mut().unwrap().text.insert(1, vec![TextChar { ch: ' ', bounds: None, ink_bounds: None }]);
        assert_eq!(text_of(run(&mut app, read(2, TextDetail::Text)).unwrap()).text_layer, text::TextLayer::None);
    }

    #[test]
    fn positions_and_search_quads_wait_for_the_visible_box_and_current_search() {
        let (mut app, _) = app_with_a_document();
        load(&mut app, 0);
        app.doc.as_mut().unwrap().geometry[0] = None;
        assert_eq!(run(&mut app, read(1, TextDetail::Lines)).unwrap_err().code, ErrorCode::Busy);
        assert!(run(&mut app, read(1, TextDetail::Text)).is_ok(), "plain text needs no geometry");
        let chars = page_text();
        let hit = |range: std::ops::Range<usize>| SearchHit { page: 0, quads: crate::selection::bands(&chars, range), before: String::new(), matched: String::new(), after: String::new() };
        app.search.query = "GRID".into();
        app.search.sent = "GRID".into();
        app.search.erasures = Vec::new();
        app.search.hits = vec![hit(0..4), hit(12..16)];
        app.search.done = true;
        let results = || C::SearchResults { offset: 0, limit: None };
        assert_eq!(run(&mut app, results()).unwrap_err().code, ErrorCode::Busy, "no quads before the crop is known");
        app.doc.as_mut().unwrap().geometry[0] = Some(PageGeometry { rotation: 0, bounds: CROP });
        let Some(api::Data::Search { results: found, paging, .. }) = run(&mut app, results()).unwrap().data else { panic!("missing search") };
        assert_eq!(paging.total, 2);
        assert_eq!(found[0].quads, vec![PdfRect { left: 100.0, bottom: 700.0, right: 128.0, top: 714.0 }]);
        assert!(!found[0].off_page);
        assert!(found[1].off_page && found[1].quads.is_empty(), "a match off the visible page offers nothing to highlight");
        // An erasure changes what the search would find: old quads are not
        // reported against the new target.
        app.doc.as_mut().unwrap().session.apply(Command::Erase(Erasure { page: 0, layer: None, region: vec![[90.0, 690.0], [140.0, 690.0], [140.0, 720.0], [90.0, 720.0]] }));
        assert_eq!(run(&mut app, results()).unwrap_err().code, ErrorCode::Busy);
        app.search.erasures = app.doc.as_ref().unwrap().session.erasures().to_vec();
        app.search.query = "GRIDS".into();
        assert_eq!(run(&mut app, results()).unwrap_err().code, ErrorCode::Busy, "a pending find text replaces these results");
    }

    #[test]
    fn duplicated_turned_sheets_share_positions_and_listings_name_the_requested_sheet() {
        let (mut app, _) = app_with_a_document();
        load(&mut app, 0);
        app.sheets_mut(|a| {
            a.click(0, false, false);
            a.duplicate();
            a.rotate(1);
        });
        assert_eq!(app.doc.as_ref().unwrap().arrange.sheets()[1].turns(), 1);
        let first = text_of(run(&mut app, read(1, TextDetail::Words)).unwrap());
        let copy = text_of(run(&mut app, read(2, TextDetail::Words)).unwrap());
        assert_eq!((first.lines[0].id.as_str(), copy.lines[0].id.as_str()), ("p1-l0", "p2-l0"));
        for (a, b) in first.lines.iter().zip(&copy.lines) {
            assert_eq!((a.bounds, &a.words), (b.bounds, &b.words), "same PDF space whatever the sheet's turns");
        }
        let id = highlight(&mut app, 2, vec![copy.lines[0].bounds.unwrap()]);
        for page in [1, 2] {
            let (items, _) = annotations(&mut app, Some(page), None);
            assert_eq!(items.iter().filter(|a| a.id == id).map(|a| a.page).collect::<Vec<_>>(), vec![Some(page as usize)]);
        }
        let (all, _) = annotations(&mut app, None, None);
        assert_eq!(all.iter().find(|a| a.id == id).unwrap().page, Some(1), "unfiltered reads name the first sheet");

        // A blank page answers from its own size: no extraction, exact bounds.
        run(&mut app, C::Sheets { request: crate::control::sheets::Request::InsertBlank { at: 3, size: [300.125, 400.375] } }).unwrap();
        let blank = run(&mut app, read(3, TextDetail::Words)).unwrap();
        assert!(blank.operation.is_none());
        let blank = text_of(blank);
        assert_eq!(blank.text_layer, text::TextLayer::None);
        assert_eq!(blank.page_bounds, Some(PdfRect { left: 0.0, bottom: 0.0, right: 300.125, top: 400.375 }));
    }

    #[test]
    fn annotation_bounds_are_extents_and_listings_page_forward() {
        let (mut app, _) = app_with_a_document();
        app.doc.as_mut().unwrap().measurements = MeasureRead::Ready;
        app.doc.as_mut().unwrap().geometry[0] = Some(PageGeometry { rotation: 0, bounds: CROP });
        let line = markup_model::Geometry::Line { a: markup_model::Pt::new(100.0, 200.0), b: markup_model::Pt::new(190.0, 200.0) };
        let measure = markup_model::Markup::new(0, markup_model::MarkupKind::Length, line);
        let nm = measure.id.to_nm();
        app.doc.as_mut().unwrap().session.apply(Command::AddMeasure(Box::new(measure)));
        let near = PdfRect { left: 90.0, bottom: 195.0, right: 110.0, top: 205.0 };
        let (items, _) = annotations(&mut app, Some(1), Some(near));
        let item = items.iter().find(|a| a.id == nm).expect("a horizontal measurement overlaps the region");
        assert_eq!(item.bounds, Some(PdfRect { left: 100.0, bottom: 200.0, right: 190.0, top: 200.0 }), "zero height: a location, not a quad");
        for i in 0..4 {
            let y = 300.0 + 30.0 * i as f32;
            highlight(&mut app, 1, vec![PdfRect { left: 100.0, bottom: y, right: 200.0, top: y + 10.0 }]);
        }
        let mut offset = 0;
        let mut seen = Vec::new();
        loop {
            let Some(api::Data::Annotations { items, paging, .. }) = run(&mut app, C::ListAnnotations { page: Some(1), region: None, offset, limit: Some(2) }).unwrap().data else { panic!() };
            assert_eq!(paging.total, 5);
            seen.extend(items.into_iter().map(|a| a.id));
            match paging.next_offset {
                Some(next) => {
                    assert!(paging.truncated && paging.note.unwrap().contains(&format!("offset {next}")));
                    offset = next as u32;
                }
                None => break,
            }
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 5);
        assert!(run(&mut app, C::ListAnnotations { page: Some(1), region: None, offset: 0, limit: Some(0) }).is_err());
    }

    #[test]
    fn requests_without_new_read_fields_keep_working() {
        let parse = |json: serde_json::Value| serde_json::from_value::<api::Request>(serde_json::json!({"command": json, "target": null}));
        assert!(matches!(parse(serde_json::json!({"command":"read_text","page":1})).unwrap().command, C::ReadText { detail: TextDetail::Text, region: None, offset: 0, limit: None, .. }));
        assert!(matches!(parse(serde_json::json!({"command":"list_annotations"})).unwrap().command, C::ListAnnotations { page: None, region: None, offset: 0, limit: None }));
        assert!(matches!(parse(serde_json::json!({"command":"search_results"})).unwrap().command, C::SearchResults { offset: 0, limit: None }));
        assert!(parse(serde_json::json!({"command":"read_text","page":1,"detial":"lines"})).is_err(), "unknown fields are still rejected");
    }
}
