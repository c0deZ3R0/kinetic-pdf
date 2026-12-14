//! Markup placement core - the one check and construction every new markup passes.
//!
//! Preview, commit and bulk `place` all plan through `plan_placement` and apply
//! through `stage_placements`, so a rule (vertex counts, page bounds, a valid
//! area outline, layer guards) is stated once. Planning resolves the tool or
//! preset, the anchor and the shape without touching the document; staging works
//! out layers, names and ids for a whole batch and gives one Session command, so
//! a batch is one undo step. Nothing here applies a command.
//!
//! PATH: src/app/control/markups/place.rs
//! CONSUMED BY: src/app/control/markups.rs (place), src/app/control/markups/{preview,trace}.rs
use super::anchor::{self, Resolved};
use super::*;
use crate::app::tools::{ToolKey, ToolSettings};
use crate::control::markups::{Anchor, Placement, PresetRef};

/// Longest label, in bytes.
pub(super) const MOST_LABEL: usize = 100_000;
/// Shortest drawn extent in points, below which a shape is a slip of the hand.
const LEAST_EXTENT: f32 = 0.01;

/// What a placement makes.
#[derive(Clone)]
pub(super) enum Object {
    Highlight { quads: Vec<PdfBox> },
    Pin { point: [f32; 2] },
    /// A measurement, drawn shape or text box, with the tool's settings applied.
    Shape(Box<markup_model::Markup>),
}

/// A placement checked against the live document, ready to stage.
#[derive(Clone)]
pub(super) struct Planned {
    /// One-based displayed sheet, and its index.
    pub(super) page: u32,
    pub(super) sheet: usize,
    pub(super) file_page: usize,
    /// The tool kind as stored, such as `measure.area`.
    pub(super) kind: String,
    pub(super) settings: ToolSettings,
    pub(super) label: String,
    pub(super) points: Vec<[f32; 2]>,
    pub(super) quads: Vec<PdfBox>,
    pub(super) object: Object,
}

/// A batch worked out against the session: one command and each item's id.
/// Highlight ids are only known once applied, so they are `None` here.
pub(super) struct Staged {
    pub(super) command: Command,
    pub(super) ids: Vec<Option<String>>,
    pub(super) names: Vec<String>,
}

impl App {
    /// The tool, its stored kind and the settings a placement uses: a saved
    /// preset's, or the current style and placement settings without stale identity.
    pub(super) fn placement_tool(&self, kind: Option<&str>, preset: Option<&PresetRef>) -> Result<(ToolKey, String, ToolSettings), Error> {
        let saved = preset.map(|preset| self.saved_preset(preset)).transpose()?;
        let kind = match (kind, saved) {
            (None, None) => return Err(invalid("Give a tool kind (from workspace list_tools) or a saved preset")),
            (Some(kind), Some(saved)) if saved.key != kind => {
                return Err(invalid(format!("The preset draws {}, not {kind}; drop kind or use a matching preset", saved.key)));
            }
            (Some(kind), _) => kind.to_owned(),
            (None, Some(saved)) => saved.key.clone(),
        };
        let key = ToolKey::from_stored(if kind == "text.markdown" { "text.box" } else { &kind }).ok_or_else(|| invalid(format!("Unknown tool kind {kind}; list_tools gives the kinds")))?;
        if !key.supports_placement() {
            return Err(Error::new(ErrorCode::Unsupported, "This tool does not create a standalone markup"));
        }
        let settings = saved.map_or_else(|| {
            // Identity belongs to the explicitly requested preset, not to the
            // last thing the user measured. Keep the current style and layer.
            let mut settings = self.tools.settings(key);
            settings.defaults.name.clear();
            settings.defaults.description.clear();
            settings.defaults.item_code.clear();
            settings.defaults.status.clear();
            settings
        }, |saved| saved.settings.clone());
        Ok((key, kind, settings))
    }

