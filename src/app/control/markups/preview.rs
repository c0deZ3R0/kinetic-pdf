//! Markup preview - one checked placement shown as a guide, then committed or dropped.
//!
//! A preview runs the same placement core as bulk `place`, keeps the result and
//! paints an amber guide over the sheet without editing the document. Explicit
//! count markers use the shared marker geometry at their configured size. Commit
//! applies exactly what was previewed, as one undo step, only while the document
//! target and active layer are unchanged since the preview.
//!
//! PATH: src/app/control/markups/preview.rs
//! CONSUMED BY: src/app/control/markups.rs (preview, commit, discard), the app frame loop
//! (`paint_control_preview`), src/app/control.rs (the window's current draft)
use super::place::Planned;
use super::*;
use crate::control::markups::{Placement, Preview, Reply};

/// The current preview: what was checked, against which document and layer.
pub(in crate::app::control) struct Draft {
    preview: Preview,
    target: DocumentTarget,
    planned: Planned,
    active_layer: markup_model::LayerId,
}

fn rect(quad: &PdfBox) -> api::PdfRect {
    api::PdfRect { left: quad.left, bottom: quad.bottom, right: quad.right, top: quad.top }
}

impl App {
    pub(super) fn preview_markup(&mut self, item: Placement) -> Result<Reply, Error> {
        self.control_measurements()?;
        let planned = self.plan_placement(&item)?;
        let settings = serde_json::to_value(&planned.settings).map_err(|e| Error::new(ErrorCode::Failed, e.to_string()))?;
        let id = format!("{}-{}", self.control.instance, self.control.next_preview);
        self.control.next_preview += 1;
        let preview = Preview {
            id,
            page: planned.page,
            kind: planned.kind.clone(),
            name: match &planned.object {
                place::Object::Pin { .. } => place::pin_name(self.control_document()?.session.pins(), &planned.label, &planned.settings),
                place::Object::Shape(shape) => shape.meta.name.clone(),
                place::Object::Highlight { .. } => String::new(),
            },
            points: planned.points.clone(),
            quads: planned.quads.iter().map(rect).collect(),
            settings,
        };
        let active_layer = self.control_document()?.session.active_layer();
        let target = self.control_state().document.unwrap();
        self.control.draft = Some(Draft { preview: preview.clone(), target, planned, active_layer });
        Ok(Reply::Previewed { preview })
    }

    pub(super) fn commit_markup(&mut self, preview: &str) -> Result<Reply, Error> {
        self.control_measurements()?;
        let draft = self
            .control
            .draft
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "There is no current preview; preview the markup again"))?;
        if draft.preview.id != preview {
            return Err(Error::new(ErrorCode::NotFound, "That preview was replaced; commit the latest preview id"));
        }
        if self.control_state().document.as_ref() != Some(&draft.target) {
            return Err(Error::new(ErrorCode::StaleDocument, "The document changed after the preview; preview again"));
        }
        if self.control_document()?.session.active_layer() != draft.active_layer {
            return Err(Error::new(ErrorCode::StaleDocument, "The active layer changed after the preview; preview again"));
        }
        let staged = self.stage_placements(vec![draft.planned.clone()]).map_err(|mut errors| errors.remove(0).1)?;
        self.control.draft = None;
        let names = staged.names.clone();
        let ids = self.apply_staged(staged);
        Ok(Reply::Placed { ids, names, traced: Vec::new() })
    }

    pub(super) fn discard_markup(&mut self) -> Reply {
        self.control.draft = None;
        Reply::Discarded
    }

    /// Paints the current preview as an amber guide over its sheet, while the
    /// document is as it was when previewed.
    pub(in crate::app) fn paint_control_preview(&self) {
        let Some(draft) = &self.control.draft else {
            return;
        };
        if self.control_state().document.as_ref() != Some(&draft.target) {
            return;
        }
        let Some(doc) = &self.doc else {
            return;
        };
        let sheet = draft.planned.sheet;
        let (Some(rect), Some(g)) = (self.page_rects.get(&sheet), doc.sheet_geometry(sheet)) else {
            return;
        };
        let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("markup-proposal"));
        let painter = self.ctx.layer_painter(layer).with_clip_rect(self.viewer_rect);
        let at = |[x, y]: [f32; 2]| {
            let (x, y) = g.to_view(x, y);
            rect.min + rect.size() * vec2(x, y)
        };
        let stroke = egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 190, 50));
        for quad in &draft.planned.quads {
            let band = Rect::from_two_pos(at([quad.left, quad.bottom]), at([quad.right, quad.top]));
            painter.rect_stroke(band, 0.0, stroke, egui::StrokeKind::Middle);
        }
        if draft.preview.kind == "measure.count" {
            let style = &draft.planned.settings.style;
            if let Some(marker) = style.count_marker.as_ref().and_then(crate::app::count_marker::tool_paths) {
                let centres: Vec<_> = draft.planned.points.iter().map(|&[x, y]| markup_model::Pt::new(f64::from(x), f64::from(y))).collect();
                let at_pdf = |p: markup_model::Pt| at([p.x as f32, p.y as f32]);
                let fill = style.fill.map(|_| stroke.color.gamma_multiply(style.fill_opacity));
                if crate::app::count_marker::paint(&painter, &centres, &marker, style.width, stroke.color, fill, &at_pdf) {
                    return;
                }
            }
        }
        let points: Vec<Pos2> = draft.planned.points.iter().copied().map(at).collect();
        paint_guide(&painter, &draft.preview.kind, points, stroke);
    }
}

/// The guide for one kind of tool: its box, outline, marks or path.
fn paint_guide(painter: &egui::Painter, kind: &str, points: Vec<Pos2>, stroke: egui::Stroke) {
    let boxed = matches!(kind, "draw.rectangle" | "draw.ellipse");
    if boxed && points.len() == 2 {
        painter.rect_stroke(Rect::from_two_pos(points[0], points[1]), 0.0, stroke, egui::StrokeKind::Middle);
    } else if matches!(kind, "measure.area" | "draw.polygon") {
        painter.add(egui::Shape::closed_line(points, stroke));
    } else if matches!(kind, "pin" | "measure.count") {
        for point in points {
            painter.circle_stroke(point, 4.0, stroke);
        }
    } else if kind.starts_with("text.") && points.len() >= 2 {
        let frame = Rect::from_two_pos(points[0], points[1]);
        painter.rect_stroke(frame, 0.0, stroke, egui::StrokeKind::Middle);
        if let Some(tip) = points.get(2) {
            painter.line_segment([frame.clamp(*tip), *tip], stroke);
        }
    } else if points.len() >= 2 {
        painter.add(egui::Shape::line(points, stroke));
    }
}
