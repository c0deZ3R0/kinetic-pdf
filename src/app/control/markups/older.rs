//! Edits and geometry changes for highlights and drawings held the older way.
//!
//! Markups `list` gives these numeric ids (`highlight` and `drawing` kinds). They change through the Session
//! commands the Quantities table and details panel use: `EditNote` for the note
//! (and a new highlight's colour), `SetAuthor`, and for a drawing this session
//! made, `Restyle`, `MoveMarkup` and `Reshape`. What the file already draws keeps
//! its appearance, place and shape, because the file's own appearance would keep
//! showing them; those changes are refused with that reason rather than skipped.
//! An editable older drawing stores its line width in screen pixels only.
//!
//! PATH: src/app/control/markups/older.rs
//! CONSUMED BY: src/app/control/markups/edit.rs (edit, reshape)
use super::place;
use super::*;
use crate::app::tools::{ToolKey, ToolSettings};
use crate::control::markups::{Edit, GeometryChange, Reshape};
use crate::session::Look;

fn held_by_the_file() -> Error {
    Error::new(ErrorCode::Unavailable, "The file draws this item, so its look, place and shape stay as the file has them; its note and author can change")
}

/// Fields only measurements and shapes on layers have.
fn refuse_measure_fields(item: &Edit) -> Result<(), Error> {
    let measure_only = [
        ("item_code", item.item_code.is_some()),
        ("layer", item.layer.is_some()),
        ("depth_m", item.depth_m.is_some()),
        ("slope_degrees", item.slope_degrees.is_some()),
        ("markdown_source", item.markdown_source.is_some()),
    ];
    match measure_only.iter().find(|(_, given)| *given) {
        Some((field, _)) => Err(Error::new(ErrorCode::Unsupported, format!("Highlights and older drawings have no {field}"))),
        None => Ok(()),
    }
}

/// A highlight's colour from a settings patch, which may only change `style.stroke`.
fn patched_colour(colour: [f32; 3], patch: &serde_json::Value) -> Result<[f32; 3], Error> {
    let mut initial = ToolSettings::new(ToolKey::Highlight);
    initial.style.stroke = colour;
    let patched = crate::app::control::tools::patched_settings(initial.clone(), patch.clone())?;
    let mut expected = initial;
    expected.style.stroke = patched.style.stroke;
    if patched != expected {
        return Err(invalid("A highlight's settings take only style.stroke, its colour"));
    }
    Ok(patched.style.stroke)
}

impl App {
    /// The Session changes that make `item` on a highlight or older drawing.
    pub(super) fn edited_older(&self, row: RowId, item: &Edit) -> Result<Vec<Command>, Error> {
        refuse_measure_fields(item)?;
        for text in [&item.label, &item.name, &item.author].into_iter().flatten() {
            if text.len() > place::MOST_LABEL {
                return Err(invalid("Text fields may be at most 100,000 bytes"));
            }
        }
        let session = &self.control_document()?.session;
        let (uid, mut commands) = match row {
            RowId::Note(uid) => (uid, self.edited_highlight(session.highlight(uid).unwrap(), item)?),
            RowId::Drawing(uid) => (uid, self.edited_drawing(session.markup(uid).unwrap(), item)?),
            RowId::Measure(_) => unreachable!("measurements are edited as measurements"),
        };
        if let Some(author) = &item.author {
            commands.push(Command::SetAuthor { uid, author: author.clone() });
        }
        Ok(commands)
    }

    fn edited_highlight(&self, entry: &crate::session::HighlightEntry, item: &Edit) -> Result<Vec<Command>, Error> {
        if item.name.is_some() || item.preset.is_some() {
            return Err(Error::new(ErrorCode::Unsupported, "Highlights have no name or preset; change the note (label), colour or author"));
        }
        let colour = match &item.settings {
            Some(patch) => patched_colour(entry.hl.color, patch)?,
            None => entry.hl.color,
        };
        if colour != entry.hl.color && !entry.is_new() {
            return Err(held_by_the_file());
        }
        if item.label.is_none() && colour == entry.hl.color {
            return Ok(Vec::new());
        }
        let comment = item.label.clone().unwrap_or_else(|| entry.hl.comment.clone());
        Ok(vec![Command::EditNote { uid: entry.uid, comment, color: colour }])
    }

