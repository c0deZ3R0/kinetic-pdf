//! Markup edits and geometry changes by id, applied all or nothing.
//!
//! Edits change what a measurement is called and priced as, its style (a saved
//! preset or a settings patch validated as presets are), layer, depth and slope, as
//! the details panel does. Depth follows the Quantities table's rule. Reshapes
//! move items, scale/rotate/crop editable clips, replace points, change cutouts or add count marks, checked with
//! the same rules as placement (`place::check_shape`). Highlights and drawings
//! held the older way go through `older`. Every item in a batch is checked before
//! any is applied; the batch is one undo step, including markups renumbered to
//! make room on a destination layer (`layering::layer_moves`).
//!
//! PATH: src/app/control/markups/edit.rs
//! CONSUMED BY: the markups area (edit, reshape, copy_properties)
use super::place::{self, check_shape, MOST_LABEL};
use super::*;
use crate::app::tools::{ToolKey, ToolSettings};
use crate::control::markups::{Edit, GeometryChange, Reshape, MAX_BATCH, MAX_VERTICES};
use markup_model::{Geometry, LayerId, Markup, MarkupKind as Kind, Pt, Slope};

/// Shape-specific operations before document and layer guards. Used by discovery
/// and refusal messages; point validity is still checked by the requested edit.
pub(super) fn geometry_changes(m: &Markup) -> Vec<String> {
    let mut changes = vec!["move"];
    if matches!(ToolKey::of_markup(m), Some(ToolKey::Measure(_) | ToolKey::Draw(_))) { changes.push("replace"); }
    if let Geometry::Polygon { pts, holes } = &m.geometry {
        if m.kind == Kind::Clip && m.extras.clip.as_ref().is_some_and(|art| art.placement(pts).is_some()) {
            changes.push("set_scale");
            if holes.is_empty() {
                changes.push("set_rotation");
                if m.group_id.is_none() { changes.push("set_crop"); }
            }
        }
        if matches!(m.kind, Kind::Area | Kind::Volume) {
            changes.push("add_cutout");
            if !holes.is_empty() { changes.push("remove_cutout"); }
        }
    }
    if matches!(m.geometry, Geometry::Points { .. }) { changes.push("add_marks"); }
    changes.into_iter().map(str::to_owned).collect()
}

/// Steepest slope accepted, in degrees.
const STEEPEST: f64 = 89.0;

/// Kinds whose plan lengths or areas a slope corrects.
pub(super) fn takes_slope(kind: Kind) -> bool {
    matches!(kind, Kind::Length | Kind::Polylength | Kind::Area | Kind::Perimeter | Kind::Volume)
}

pub(super) fn takes_depth(kind: Kind) -> bool { matches!(kind, Kind::Area | Kind::Volume) }

/// Settings an existing item takes through its own fields, not a settings patch:
/// depth and slope keep their kind rules, and an item's layer is moved with `layer`.
const PATCH_ELSEWHERE: [(&str, &str); 4] = [
    ("/depth_m", "depth_m"),
    ("/slope", "slope_degrees"),
    ("/defaults/layer", "layer"),
    ("/defaults/layer_colour", "layer"),
];

/// A depth for an area or volume, by the Quantities table's rule (see
/// `quantities::with_depth`); 0 clears it.
fn deepened(m: &Markup, depth_m: f64) -> Result<Markup, Error> {
    if !takes_depth(m.kind) {
        return Err(invalid("Only areas and volumes take a depth"));
    }
    if !depth_m.is_finite() || !(0.0..=100_000.0).contains(&depth_m) {
        return Err(invalid("depth_m must be between 0 and 100000 metres; 0 clears it"));
    }
    let depth = (depth_m != 0.0).then_some(depth_m);
    Ok(crate::app::quantities::with_depth(m, depth))
}