    pub(super) fn configured_placement(&self, item: &Placement) -> Result<(ToolKey, String, ToolSettings), Error> {
        let (key, kind, settings) = self.placement_tool(item.kind.as_deref(), item.preset.as_ref())?;
        let mut patch = item.settings.clone();
        if kind == "text.markdown" {
            if let Some(obj) = patch.as_mut().and_then(|v| v.as_object_mut()) { obj.remove("markdown_theme"); }
        }
        let mut settings = super::super::tools::configured_tool(key, settings, patch)?;
        if let Some(name) = &item.name {
            check_label(name)?;
            if key == ToolKey::Highlight || (key == ToolKey::Pin && !item.label.is_empty()) {
                return Err(invalid("Highlights have no Name column; for pins give name or label, not both"));
            }
            settings.defaults.name = name.clone();
        }
        Ok((key, kind, settings))
    }

    /// A saved preset by group and name.
    pub(super) fn saved_preset(&self, preset: &PresetRef) -> Result<&crate::app::tools::SavedTool, Error> {
        Ok(self.tools.saved_tool(self.preset_at(preset)?).unwrap())
    }

    /// An anchor in PDF terms on `sheet`: render pixels converted through their
    /// render, everything else as given.
    pub(super) fn pdf_anchor(&self, sheet: usize, anchor: &Anchor) -> Result<Anchor, Error> {
        match anchor {
            Anchor::RenderPixels { render_id, points } => {
                let points = self.points_from_render(sheet, render_id, points.clone())?;
                Ok(Anchor::PdfPoints { points })
            }
            other => Ok(other.clone()),
        }
    }

    /// Resolves an anchor on a displayed sheet, with the sheet's geometry.
    pub(super) fn resolve_on_sheet(&self, sheet: usize, anchor: &Anchor) -> Result<(Resolved, PageGeometry), Error> {
        let anchor = self.pdf_anchor(sheet, anchor)?;
        let doc = self.control_document()?;
        let geometry = doc
            .sheet_geometry(sheet)
            .ok_or_else(|| Error::new(ErrorCode::Busy, "Page geometry is loading; read the page and retry"))?;
        let file_page = doc.sheet_page(sheet).unwrap();
        let text = doc.selectable_text(file_page);
        let resolved = anchor::resolve(&anchor, geometry, text.as_deref())?;
        Ok((resolved, geometry))
    }

    /// Checks one placement and builds what it makes, without editing.
    pub(super) fn plan_placement(&self, item: &Placement) -> Result<Planned, Error> {
        check_label(&item.label)?;
        let (key, kind, settings) = self.configured_placement(item)?;
        let sheet = self.control_page(item.page)?;
        let (resolved, geometry) = self.resolve_on_sheet(sheet, &item.anchor)?;
        let file_page = self.control_document()?.sheet_page(sheet).unwrap();
        let banded = matches!(item.anchor, Anchor::Text { .. } | Anchor::Quads { .. });
        if banded && key != ToolKey::Highlight {
            return Err(Error::new(ErrorCode::Unsupported, "Text quotes and quads only anchor highlights; use points for other tools"));
        }
        let settings = with_colour(settings, item.colour)?;
        let object = match key {
            ToolKey::Highlight => highlight(&resolved)?,
            ToolKey::Pin => pin(&resolved)?,
            ToolKey::Measure(tool) => {
                let kind = tool.kind().ok_or_else(|| invalid("This tool does not make a measurement"))?;
                Object::Shape(Box::new(measurement(kind, &resolved.points, file_page)?))
            }
            ToolKey::Text { arrow } => {
                // Markdown allows an empty destination. The temporary body is replaced after styling.
                let body = if kind == "text.markdown" { "Markdown" } else { &item.label };
                Object::Shape(Box::new(text_box(arrow, &resolved.points, geometry, &settings, body, file_page)?))
            }
            ToolKey::Draw(drawn) => Object::Shape(Box::new(drawing(drawn, &resolved.points, file_page)?)),
        };
        let object = match object {
            Object::Shape(shape) => {
                let mut shape = styled(*shape, &settings, &item.label)?;
                if kind == "text.markdown" {
                    let words = if let Some(value) = item.settings.as_ref().and_then(|v| v.get("markdown_theme")) {
                        #[derive(serde::Deserialize)]
                        #[serde(deny_unknown_fields)]
                        struct Style { name: String, css: Option<String> }
                        let Style { name, css } = serde_json::from_value(value.clone()).map_err(|e| invalid(e.to_string()))?;
                        let css = themes::resolve(&name, css).map_err(invalid)?;
                        themes::validate(&name, &css).map_err(invalid)?;
                        let mut words = themes::new_frame(self.control_document()?, &item.label);
                        let inherited = words.markdown_theme.as_ref().and_then(|t| t.base());
                        words.markdown_theme = Some(Box::new(markup_model::text::MarkdownTheme { name, css, document: false, inherited }));
                        words
                    } else { themes::new_frame(self.control_document()?, &item.label) };
                    shape.extras.text = Some(words);
                }
                Object::Shape(Box::new(shape))
            },
            other => other,
        };
        // A highlight from two corners is shown, and committed, as its band.
        let quads = match &object {
            Object::Highlight { quads } => quads.clone(),
            _ => resolved.quads,
        };
        Ok(Planned {
            page: item.page,
            sheet,
            file_page,
            kind,
            settings,
            label: item.label.clone(),
            points: resolved.points,
            quads,
            object,
        })
    }

