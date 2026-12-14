//! Revision-bound drawing frame captures and shared UI/MCP source and view commands.
//!
//! PATH: src/app/frames.rs
//! CONSUMED BY: viewer, save gate, Tools and context menus, and markup control dispatch.

use super::*;
use crate::domain::MeasureMarkup;
use markup_model::{frames, Geometry, MarkupKind, Pt};
use std::sync::mpsc::{self, Receiver, TryRecvError};

mod dialog;

type Revision = (u64, u64, u64, u64);
fn revision(doc: &Doc) -> Revision {
    (doc.generation, doc.snapshot.file(), doc.session.revision(), doc.arrange.revision())
}

#[derive(Default)]
pub(super) struct State {
    ready: Option<Revision>,
    worker: Option<(Revision, Receiver<Result<frames::Artwork, String>>)>,
    failed: Option<Revision>,
    pub dialog: Option<dialog::Dialog>,
}

fn sources(doc: &Doc) -> impl Iterator<Item = &MeasureMarkup> {
    doc.session.frame_sources()
}

fn region(m: &MeasureMarkup) -> Result<markup_model::Rect, String> {
    let b = m.geometry.bounds().ok_or("Frame has no bounds")?;
    if ![b.max.x - b.min.x, b.max.y - b.min.y].iter().all(|v| (2.0..=14400.).contains(v)) {
        return Err("Frame dimensions must be 2–14,400 points".into());
    }
    Ok(b)
}

fn editable(doc: &Doc, id: MarkupId) -> Result<&MeasureMarkup, String> {
    let m = doc.session.measures().get(id).ok_or("Object not found")?;
    if !doc.session.can_edit() || !doc.session.layers().is_editable(m) || m.group_id.is_some() {
        return Err("Choose editable, ungrouped artwork".into());
    }
    Ok(m)
}

pub(super) fn define(doc: &mut Doc, id: MarkupId, name: &str, dry: bool) -> Result<(), String> {
    let mut m = editable(doc, id)?.clone();
    region(&m)?;
    if sources(doc).any(|s| s.id != id && frames::names(s).any(|n| n == name)) {
        return Err("That name or alias is in use".into());
    }
    if sources(doc).filter(|m| m.id != id).count() >= 32 {
        return Err("Maximum 32 named frames".into());
    }
    frames::define(&mut m, name)?;
    if !dry {
        doc.session.apply(Command::ChangeMeasure(Box::new(m)));
    }
    Ok(())
}

pub(super) fn detach(doc: &mut Doc, id: MarkupId, dry: bool) -> Result<(), String> {
    let mut m = editable(doc, id)?.clone();
    if let Some(source) = frames::source(&m) {
        if let Some(art) = doc.session.frame_art.as_ref().and_then(|a| a.get(&source.to_nm())) {
            m.extras.clip = Some(art.clone());
        }
    } else if frames::names(&m).next().is_none() {
        return Err("Select a linked view or named frame".into());
    }
    frames::detach(&mut m);
    if !dry {
        doc.session.apply(Command::ChangeMeasure(Box::new(m)));
    }
    Ok(())
}

/// Use a second rectangle as destination so the same gesture and coordinate
/// rules handle rotated, off-paper and cross-page placements.
pub(super) fn place(doc: &mut Doc, name: &str, id: MarkupId, dry: bool) -> Result<(), String> {
    let mut view = editable(doc, id)?.clone();
    if view.kind != MarkupKind::Box || frames::names(&view).next().is_some() {
        return Err("Select a separate destination rectangle".into());
    }
    let source = sources(doc).find(|m| frames::names(m).any(|n| n == name)).ok_or("Drawing frame not found")?;
    if !doc.session.layers().is_visible(source.layer) {
        return Err("The source layer is hidden".into());
    }
    let art = doc
        .session
        .frame_art
        .as_ref()
        .and_then(|a| a.get(&source.id.to_nm()))
        .ok_or("Frame is preparing; retry once it is ready")?;
    let Geometry::Polygon { pts, holes } = &mut view.geometry else { return Err("Expected a rectangle".into()) };
    if pts.len() != 4 || !holes.is_empty() {
        return Err("Choose a rectangle without cutouts".into());
    }
    // Rectangle anchors may start at any corner. Use the displayed axes.
    let sheet = doc.first_sheet_showing(view.page as usize).ok_or("Destination sheet missing")?;
    let g = doc.sheet_geometry(sheet).ok_or("Load destination geometry first")?;
    let seen: Vec<_> = pts.iter().map(|p| g.to_view(p.x as f32, p.y as f32)).collect();
    let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for (x, y) in seen {
        l = l.min(x);
        r = r.max(x);
        t = t.min(y);
        b = b.max(y);
    }
    let size = arrange::sheet_size(doc, sheet).ok_or("Destination size unavailable")?;
    let scale = (f64::from((r - l) * size.x) / art.size[0]).min(f64::from((b - t) * size.y) / art.size[1]);
    if !scale.is_finite() || scale <= 0. {
        return Err("Destination must have positive size".into());
    }
    let right = l + (scale * art.size[0]) as f32 / size.x;
    let bottom = t + (scale * art.size[1]) as f32 / size.y;
    *pts = [(l, bottom), (right, bottom), (right, t), (l, t)]
        .map(|(x, y)| {
            let (x, y) = g.from_view(x, y);
            Pt::new(x.into(), y.into())
        })
        .to_vec();
    art.placement(pts).ok_or("Invalid view placement")?;
    view.kind = MarkupKind::Clip;
    view.extras.clip = Some(art.clone());
    frames::link(&mut view, source.id);
    if !dry {
        doc.session.apply(Command::ChangeMeasure(Box::new(view)));
    }
    Ok(())
}