/// The item restyled by a settings patch in the preset schema, validated as
/// `save_preset` validates it. An empty patch changes nothing.
fn patched(m: &Markup, patch: &serde_json::Value) -> Result<Markup, Error> {
    if !patch.is_object() {
        return Err(invalid("settings must be an object in the save_preset settings schema"));
    }
    if let Some((_, field)) = PATCH_ELSEWHERE.iter().find(|(path, _)| patch.pointer(path).is_some()) {
        return Err(invalid(format!("Change this with the edit field {field}, not inside settings")));
    }
    let settings = super::super::tools::patched_settings(ToolSettings::of_markup(m), patch.clone())?;
    let mut restyled = m.clone();
    if patch.get("defaults").is_some() {
        settings.apply(&mut restyled);
    } else {
        // An appearance-only edit must not normalize unrelated metadata, clear an
        // ellipse fill, or restyle rich text just because a border was copied.
        if patch.get("style").is_some() { restyled.style = settings.style.clone(); }
        if patch.get("text").is_some() {
            if let Some(text) = &m.extras.text {
                let mut updated = settings.text.apply(text);
                if patch.pointer("/text/align").is_some() { updated = updated.aligned(settings.text.align); }
                if patch.pointer("/text/format/tracking").is_some() {
                    for run in updated.paragraphs.iter_mut().flat_map(|p| &mut p.runs) { run.format.tracking = settings.text.format.tracking; }
                }
                restyled.extras.text = Some(updated);
            }
        }
    }
    if m.kind == Kind::Count && patch.pointer("/style/count_marker").is_some() {
        // Explicit replacement/clear supersedes preserved future-version PDF
        // artwork, including when its unsupported marker read back as None.
        restyled.extras.raw_kpdf.remove(b"CountMarker".as_slice());
    }
    Ok(restyled)
}

fn with_slope(m: &mut Markup, degrees: f64) -> Result<(), Error> {
    if !takes_slope(m.kind) {
        return Err(invalid("Only lengths, areas and volumes take a slope"));
    }
    if !degrees.is_finite() || !(0.0..=STEEPEST).contains(&degrees) {
        return Err(invalid("slope_degrees must be between 0 and 89; 0 clears it"));
    }
    m.extras.slope = (degrees != 0.0).then(|| Slope::from_degrees(degrees));
    Ok(())
}

fn checked_text(text: &str, what: &str) -> Result<(), Error> {
    if text.len() > MOST_LABEL {
        return Err(invalid(format!("{what} may be at most 100,000 bytes")));
    }
    Ok(())
}

/// Test the painted path, not only the anchors (too small) or the controls (too large).
fn inside_page(markup: &Markup, page: crate::domain::PdfBox) -> bool {
    markup.placement_bounds().is_some_and(|b| {
        b.min.x >= f64::from(page.left) && b.max.x <= f64::from(page.right)
            && b.min.y >= f64::from(page.bottom) && b.max.y <= f64::from(page.top)
    })
}

impl App {
    pub(super) fn edit_markups(&mut self, items: Vec<Edit>, validate_only: bool) -> Result<Reply, Error> {
        check_batch(items.len(), MAX_BATCH)?;
        self.control_measurements()?;
        self.apply_markup_edits(items.into_iter().map(Ok).collect(), validate_only)
    }

    /// Common validation and commit for edits and selective copies. A copy can
    /// supply a property-specific failure at a destination's original index.
    /// Callers check the batch size and document editability before this step.
    pub(super) fn apply_markup_edits(&mut self, items: Vec<Result<Edit, Error>>, validate_only: bool) -> Result<Reply, Error> {
        let count = items.len();
        let mut failures = Vec::new();
        let mut edited = Vec::new();
        let mut older = Vec::new();
        let mut ids = Vec::with_capacity(count);
        for (index, item) in items.into_iter().enumerate() {
            let result = item.and_then(|item| {
                if ids.contains(&item.id) {
                    return Err(invalid("This id is already edited earlier in the batch; merge the changes"));
                }
                let row = self.row_of(&item.id);
                let result = match row {
                    Ok(RowId::Measure(_)) => self.edited(&item).map(|change| edited.push(change)),
                    Ok(row) => self.edited_older(row, &item).map(|commands| older.extend(commands)),
                    Err(error) => Err(error),
                };
                ids.push(item.id);
                result
            });
            if let Err(error) = result { failures.push((index, error)); }
        }
        if validate_only { return Ok(checks(count, &failures)); }
        if !failures.is_empty() { return Err(batch_failure("edited", count, failures)); }
        let mut commands = self.with_layer_moves(edited);
        commands.extend(older);
        self.doc.as_mut().unwrap().session.apply(Command::Batch(commands));
        Ok(Reply::Edited { ids })
    }