    /// Works out a whole batch's layers, names and ids. Errors are per item, by
    /// position, so every failure can be reported at once.
    pub(super) fn stage_placements(&self, planned: Vec<Planned>) -> Result<Staged, Vec<(usize, Error)>> {
        let doc = self.doc.as_ref().unwrap();
        let author = self.author_name();
        let now = chrono::Utc::now().timestamp_millis();
        let active = doc.session.active_layer();
        let mut layers = doc.session.layers().clone();
        let mut pins = doc.session.pins().to_vec();
        let mut pins_added = false;
        let mut shapes = Vec::new();
        let mut highlights = Vec::new();
        let mut ids = Vec::with_capacity(planned.len());
        let mut names = Vec::with_capacity(planned.len());
        let mut errors = Vec::new();
        for (index, item) in planned.into_iter().enumerate() {
            match item.object {
                Object::Highlight { quads } => {
                    highlights.push(Highlight {
                        key: None,
                        page: item.file_page,
                        quads,
                        color: item.settings.style.stroke,
                        comment: item.label,
                        author: author.clone(),
                        snippet: String::new(),
                    });
                    ids.push(None);
                    names.push(String::new());
                }
                Object::Pin { point } => {
                    let layer = match usable_layer(&mut layers, active, &item.settings) {
                        Ok(layer) => layer,
                        Err(error) => {
                            errors.push((index, error));
                            continue;
                        }
                    };
                    let name = pin_name(&pins, &item.label, &item.settings);
                    let mut pin = crate::pins::Pin::new(item.file_page, point, name, item.settings.style.stroke);
                    pin.layer = layer;
                    names.push(pin.name.clone());
                    ids.push(Some(pin.id.clone()));
                    pins.push(pin);
                    pins_added = true;
                }
                Object::Shape(mut shape) => {
                    shape.layer = match usable_layer(&mut layers, active, &item.settings) {
                        Ok(layer) => layer,
                        Err(error) => {
                            errors.push((index, error));
                            continue;
                        }
                    };
                    shape.meta.author = author.clone();
                    shape.meta.created_ms = Some(now);
                    shape.meta.modified_ms = Some(now);
                    names.push(shape.meta.name.clone());
                    ids.push(Some(shape.id.to_nm()));
                    shapes.push(Command::AddMeasure(shape));
                }
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut commands = Vec::new();
        if &layers != doc.session.layers() {
            commands.push(Command::SetLayers(layers));
        }
        commands.extend(shapes);
        if !highlights.is_empty() {
            commands.push(Command::AddHighlights(highlights));
        }
        if pins_added {
            commands.push(Command::SetPins(pins));
        }
        Ok(Staged { command: Command::Batch(commands), ids, names })
    }

    /// Applies a staged batch as one undo step and gives every item's id in order.
    pub(super) fn apply_staged(&mut self, staged: Staged) -> Vec<String> {
        let doc = self.doc.as_mut().unwrap();
        // The batch adds only highlights by uid, in the order they were staged.
        let mut highlight_ids = doc.session.apply(staged.command).into_iter();
        staged
            .ids
            .into_iter()
            .map(|id| id.unwrap_or_else(|| highlight_ids.next().map_or_else(String::new, |uid| uid.to_string())))
            .collect()
    }
}

/// The tool's settings with `colour` as its stroke, when one is given.
pub(super) fn with_colour(mut settings: ToolSettings, colour: Option<[f32; 3]>) -> Result<ToolSettings, Error> {
    let Some(colour) = colour else {
        return Ok(settings);
    };
    if !colour.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)) {
        return Err(invalid("colour must be three RGB values from 0 to 1"));
    }
    settings.style.stroke = colour;
    Ok(settings)
}