    fn edited_drawing(&self, entry: &crate::session::MarkupEntry, item: &Edit) -> Result<Vec<Command>, Error> {
        let restyles = item.name.is_some() || item.settings.is_some() || item.preset.is_some();
        if !restyles {
            let note = item.label.as_ref().map(|comment| Command::EditNote { uid: entry.uid, comment: comment.clone(), color: entry.markup.color });
            return Ok(note.into_iter().collect());
        }
        if entry.markup.key.is_some() {
            return Err(held_by_the_file());
        }
        let mut markup = entry.markup.clone();
        if let Some(preset) = &item.preset {
            let saved = self.saved_preset(preset)?;
            if saved.key() != Some(ToolKey::Draw(markup.kind)) {
                return Err(invalid(format!("Preset {} draws {}, which does not match this {}", preset.name, saved.key, markup.kind.label().to_lowercase())));
            }
            saved.settings.apply_to_drawing(&mut markup);
        }
        if let Some(patch) = &item.settings {
            let initial = ToolSettings::of_drawing(&markup);
            let settings = crate::app::control::tools::patched_settings(initial.clone(), patch.clone())?;
            if settings.style.width_unit != initial.style.width_unit {
                return Err(invalid("An older drawing's width is fixed to ScreenPixels; it cannot use Points"));
            }
            let fill = markup.style.fill;
            settings.apply_to_drawing(&mut markup);
            // The preset adapter clears fill on open shapes. A selective
            // restyle must not clear a stored fill just because it edited a line.
            if patch.pointer("/style/fill").is_none() { markup.style.fill = fill; }
        }
        if let Some(name) = &item.name {
            markup.name = name.clone();
        }
        if let Some(label) = &item.label {
            markup.comment = label.clone();
        }
        let look = Look { color: markup.color, width: markup.width, style: markup.style, name: markup.name, comment: markup.comment };
        Ok(vec![Command::Restyle { uid: entry.uid, look: Box::new(look) }])
    }