    /// One item as it will be, and the layer it moves to, if any.
    fn edited(&self, item: &Edit) -> Result<(Markup, Option<LayerId>), Error> {
        let mut m = self.editable_measure(&item.id)?.clone();
        if let Some(preset) = &item.preset {
            let saved = self.saved_preset(preset)?;
            if saved.key() != ToolKey::of_markup(&m) {
                return Err(invalid(format!("Preset {} draws {}, which does not match this {}", preset.name, saved.key, kind_name(m.kind))));
            }
            saved.settings.apply(&mut m);
        }
        if let Some(patch) = &item.settings {
            m = patched(&m, patch)?;
        }
        if let Some(source) = &item.markdown_source {
            checked_text(source, "markdown_source")?;
            let Some(words) = m.extras.text.as_mut().filter(|t| t.markdown) else {
                return Err(invalid("markdown_source requires an existing Markdown box"));
            };
            if let Some(link) = words.link.as_ref().filter(|l| l.index != 0) {
                return Err(invalid(format!("Edit the linked source on {}", link.head)));
            }
            *words = words.retyped(source);
        }
        if let Some(label) = &item.label {
            checked_text(label, "label")?;
            m.meta.label = label.clone();
        }
        if let Some(name) = &item.name {
            checked_text(name, "name")?;
            m.meta.name = name.clone();
        }
        if let Some(author) = &item.author {
            checked_text(author, "author")?;
            m.meta.author = author.clone();
        }
        if let Some(code) = &item.item_code {
            checked_text(code, "item_code")?;
            m.meta.item_code = (!code.is_empty()).then(|| code.clone());
        }
        if let Some(depth) = item.depth_m {
            m = deepened(&m, depth)?;
        }
        if let Some(degrees) = item.slope_degrees {
            with_slope(&mut m, degrees)?;
        }
        let layer = item.layer.as_deref().map(|name| self.usable_destination(name)).transpose()?;
        check_shape(&m)?;
        Ok((m, layer))
    }

    /// A layer to move markups to, by id or path; it must be visible and unlocked.
    fn usable_destination(&self, name: &str) -> Result<LayerId, Error> {
        let layer = self.layer_by_name(name)?;
        let layers = self.control_document()?.session.layers();
        if layers.is_locked(layer) || !layers.is_visible(layer) {
            return Err(Error::new(ErrorCode::Unavailable, format!("Layer {name} is hidden or locked; show and unlock it first")));
        }
        Ok(layer)
    }

    /// The edits as Session changes, each moved item put in front on its new
    /// layer as moving it in the Layers panel does, with any markups there
    /// renumbered to make room in the same batch.
    fn with_layer_moves(&self, edited: Vec<(Markup, Option<LayerId>)>) -> Vec<Command> {
        let session = &self.doc.as_ref().unwrap().session;
        let mut placed = std::collections::BTreeMap::new();
        let mut destinations: Vec<LayerId> = edited.iter().filter_map(|(_, layer)| *layer).collect();
        destinations.sort_unstable();
        destinations.dedup();
        for to in destinations {
            let moving: Vec<_> = edited.iter().filter(|(m, layer)| *layer == Some(to) && session.measures().get(m.id).is_some_and(|now| now.layer != to)).map(|(m, _)| m.id).collect();
            for moved in crate::layering::layer_moves(session, &moving, to) {
                // A simultaneous move out of this layer takes precedence
                // over renumbering the old destination's occupants.
                if session.measures().get(moved.id).is_some_and(|m| m.layer == to) {
                    placed.entry(moved.id).or_insert(moved);
                } else {
                    placed.insert(moved.id, moved);
                }
            }
        }
        let mut commands: Vec<Command> = edited
            .into_iter()
            .map(|(mut m, _)| {
                if let Some(moved) = placed.remove(&m.id) {
                    m.layer = moved.layer;
                    m.extras.z = moved.extras.z;
                }
                Command::ChangeMeasure(Box::new(m))
            })
            .collect();
        // Markups already on a destination, renumbered to make room.
        commands.extend(placed.into_values().map(|m| Command::ChangeMeasure(Box::new(m))));
        commands
    }