pub(super) fn check_label(label: &str) -> Result<(), Error> {
    if label.len() > MOST_LABEL {
        return Err(invalid("A label may be at most 100,000 bytes"));
    }
    Ok(())
}

/// Settings, label and the shared validity check on a new shape: a measurement
/// whose quantities can't be trusted (a crossing outline, a cutout outside its
/// area) is refused with the reason the Quantities panel would show.
pub(super) fn styled(mut shape: markup_model::Markup, settings: &ToolSettings, label: &str) -> Result<markup_model::Markup, Error> {
    settings.apply(&mut shape);
    if !label.is_empty() && shape.kind != markup_model::MarkupKind::Text {
        shape.meta.label = label.to_owned();
    }
    check_shape(&shape)?;
    Ok(shape)
}

/// The rule every placed or reshaped shape passes: it measures, or for a shape
/// with nothing to measure, its geometry is sound.
pub(super) fn check_shape(shape: &markup_model::Markup) -> Result<(), Error> {
    match markup_model::quantity::quantities(shape, None) {
        Ok(_) => Ok(()),
        Err(problem) => Err(invalid(format!("{}: {problem}; fix the points and retry", shape.kind.label()))),
    }
}

fn highlight(resolved: &Resolved) -> Result<Object, Error> {
    if !resolved.quads.is_empty() {
        return Ok(Object::Highlight { quads: resolved.quads.clone() });
    }
    let [a, b] = resolved.points[..] else {
        return Err(invalid("A highlight needs a text quote or two box corners"));
    };
    let quad = checked_rect(api::PdfRect { left: a[0].min(b[0]), bottom: a[1].min(b[1]), right: a[0].max(b[0]), top: a[1].max(b[1]) })?;
    Ok(Object::Highlight { quads: vec![quad] })
}

fn pin(resolved: &Resolved) -> Result<Object, Error> {
    match resolved.points[..] {
        [point] => Ok(Object::Pin { point }),
        _ => Err(invalid("A pin needs exactly one point")),
    }
}

/// A measurement from its points, with the counts the measuring tools take.
pub(super) fn measurement(kind: markup_model::MarkupKind, points: &[[f32; 2]], file_page: usize) -> Result<markup_model::Markup, Error> {
    use crate::app::measure::{finished_at, geometry_of, least_points};
    let least = least_points(kind);
    let count_ok = match finished_at(kind) {
        Some(exact) => points.len() == exact,
        None => points.len() >= least,
    };
    if !count_ok {
        let wanted = finished_at(kind).map_or_else(|| format!("at least {least}"), |exact| exact.to_string());
        return Err(invalid(format!("A {} needs {wanted} points; got {}", kind.label().to_lowercase(), points.len())));
    }
    if points.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(invalid("Two points in a row are the same; remove the repeated point"));
    }
    let pairs: Vec<(f32, f32)> = points.iter().map(|p| (p[0], p[1])).collect();
    Ok(markup_model::Markup::new(file_page as u32, kind, geometry_of(kind, &pairs)))
}