fn capture(
    snapshot: crate::document::Snapshot,
    plans: Vec<(Vec<String>, clip::PreparedLift)>,
) -> Result<frames::Artwork, String> {
    let mut parsed = None;
    let mut art = frames::Artwork::new();
    let mut bytes = 0;
    for (names, plan) in plans {
        if let Some(g) = plan.blank {
            plan.capture.run(Ok(&crate::annots::blank_sheet(g)));
        } else {
            let pdf =
                parsed.get_or_insert_with(|| gpu_lines::lopdf::Document::load_mem(snapshot.bytes()).map_err(|e| e.to_string()));
            plan.capture.run(pdf.as_ref().map_err(Clone::clone));
        }
        let lifted = plan.result.recv().map_err(|e| e.to_string())??;
        bytes += lifted.art.pdf.len();
        if bytes > 64 * 1024 * 1024 {
            return Err("Frame artwork exceeds 64 MiB".into());
        }
        for key in names {
            art.insert(key, lifted.art.clone());
        }
    }
    Ok(art)
}

impl App {
    pub(super) fn frames_ready(&self) -> bool {
        self.doc.as_ref().is_none_or(|doc| self.frames.ready == Some(revision(doc)) || sources(doc).next().is_none())
    }

    pub(super) fn refresh_frames(&mut self) {
        let Some(doc) = self.doc.as_mut() else { return };
        let key = revision(doc);
        if self.frames.ready == Some(key) || self.frames.failed == Some(key) {
            return;
        }
        if let Some((started, rx)) = &self.frames.worker {
            let result = match rx.try_recv() {
                Ok(value) => value,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err("Frame worker stopped".into()),
            };
            let current = *started == key;
            self.frames.worker = None;
            if current {
                match result {
                    Ok(art) => {
                        doc.session.frame_art = Some(Arc::new(art));
                        self.frames.ready = Some(key);
                    }
                    Err(error) => {
                        self.frames.failed = Some(key);
                        self.toast(error);
                    }
                }
                return;
            }
        }
        if self.drag.is_some() || !matches!(doc.measurements, MeasureRead::Ready) {
            return;
        }
        if doc.session.frame_sources().next().is_none() && doc.session.frame_art.is_none() {
            self.frames.ready = Some(key);
            return;
        }
        let mut plans = Vec::new();
        for source in sources(doc).take(32) {
            let page = source.page as usize;
            if page >= doc.sizes.len()
                || doc.first_sheet_showing(page).is_none()
                || !doc.session.layers().is_visible(source.layer)
            {
                continue;
            }
            let Ok(bounds) = region(source) else { continue };
            let names = std::iter::once(source.id.to_nm()).chain(frames::names(source).map(str::to_string)).collect();
            plans.push((names, clip::frame_capture(doc, page, bounds)));
        }
        if plans.is_empty() {
            if doc.session.frame_art.is_some() {
                doc.session.frame_art = Some(Arc::default());
            }
            self.frames.ready = Some(key);
            return;
        }
        let snapshot = doc.snapshot.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = self.ctx.clone();
        self.frames.worker = Some((key, rx));
        std::thread::spawn(move || {
            let _ = tx.send(capture(snapshot, plans));
            ctx.request_repaint();
        });
    }
}