    pub(super) fn reshape_markups(&mut self, items: Vec<Reshape>, validate_only: bool) -> Result<Reply, Error> {
        check_batch(items.len(), MAX_BATCH)?;
        let vertices = |item: &Reshape| match &item.change {
            GeometryChange::Replace { anchor } | GeometryChange::AddCutout { anchor } | GeometryChange::AddMarks { anchor } => anchor.vertex_count(),
            GeometryChange::Move { .. } | GeometryChange::SetScale { .. } | GeometryChange::SetRotation { .. } | GeometryChange::SetCrop { .. } | GeometryChange::RemoveCutout { .. } => 0,
        };
        if items.iter().map(vertices).sum::<usize>() > MAX_VERTICES {
            return Err(invalid(format!("A batch may have at most {MAX_VERTICES} vertices; split it")));
        }
        self.control_measurements()?;
        let mut failures = Vec::new();
        let mut reshaped = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let result = if items[..index].iter().any(|earlier| earlier.id == item.id) {
                Err(invalid("This id is already reshaped earlier in the batch; one change per item"))
            } else {
                match self.row_of(&item.id) {
                    Ok(RowId::Measure(_)) => self.reshaped(item).map(|m| Command::ChangeMeasure(Box::new(m))),
                    Ok(row) => self.reshaped_older(row, item),
                    Err(error) => Err(error),
                }
            };
            match result {
                Ok(command) => reshaped.push(command),
                Err(error) => failures.push((index, error)),
            }
        }
        if validate_only {
            return Ok(checks(items.len(), &failures));
        }
        if !failures.is_empty() {
            return Err(batch_failure("reshaped", items.len(), failures));
        }
        let ids = items.into_iter().map(|item| item.id).collect();
        self.doc.as_mut().unwrap().session.apply(Command::Batch(reshaped));
        Ok(Reply::Reshaped { ids })
    }

    /// One item with its geometry changed and checked.
    fn reshaped(&self, item: &Reshape) -> Result<Markup, Error> {
        let mut m = self.editable_measure(&item.id)?.clone();
        let sheet = self.control_page(item.page)?;
        let doc = self.control_document()?;
        if doc.sheet_page(sheet) != Some(m.page as usize) {
            return Err(invalid(format!("Page {} does not show {}; use a page that does", item.page, item.id)));
        }
        let geometry = doc.sheet_geometry(sheet).ok_or_else(|| Error::new(ErrorCode::Busy, "Page geometry is loading; read the page and retry"))?;
        let scratch = !inside_page(&m, geometry.bounds) || matches!(&item.change,
            GeometryChange::Replace { anchor: crate::control::markups::Anchor::ScratchpadPoints { .. } });
        match &item.change {
            GeometryChange::Replace { anchor } => {
                let (resolved, _) = self.resolve_on_sheet(sheet, anchor)?;
                replace_points(&mut m, &resolved.points)?;
            }
            GeometryChange::SetRotation { degrees, about } => {
                let (Kind::Clip, Some(art), Geometry::Polygon { pts, holes }) = (m.kind, &m.extras.clip, &mut m.geometry) else {
                    let allowed = geometry_changes(&m);
                    let mut error = invalid(format!("set_rotation requires an editable clip; supported changes: {}", allowed.join(", ")));
                    error.details = Some(Box::new(serde_json::json!({"path":"change.type", "value":"set_rotation", "allowed":allowed})));
                    return Err(error);
                };
                if !holes.is_empty() { return Err(invalid("Cannot rotate a clip with cutouts")); }
                let matrix = art.placement(pts).ok_or_else(|| invalid("Invalid clip geometry"))?;
                super::super::content::rotation::set_orientation(pts, matrix, *degrees, Pt::new(about[0], about[1]))?;
            }
            GeometryChange::SetCrop { crop } => {
                let (Kind::Clip, Some(art), Geometry::Polygon { pts, holes }) = (m.kind, &mut m.extras.clip, &mut m.geometry) else {
                    return Err(invalid("set_crop requires an editable clip"));
                };
                if m.group_id.is_some() || !holes.is_empty() { return Err(invalid("set_crop requires an ungrouped clip without cutouts")); }
                let [l, b, r, t] = *crop;
                if !crop.iter().all(|n| n.is_finite()) || l < 0.0 || b < 0.0 || r <= l || t <= b || r > art.size[0] || t > art.size[1] {
                    return Err(invalid("crop must be [left, bottom, right, top], nonempty and within source_size"));
                }
                if *crop != art.crop {
                    let corners = art.corners_cropped_to(pts, *crop).ok_or_else(|| invalid("Invalid clip geometry"))?;
                    super::super::content::rotation::check_corners(&corners)?;
                    *pts = corners;
                    *art = art.clone().with_crop(*crop);
                }
            }
            GeometryChange::SetScale { scale, about } => {
                let (Some(art), Geometry::Polygon { pts, .. }) = (&m.extras.clip, &mut m.geometry) else { return Err(invalid("set_scale requires an editable clip")); };
                if !scale.is_finite() || *scale <= 0.0 || !about.iter().all(|p| p.is_finite()) { return Err(invalid("Expected a finite positive scale and finite about point")); }
                let a = art.placement(pts).ok_or_else(|| invalid("Invalid clip geometry"))?;
                let ratio = scale / a[0].hypot(a[1]);
                let pivot = Pt::new(about[0], about[1]);
                for p in pts.iter_mut() { *p = pivot + (*p - pivot) * ratio; }
                if (pts[1]-pts[0]).len()==0.0 || (pts[3]-pts[0]).len()==0.0 { return Err(invalid("Scale collapses the clip")); }
            }
            GeometryChange::Move { by } => {
                if !by.iter().all(|n| n.is_finite()) {
                    return Err(invalid("by must be two finite numbers of PDF points"));
                }
                let offset = Pt::new(by[0].into(), by[1].into());
                m.for_each_place_mut(|p| *p = *p + offset);
            }
            GeometryChange::AddCutout { anchor } => {
                let (resolved, _) = self.resolve_on_sheet(sheet, anchor)?;
                let holes = match &mut m.geometry {
                    Geometry::Polygon { holes, .. } | Geometry::CurvedPolygon { holes, .. } => holes,
                    _ => return Err(invalid("Only areas and volumes take cutouts")),
                };
                if resolved.points.len() < 3 {
                    return Err(invalid("A cutout needs at least 3 points"));
                }
                holes.push(resolved.points.iter().map(|p| Pt::new(p[0].into(), p[1].into())).collect());
                if let Geometry::CurvedPolygon { hole_controls, .. } = &mut m.geometry {
                    hole_controls.push(vec![None; resolved.points.len()]);
                }
            }
            GeometryChange::RemoveCutout { number } => {
                let holes = match &mut m.geometry {
                    Geometry::Polygon { holes, .. } | Geometry::CurvedPolygon { holes, .. } => holes,
                    _ => return Err(invalid("Only areas and volumes have cutouts")),
                };
                let at = (*number as usize).checked_sub(1).filter(|at| *at < holes.len());
                let at = at.ok_or_else(|| invalid(format!("There is no cutout {number}; list with vertices to see them")))?;
                holes.remove(at);
                if let Geometry::CurvedPolygon { pts, holes, controls, hole_controls } = &mut m.geometry {
                    hole_controls.remove(at);
                    if controls.iter().chain(hole_controls.iter().flatten()).all(Option::is_none) {
                        m.geometry = Geometry::Polygon { pts: std::mem::take(pts), holes: std::mem::take(holes) };
                    }
                }
            }
            GeometryChange::AddMarks { anchor } => {
                let (resolved, _) = self.resolve_on_sheet(sheet, anchor)?;
                let Geometry::Points { pts } = &mut m.geometry else {
                    return Err(invalid("Only counts take marks"));
                };
                pts.extend(resolved.points.iter().map(|p| Pt::new(p[0].into(), p[1].into())));
            }
        }
        let limit = if scratch { super::anchor::scratch_bounds(geometry) } else { geometry.bounds };
        if !inside_page(&m, limit) {
            return Err(invalid("The change takes the item off the visible page; keep it inside page_bounds"));
        }
        check_shape(&m)?;
        Ok(m)
    }
}