/// A rectangle, ellipse, line, arrow or pen stroke from its points.
pub(super) fn drawing(kind: MarkupKind, points: &[[f32; 2]], file_page: usize) -> Result<markup_model::Markup, Error> {
    let pen = kind == MarkupKind::Pen;
    if points.len() < 2 || (!pen && points.len() != 2) {
        return Err(invalid("A drawing needs two corners or ends, or a pen path of two or more points"));
    }
    let segment_length = |pair: &[[f32; 2]]| (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
    if points.windows(2).all(|pair| segment_length(pair) < LEAST_EXTENT) {
        return Err(invalid("The drawing has no extent; move its points apart"));
    }
    let boxed = matches!(kind, MarkupKind::Rectangle | MarkupKind::Ellipse);
    let flat = (points[0][0] - points[1][0]).abs() < LEAST_EXTENT || (points[0][1] - points[1][1]).abs() < LEAST_EXTENT;
    if boxed && flat {
        return Err(invalid("A box needs positive width and height; use opposite corners"));
    }
    let (kind, geometry) = crate::app::markups::shape_of_points(kind, points).ok_or_else(|| invalid("The shape could not be built from these points"))?;
    Ok(markup_model::Markup::new(file_page as u32, kind, geometry))
}

/// A text box square to the sheet as displayed, from two opposite corners and,
/// for a callout, the arrow's tip.
fn text_box(arrow: bool, points: &[[f32; 2]], geometry: PageGeometry, settings: &ToolSettings, body: &str, file_page: usize) -> Result<markup_model::Markup, Error> {
    let wanted = if arrow { 3 } else { 2 };
    if points.len() != wanted || body.trim().is_empty() {
        return Err(invalid("Text needs its words as the label, two opposite box corners and, for a callout, an arrow tip"));
    }
    let (x0, y0) = geometry.to_view(points[0][0], points[0][1]);
    let (x1, y1) = geometry.to_view(points[1][0], points[1][1]);
    if x0 == x1 || y0 == y1 {
        return Err(invalid("The text box has no extent; use opposite corners"));
    }
    let (left, right, top, bottom) = (x0.min(x1), x0.max(x1), y0.min(y1), y0.max(y1));
    let corner = |fx: f32, fy: f32| {
        let (x, y) = geometry.from_view(fx, fy);
        markup_model::Pt::new(x.into(), y.into())
    };
    // Bottom left first and round anticlockwise, as the text tool puts a box down.
    let pts = vec![corner(left, bottom), corner(right, bottom), corner(right, top), corner(left, top)];
    let mut markup = markup_model::Markup::new(file_page as u32, markup_model::MarkupKind::Text, markup_model::Geometry::Polygon { pts, holes: Vec::new() });
    let mut text = markup_model::TextBox::plain(body, &settings.text.format, settings.text.align);
    text.callout = points.get(2).map(|p| markup_model::Pt::new(p[0].into(), p[1].into()));
    markup.extras.text = Some(text);
    Ok(markup)
}

/// The layer a new markup goes on, as the drawing tools choose it; refused if
/// that layer is hidden or locked.
fn usable_layer(layers: &mut markup_model::LayerStack, active: markup_model::LayerId, settings: &ToolSettings) -> Result<markup_model::LayerId, Error> {
    let layer = crate::layering::target_for_new(layers, active, &settings.defaults.layer, settings.defaults.layer_colour);
    if layers.is_locked(layer) || !layers.is_visible(layer) {
        let path = layers.path(layer);
        return Err(Error::new(ErrorCode::Unavailable, format!("Layer {path} is hidden or locked; show and unlock it, or use a preset on another layer")));
    }
    Ok(layer)
}

/// A pin's name: its label, else what the Pins tool would call it.
pub(super) fn pin_name(pins: &[crate::pins::Pin], label: &str, settings: &ToolSettings) -> String {
    if !label.is_empty() {
        return label.to_owned();
    }
    crate::app::pins::default_pin_name(pins, settings)
}