    /// The Session change that moves or redraws a drawing this session made.
    pub(super) fn reshaped_older(&self, row: RowId, item: &Reshape) -> Result<Command, Error> {
        let RowId::Drawing(uid) = row else {
            return Err(Error::new(ErrorCode::Unsupported, "Highlights follow their text; delete the highlight and place a new one"));
        };
        let doc = self.control_document()?;
        let entry = doc.session.markup(uid).unwrap();
        if entry.markup.key.is_some() {
            return Err(held_by_the_file());
        }
        let sheet = self.control_page(item.page)?;
        if doc.sheet_page(sheet) != Some(entry.markup.page) {
            return Err(invalid(format!("Page {} does not show {}; use a page that does", item.page, item.id)));
        }
        let geometry = doc.sheet_geometry(sheet).ok_or_else(|| Error::new(ErrorCode::Busy, "Page geometry is loading; read the page and retry"))?;
        match &item.change {
            GeometryChange::Move { by } => {
                if !by.iter().all(|n| n.is_finite()) {
                    return Err(invalid("by must be two finite numbers of PDF points"));
                }
                let moved = entry.markup.points.iter().map(|p| [p[0] + by[0], p[1] + by[1]]);
                if !moved.into_iter().all(|[x, y]| geometry.bounds.contains(x, y)) {
                    return Err(invalid("The change takes the item off the visible page; keep it inside page_bounds"));
                }
                Ok(Command::MoveMarkup { uid, by: *by })
            }
            GeometryChange::Replace { anchor } => {
                let (resolved, _) = self.resolve_on_sheet(sheet, anchor)?;
                place::drawing(entry.markup.kind, &resolved.points, entry.markup.page)?;
                Ok(Command::Reshape { uid, points: resolved.points })
            }
            _ => Err(Error::new(ErrorCode::Unsupported, "Older drawings have no cutouts or marks; replace their points or move them")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app_with_a_document;
    use crate::control::markups::{Anchor, Request};
    use crate::domain::{AnnotKey, DrawStyle, Highlight, Markup as Drawing, MarkupKind as DrawKind};

    const PAGE: PdfBox = PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 };

    fn highlight(key: Option<AnnotKey>, comment: &str) -> Highlight {
        let quads = vec![PdfBox { left: 10.0, bottom: 10.0, right: 100.0, top: 30.0 }];
        Highlight { key, page: 0, quads, color: [1.0, 1.0, 0.0], comment: comment.into(), author: String::new(), snippet: String::new() }
    }

    fn rectangle(key: Option<AnnotKey>, points: Vec<[f32; 2]>) -> Drawing {
        let bounds = crate::markup::bounds(DrawKind::Rectangle, &points, 2.0);
        let (color, width, style) = ([1.0, 0.0, 0.0], 2.0, DrawStyle::default());
        Drawing { key, page: 0, kind: DrawKind::Rectangle, points, bounds, color, width, style, name: String::new(), comment: String::new(), author: String::new() }
    }

    /// A page with a highlight and a drawing the file holds, and one of each made
    /// this session. Ids: file highlight, file drawing, new highlight, new drawing.
    fn setup() -> (App, [String; 4]) {
        let (mut app, _) = app_with_a_document();
        let doc = app.doc.as_mut().unwrap();
        doc.measurements = MeasureRead::Ready;
        doc.geometry[0] = Some(PageGeometry { rotation: 0, bounds: PAGE });
        let file_key = |index| Some(AnnotKey { page: 0, index });
        doc.session.load(vec![highlight(file_key(0), "from the file")], vec![rectangle(file_key(1), Vec::new())]);
        doc.session.apply(Command::AddHighlights(vec![highlight(None, "new")]));
        doc.session.apply(Command::AddMarkup(rectangle(None, vec![[100.0, 100.0], [200.0, 150.0]])));
        let session = &doc.session;
        let uid = |filed: bool| session.highlights().iter().find(|h| h.is_new() != filed).unwrap().uid.to_string();
        let drawing = |filed: bool| session.markups().iter().find(|m| m.markup.key.is_some() == filed).unwrap().uid.to_string();
        let ids = [uid(true), drawing(true), uid(false), drawing(false)];
        (app, ids)
    }

    fn run(app: &mut App, request: Request) -> Result<Reply, Error> {
        let target = app.control_state().document;
        let response = app.execute_control(api::Request { command: api::Command::Markups { request }, target })?;
        let Some(api::Data::Markups(reply)) = response.data else { panic!("no markups reply") };
        Ok(reply)
    }

    fn edit(id: &str) -> Edit {
        Edit { id: id.into(), preset: None, settings: None, markdown_source: None, label: None, name: None, author: None, item_code: None, layer: None, depth_m: None, slope_degrees: None }
    }

    fn edit_one(app: &mut App, item: Edit) -> Result<Reply, Error> {
        run(app, Request::Edit { items: vec![item], validate_only: false })
    }

    fn uid(id: &str) -> u64 {
        id.parse().unwrap()
    }

    #[test]
    fn notes_authors_and_the_look_of_new_items_change_as_the_quantities_table_changes_them() {
        let (mut app, [filed_note, filed_drawing, new_note, new_drawing]) = setup();
        let blue = serde_json::json!({"style": {"stroke": [0.0, 0.0, 1.0]}});
        let items = vec![
            Edit { label: Some("Checked".into()), author: Some("Reviewer".into()), ..edit(&filed_note) },
            Edit { label: Some("Fence".into()), ..edit(&filed_drawing) },
            Edit { settings: Some(blue.clone()), ..edit(&new_note) },
            Edit { name: Some("Shed".into()), settings: Some(serde_json::json!({"style": {"width": 4.0}})), ..edit(&new_drawing) },
        ];
        run(&mut app, Request::Edit { items, validate_only: false }).unwrap();
        let session = &app.doc.as_ref().unwrap().session;
        let note = &session.highlight(uid(&filed_note)).unwrap().hl;
        assert_eq!((note.comment.as_str(), note.author.as_str()), ("Checked", "Reviewer"));
        assert_eq!(session.markup(uid(&filed_drawing)).unwrap().markup.comment, "Fence");
        assert_eq!(session.highlight(uid(&new_note)).unwrap().hl.color, [0.0, 0.0, 1.0]);
        let drawn = &session.markup(uid(&new_drawing)).unwrap().markup;
        assert_eq!((drawn.name.as_str(), drawn.width), ("Shed", 4.0));
        app.doc.as_mut().unwrap().session.undo();
        let session = &app.doc.as_ref().unwrap().session;
        assert_eq!(session.highlight(uid(&filed_note)).unwrap().hl.comment, "from the file", "one undo step");
        assert_eq!(session.markup(uid(&new_drawing)).unwrap().markup.width, 2.0);

        let refused = |app: &mut App, item: Edit| edit_one(app, item).unwrap_err().code;
        assert_eq!(refused(&mut app, Edit { settings: Some(blue), ..edit(&filed_note) }), ErrorCode::Unavailable, "the file keeps its colour");
        assert_eq!(refused(&mut app, Edit { name: Some("Gate".into()), ..edit(&filed_drawing) }), ErrorCode::Unavailable);
        assert_eq!(refused(&mut app, Edit { layer: Some("Default".into()), ..edit(&new_note) }), ErrorCode::Unsupported);
        assert_eq!(refused(&mut app, Edit { name: Some("Note".into()), ..edit(&new_note) }), ErrorCode::Unsupported);
        let width = serde_json::json!({"style": {"width": 3.0}});
        assert_eq!(refused(&mut app, Edit { settings: Some(width), ..edit(&new_note) }), ErrorCode::InvalidParameters, "only the colour");
    }

    #[test]
    fn list_shows_highlights_and_older_drawings_beside_measurements() {
        let (mut app, [filed_note, filed_drawing, new_note, new_drawing]) = setup();
        let list = |kinds: &[&str]| Request::List { page: Some(1), region: None, layer: None, kinds: kinds.iter().map(|k| k.to_string()).collect(), preset: None, label: None, vertices: true, totals: None, offset: 0, limit: None };
        let Reply::Listed { items, loading, .. } = run(&mut app, list(&[])).unwrap() else { panic!() };
        assert!(loading, "the test document's highlights are never all read");
        let found = |id: &str| items.iter().find(|item| item.id == id).unwrap();
        assert_eq!((found(&filed_note).kind.as_str(), found(&filed_note).file_drawn), ("highlight", true));
        assert_eq!((found(&new_note).label.as_str(), found(&new_note).file_drawn), ("new", false));
        assert_eq!(found(&new_note).vertices.as_ref().unwrap()[0].len(), 4, "a band's corners");
        assert_eq!((found(&new_drawing).kind.as_str(), found(&new_drawing).tool.as_deref()), ("drawing", Some("draw.rectangle")));
        assert!(found(&filed_drawing).file_drawn && found(&new_drawing).layer.is_none());
        let Reply::Listed { items, .. } = run(&mut app, list(&["highlight"])).unwrap() else { panic!() };
        assert_eq!(items.len(), 2);
        let Reply::Listed { items, .. } = run(&mut app, list(&["draw.rectangle"])).unwrap() else { panic!() };
        assert_eq!(items.len(), 2, "a tool kind matches older drawings too");
    }

    #[test]
    fn drawings_this_session_made_move_and_take_new_points_and_the_files_do_not() {
        let (mut app, [filed_note, filed_drawing, _, new_drawing]) = setup();
        let reshape = |id: &str, change| crate::control::markups::Reshape { id: id.into(), page: 1, change };
        let points = |points: Vec<[f32; 2]>| Anchor::PdfPoints { points };
        let items = vec![reshape(&new_drawing, GeometryChange::Move { by: [10.0, 5.0] })];
        run(&mut app, Request::Reshape { items, validate_only: false }).unwrap();
        let drawn = |app: &App| app.doc.as_ref().unwrap().session.markup(uid(&new_drawing)).unwrap().markup.points.clone();
        assert_eq!(drawn(&app), [[110.0, 105.0], [210.0, 155.0]]);
        let items = vec![reshape(&new_drawing, GeometryChange::Replace { anchor: points(vec![[300.0, 300.0], [350.0, 380.0]]) })];
        run(&mut app, Request::Reshape { items, validate_only: false }).unwrap();
        assert_eq!(drawn(&app), [[300.0, 300.0], [350.0, 380.0]]);
        app.doc.as_mut().unwrap().session.undo();
        assert_eq!(drawn(&app), [[110.0, 105.0], [210.0, 155.0]], "each reshape is one step");

        let refused = |app: &mut App, item| run(app, Request::Reshape { items: vec![item], validate_only: false }).unwrap_err().code;
        assert_eq!(refused(&mut app, reshape(&filed_drawing, GeometryChange::Move { by: [1.0, 1.0] })), ErrorCode::Unavailable);
        assert_eq!(refused(&mut app, reshape(&filed_note, GeometryChange::Move { by: [1.0, 1.0] })), ErrorCode::Unsupported);
        assert_eq!(refused(&mut app, reshape(&new_drawing, GeometryChange::Move { by: [1000.0, 0.0] })), ErrorCode::InvalidParameters, "off the page");
        assert_eq!(refused(&mut app, reshape(&new_drawing, GeometryChange::RemoveCutout { number: 1 })), ErrorCode::Unsupported);
        let one_point = GeometryChange::Replace { anchor: points(vec![[300.0, 300.0]]) };
        assert_eq!(refused(&mut app, reshape(&new_drawing, one_point)), ErrorCode::InvalidParameters);
    }
}