#[cfg(test)]
mod geometry_tests {
    use super::*;

    #[test]
    fn page_validation_uses_the_bend_not_the_chord_or_control() {
        let page = crate::domain::PdfBox { left: 0.0, bottom: 0.0, right: 100.0, top: 100.0 };
        let arch = |y| Markup::new(0, Kind::Length, Geometry::CurvedPath {
            anchors: vec![Pt::new(10.0, 50.0), Pt::new(90.0, 50.0)], controls: vec![Some(Pt::new(50.0, y))],
        });
        assert!(inside_page(&arch(150.0), page), "the bend touches the boundary");
        assert!(!inside_page(&arch(152.0), page), "the anchors fit, but the bend crosses the boundary");
    }

    #[test]
    fn replacing_the_outer_ring_keeps_curved_cutouts() {
        let hole = vec![Pt::new(15.0, 15.0), Pt::new(30.0, 15.0), Pt::new(15.0, 30.0)];
        let bends = vec![Some(Pt::new(25.0, 12.0)), None, None];
        let mut area = Markup::new(0, Kind::Area, Geometry::polygon_with_controls(
            vec![Pt::new(0.0, 0.0), Pt::new(90.0, 0.0), Pt::new(0.0, 90.0)], vec![None; 3], vec![hole.clone()], vec![bends.clone()],
        ));
        replace_points(&mut area, &[[0.0, 0.0], [95.0, 0.0], [0.0, 95.0]]).unwrap();
        let Geometry::CurvedPolygon { controls, holes, hole_controls, .. } = area.geometry else { panic!("curve lost on replace") };
        assert_eq!(controls, vec![None; 3]);
        assert_eq!(holes, vec![hole]);
        assert_eq!(hole_controls, vec![bends]);
    }
}

/// New points for an item, read as a placement of its own tool reads them. An
/// area keeps its cutouts. Text boxes are moved, not redrawn.
fn replace_points(m: &mut Markup, points: &[[f32; 2]]) -> Result<(), Error> {
    let file_page = m.page as usize;
    let replacement = match ToolKey::of_markup(m) {
        Some(ToolKey::Measure(tool)) => {
            let kind = tool.kind().ok_or_else(|| invalid("This item cannot be redrawn"))?;
            place::measurement(kind, points, file_page)?
        }
        Some(ToolKey::Draw(drawn)) => place::drawing(drawn, points, file_page)?,
        _ => return Err(Error::new(ErrorCode::Unsupported, "Text boxes and other items cannot be redrawn; move them instead")),
    };
    m.geometry = match (&mut m.geometry, replacement.geometry) {
        (Geometry::Polygon { holes, .. }, Geometry::Polygon { pts, .. }) => Geometry::Polygon { pts, holes: std::mem::take(holes) },
        (Geometry::CurvedPolygon { holes, hole_controls, .. }, Geometry::Polygon { pts, .. }) => {
            let controls = vec![None; pts.len()];
            Geometry::polygon_with_controls(pts, controls, std::mem::take(holes), std::mem::take(hole_controls))
        }
        (_, replacement) => replacement,
    };
    Ok(())
}
