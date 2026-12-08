//! Page calibration - verify and apply measurement scales, or explicitly mark a printed scale unverified.
//!
//! MCP supplies ratios in displayed axes or references in unrotated PDF points.
//! Commit via Session; never alter other pages, detail viewports or explicit overrides.
//!
//! PATH: src/app/control/scale.rs
//! CONSUMED BY: src/app/control.rs (get_page_scale, verify_page_scale, set_page_scale,
//! set_unverified_page_scale).
mod check;
use super::*;
use api::page_scale::{AxisRatios, Calibration, Dimension, PageScale, Reference};
use markup_model::{Pt, Rect as PageRect, Scale, ScaleId, ScaleRef, ScaleStore, Viewport, ViewportId};
use markup_model::scale::{MAX_AXIS_SKEW_DEGREES, METRES_PER_POINT};

// Persist the qualification in the human-readable PDF /Measure ratio label, not the numeric units.
const UNVERIFIED: &str = " (unverified printed scale)";

pub(super) struct Proposal {
    id: String,
    target: DocumentTarget,
    page: u32,
    ratios: AxisRatios,
}

fn inside(bounds: PdfBox, [x, y]: [f64; 2]) -> bool {
    (bounds.left as f64..=bounds.right as f64).contains(&x) && (bounds.bottom as f64..=bounds.top as f64).contains(&y)
}

fn axis_ratio(reference: &Reference, bounds: PdfBox, axis: usize) -> Result<f64, Error> {
    if !inside(bounds, reference.from) || !inside(bounds, reference.to) {
        return Err(invalid("Reference endpoints must be finite and inside the visible page in unrotated PDF points"));
    }
    let delta = |i: usize| (reference.to[i] - reference.from[i]).abs();
    let along = delta(axis);
    if along == 0.0 || delta(1 - axis) > along * MAX_AXIS_SKEW_DEGREES.to_radians().tan() {
        return Err(invalid("Reference must have positive span and be within 2 degrees of its displayed axis"));
    }
    if !reference.real_metres.is_finite() || reference.real_metres <= 0.0 {
        return Err(invalid("real_metres must be finite and positive"));
    }
    Ok(reference.real_metres / (along * METRES_PER_POINT))
}

fn ratios(input: &Calibration, geometry: PageGeometry) -> Result<AxisRatios, Error> {
    let (h, v) = match input {
        Calibration::Ratios { horizontal, vertical } => (*horizontal, vertical.unwrap_or(*horizontal)),
        Calibration::References { horizontal, vertical } => {
            // Quarter turns swap the displayed axes. Signs cannot affect a length.
            let across = usize::from(geometry.rotation % 2);
            (axis_ratio(horizontal, geometry.bounds, across)?, axis_ratio(vertical, geometry.bounds, 1 - across)?)
        }
    };
    if ![h, v].iter().all(|n| (1e-6..=1e9).contains(n)) {
        return Err(invalid("Each resulting 1:N ratio must have a finite denominator N between 0.000001 and 1000000000"));
    }
    Ok(AxisRatios { horizontal: h, vertical: v })
}

impl App {
    fn scale_context(&mut self, page: u32) -> Result<(u32, PageGeometry), Error> {
        self.control_idle()?;
        let sheet = self.control_page(page)?;
        self.control_measurements_ready()?;
        let doc = self.doc.as_ref().unwrap();
        let geometry = doc.sheet_geometry(sheet).ok_or_else(|| Error::new(ErrorCode::Busy, "Page geometry is loading; read this page and retry"))?;
        Ok((doc.sheet_page(sheet).unwrap() as u32, geometry))
    }

    fn current_ratios(&self, file_page: u32, geometry: PageGeometry) -> Option<AxisRatios> {
        self.page_scale(file_page as usize).map(|scale| {
            let (h, v) = scale.view_axes(geometry.rotation);
            AxisRatios { horizontal: h / METRES_PER_POINT, vertical: v / METRES_PER_POINT }
        })
    }

    pub(super) fn control_get_scale(&mut self, page: u32) -> Result<api::Data, Error> {
        let (file_page, geometry) = self.scale_context(page)?;
        Ok(self.scale_result(page, file_page, geometry))
    }

    fn scale_result(&self, page: u32, file_page: u32, geometry: PageGeometry) -> api::Data {
        let warning = self.page_scale(file_page as usize).filter(|s| s.label.ends_with(UNVERIFIED))
            .map(|_| format!("Page {page}: printed scale applied, not independently verified. Check a known dimension before relying on quantities."));
        api::Data::PageScale(PageScale { page, rotation_quarters: geometry.rotation, ratios: self.current_ratios(file_page, geometry), warning })
    }

    pub(super) fn control_verify_scale(&mut self, page: u32, candidate: Option<Calibration>, checks: Vec<Dimension>, tolerance: Option<f64>) -> Result<api::Data, Error> {
        // A new check supersedes the previous one, including one that now fails.
        self.control.verified_scale = None;
        let (file_page, geometry) = self.scale_context(page)?;
        let viewports = self.doc.as_ref().unwrap().session.scales().viewports(file_page);
        let ratios = match &candidate {
            Some(input) => {
                if let Calibration::References { horizontal, vertical } = input {
                    if [horizontal, vertical].iter().any(|r| check::crosses_detail(r.from, r.to, viewports)) {
                        return Err(invalid("Calibration references must not cross a detail viewport"));
                    }
                }
                ratios(input, geometry)?
            }
            None => self.current_ratios(file_page, geometry).ok_or_else(|| invalid("No page scale is set; supply a proposed calibration"))?,
        };
        let mut report = check::verify(page, geometry, ratios, candidate.as_ref(), checks, tolerance, viewports)?;
        if report.checks.iter().any(|c| !c.passed) {
            self.control.failed_scale_check = Some((self.control_state().document.unwrap(), file_page, report.ratios.clone()));
        }
        if report.passed && candidate.is_some() {
            let id = format!("{}-scale-{}", self.control.instance, self.control.next_scale);
            self.control.next_scale += 1;
            self.control.verified_scale = Some(Proposal { id: id.clone(), target: self.control_state().document.unwrap(), page, ratios: report.ratios.clone() });
            report.verification_id = Some(id);
        }
        Ok(api::Data::ScaleVerification(report))
    }

    pub(super) fn control_set_scale(&mut self, page: u32, id: &str) -> Result<api::Data, Error> {
        self.control_editable()?;
        let (file_page, geometry) = self.scale_context(page)?;
        let verified = self.control.verified_scale.as_ref().filter(|p| p.id == id && p.page == page)
            .ok_or_else(|| invalid("Verify the proposed scale against independent dimensions on this sheet before applying it"))?;
        if Some(&verified.target) != self.control_state().document.as_ref() {
            return Err(Error::new(ErrorCode::StaleDocument, "The drawing changed after scale verification; verify again"));
        }
        let r = verified.ratios.clone();
        self.apply_control_scale(page, file_page, geometry, r, false)
    }

    pub(super) fn control_set_printed_scale(&mut self, page: u32, horizontal: f64, vertical: Option<f64>) -> Result<api::Data, Error> {
        self.control_editable()?;
        let (file_page, geometry) = self.scale_context(page)?;
        let r = ratios(&Calibration::Ratios { horizontal, vertical }, geometry)?;
        let target = self.control_state().document;
        let failed_before = |(t, p, tried): &(DocumentTarget, u32, AxisRatios)| Some(t) == target.as_ref() && *p == file_page && tried.horizontal == r.horizontal && tried.vertical == r.vertical;
        if self.control.failed_scale_check.as_ref().is_some_and(failed_before) {
            return Err(invalid("This scale failed a known dimension check. Resolve the discrepancy rather than applying it as unchecked."));
        }
        self.apply_control_scale(page, file_page, geometry, r, true)
    }

    fn apply_control_scale(&mut self, page: u32, file_page: u32, geometry: PageGeometry, ratios: AxisRatios, unverified: bool) -> Result<api::Data, Error> {
        if let Some(updated) = self.scales_with(file_page, geometry, ratios, unverified)? {
            self.doc.as_mut().unwrap().session.apply(Command::SetScales(updated));
        }
        self.control.verified_scale = None;
        if unverified {
            self.toast(format!("Page {page}: printed scale applied — not independently verified."));
        }
        Ok(self.scale_result(page, file_page, geometry))
    }

    /// The document's scales with `ratios` as the page's default; `None` when that
    /// is already so. A page-only write must not recalibrate other users of the
    /// scale (the interactive panel intentionally supports recalibrating linked
    /// pages), so a shared scale is split off under a new id.
    fn scales_with(&self, file_page: u32, geometry: PageGeometry, ratios: AxisRatios, unverified: bool) -> Result<Option<ScaleStore>, Error> {
        let AxisRatios { horizontal, vertical } = ratios;
        let doc = self.doc.as_ref().unwrap();
        let store = doc.session.scales();
        let default = store.page_default(file_page);
        let existing = default.and_then(|vp| store.scale(vp.scale));
        let mut value = Scale::from_ratio(existing.map_or_else(ScaleId::new, |s| s.id), horizontal).map_err(|e| invalid(e.to_string()))?;
        if horizontal != vertical {
            value = value.with_vertical(1.0, vertical * METRES_PER_POINT, geometry.rotation).map_err(|e| invalid(e.to_string()))?;
        }
        value.display = existing.map_or_else(|| self.units.display(), |s| s.display);
        value.precision = existing.map_or_else(|| self.units.precision(), |s| s.precision);
        if unverified {
            value.label.push_str(UNVERIFIED);
        }
        if existing.is_some_and(|old| same_calibration(old, &value, unverified)) {
            return Ok(None);
        }
        if default.is_some_and(|vp| shared_scale(store, vp, doc.session.measures())) {
            value.id = ScaleId::new();
        }
        let mut updated = store.clone();
        let scale = value.id;
        updated.set_scale(value);
        match default {
            Some(vp) => {
                updated.set_viewport(Viewport { scale, ..vp.clone() });
            }
            None => {
                let b = geometry.bounds;
                let bbox = PageRect::from_corners(Pt::new(b.left.into(), b.bottom.into()), Pt::new(b.right.into(), b.top.into()));
                // /VP lookup is last match wins; detail viewports must still win.
                updated.insert_viewport(Viewport { id: ViewportId::new(), page: file_page, bbox, name: String::new(), scale, whole_page: true }, 0);
            }
        }
        Ok(Some(updated))
    }
}

/// Whether `value` calibrates exactly as `old` does, verified or not alike.
fn same_calibration(old: &Scale, value: &Scale, unverified: bool) -> bool {
    old.metres_per_point_x == value.metres_per_point_x && old.metres_per_point_y == value.metres_per_point_y && old.label.ends_with(UNVERIFIED) == unverified
}

/// Whether anything besides the page default `vp` uses its scale: another
/// viewport, or a measurement overriding to it.
fn shared_scale(store: &ScaleStore, vp: &Viewport, measures: &markup_model::MarkupStore) -> bool {
    let other_viewport = store.pages().any(|p| store.viewports(p).iter().any(|v| v.id != vp.id && v.scale == vp.scale));
    other_viewport || measures.iter().any(|(m, _)| m.scale_ref == ScaleRef::Override(vp.scale))
}

#[cfg(test)]
mod tests {
    use super::*;
    use api::Command as C;
    use crate::app::tests::app_with_a_document;

    const CROP: PdfBox = PdfBox { left: 36., bottom: 18., right: 390., top: 540. };
    fn setup() -> App {
        let (mut app, _) = app_with_a_document();
        let doc = app.doc.as_mut().unwrap();
        doc.measurements = MeasureRead::Ready;
        doc.geometry.fill(Some(PageGeometry { bounds: CROP, rotation: 1 }));
        app
    }
    fn run(app: &mut App, command: C) -> api::Result {
        app.execute_control(api::Request { target: app.control_state().document, command })
    }
    fn read(app: &mut App, page: u32) -> Option<AxisRatios> {
        let Some(api::Data::PageScale(value)) = run(app, C::GetPageScale { page }).unwrap().data else { panic!("no scale response") };
        value.ratios
    }
    fn set(page: u32, id: &str) -> C { C::SetPageScale { page, verification_id: id.into() } }
    fn proposed(h: f64, v: Option<f64>) -> Calibration { Calibration::Ratios { horizontal: h, vertical: v } }
    fn dim(label: &str, from: [f64; 2], to: [f64; 2], known_metres: f64) -> Dimension {
        Dimension { label: label.into(), from, to, known_metres }
    }
    // Independently labeled 72 pt spans on this synthetic sheet, away from the detail viewport.
    fn witnesses(x: f64, y: f64) -> Vec<Dimension> {
        vec![dim("Grids C–D", [200., 400.], [272., 400.], x), dim("Elevation 1–2", [300., 260.], [300., 332.], y)]
    }
    fn probe(app: &mut App, page: u32, calibration: Option<Calibration>, checks: Vec<Dimension>, tolerance_percent: Option<f64>) -> api::Result {
        run(app, C::VerifyPageScale { page, calibration, checks, tolerance_percent })
    }
    fn report(response: api::Response) -> api::page_scale::ScaleVerification {
        let Some(api::Data::ScaleVerification(r)) = response.data else { panic!("no report") }; r
    }
    fn accepted(app: &mut App, page: u32, calibration: Calibration, checks: Vec<Dimension>) -> String {
        let r = report(probe(app, page, Some(calibration), checks, None).unwrap());
        assert!(r.passed, "{r:?}"); r.verification_id.unwrap()
    }
    fn set_uniform(app: &mut App) {
        let id = accepted(app, 1, proposed(100., None), witnesses(2.54, 2.54));
        run(app, set(1, &id)).unwrap();
    }
    fn reference(from: [f64; 2], to: [f64; 2], metres: f64) -> Reference { Reference { from, to, real_metres: metres } }
    fn pair(app: &mut App, page: u32) -> (f64, f64) {
        let s = read(app, page).unwrap(); (s.horizontal, s.vertical)
    }

    #[test]
    fn unverified_is_not_a_pass_and_a_real_check_can_replace_the_warning() {
        let mut app = setup();
        let printed = || C::SetUnverifiedPageScale { page: 1, horizontal: 100., vertical: None };
        let Some(api::Data::PageScale(unchecked)) = run(&mut app, printed()).unwrap().data else { panic!() };
        assert!(unchecked.warning.is_some());
        assert!(app.control.verified_scale.is_none());
        let id = accepted(&mut app, 1, proposed(100., None), witnesses(2.54, 2.54));
        let Some(api::Data::PageScale(set)) = run(&mut app, set(1, &id)).unwrap().data else { panic!() };
        assert!(set.warning.is_none());
        run(&mut app, C::Invoke { action: api::Action::Undo }).unwrap();
        assert!(matches!(run(&mut app, C::GetPageScale {page:1}).unwrap().data, Some(api::Data::PageScale(s)) if s.warning.is_some()));
        assert!(!report(probe(&mut app, 1, Some(proposed(100., None)), witnesses(5.08, 5.08), None).unwrap()).passed);
        assert!(run(&mut app, printed()).is_err());
    }

    #[test]
    fn calibration_uses_displayed_axes_and_shared_source_page_of_turned_copy() {
        let mut app = setup();
        assert!(read(&mut app, 1).is_none());
        app.sheets_mut(|a| {
            a.click(0, false, false);
            a.duplicate();
            a.rotate(1);
        });
        // Native /Rotate=90, copy turned a further 90: displayed horizontal is PDF x on the copy.
        let h = reference([100., 100.], [172., 100.], 2.54); // one inch on paper corresponds to 100 inches
        let v = reference([100., 100.], [100., 172.], 0.254);
        let old = app.control_state().document;
        let id = accepted(&mut app, 2, Calibration::References { horizontal: h, vertical: v }, witnesses(2.54, 0.254));
        assert_eq!(app.control_state().document, old, "verification must not edit the document");
        assert!(run(&mut app, set(1, &id)).is_err(), "duplicate is not the verified displayed sheet");
        run(&mut app, set(2, &id)).unwrap();
        let (h, v) = pair(&mut app, 2);
        assert!((h - 100.).abs() < 1e-9 && (v - 10.).abs() < 1e-9);
        assert_eq!(pair(&mut app, 1), (v, h));
        assert!(read(&mut app, 3).is_none());
        assert_eq!(app.execute_control(api::Request { command: set(2, &id), target: old }).unwrap_err().code, ErrorCode::StaleDocument);
        run(&mut app, C::Invoke { action: api::Action::Undo }).unwrap();
        assert!(read(&mut app, 2).is_none());
        run(&mut app, C::Invoke { action: api::Action::Redo }).unwrap();
        assert_eq!(pair(&mut app, 2), (h, v));
    }

    #[test]
    fn wrong_printed_scale_reports_error_without_edit_or_usable_id() {
        use api::page_scale::Axis;
        let mut app = setup();
        let before = app.control_state().document;
        let id = accepted(&mut app, 1, proposed(100., None), witnesses(2.54, 2.54));
        let r = report(probe(&mut app, 1, Some(proposed(90., Some(50.))), witnesses(1.27, 2.54), None).unwrap());
        assert!(!r.passed && r.verification_id.is_none() && r.missing_axes.is_empty());
        assert!(r.checks[0].passed && !r.checks[1].passed);
        assert_eq!(r.checks[1].axis, Axis::Horizontal); // PDF y on the rotated fixture
        assert!((r.checks[1].calculated_metres - 2.286).abs() < 1e-9 && (r.checks[1].error_percent + 10.).abs() < 1e-9);
        assert!(run(&mut app, set(1, &id)).is_err(), "failed recheck supersedes old pass");
        let mut vertical_only = witnesses(1.27, 2.54);
        vertical_only.truncate(1);
        let partial = report(probe(&mut app, 1, Some(proposed(100., Some(50.))), vertical_only, None).unwrap());
        assert!(!partial.passed && partial.verification_id.is_none());
        assert_eq!(partial.missing_axes, [Axis::Horizontal]);
        assert_eq!(before, app.control_state().document);
        assert!(read(&mut app, 1).is_none());
    }

    #[test]
    fn current_scale_can_be_checked_but_stale_proposals_cannot_be_applied() {
        let mut app = setup();
        assert!(probe(&mut app, 1, None, witnesses(2.54, 2.54), None).is_err());
        let id = accepted(&mut app, 1, proposed(100., None), witnesses(2.54, 2.54));
        run(&mut app, C::Sheets { request: crate::control::sheets::Request::SetLabel { page: 1, label: Some("Other edit".into()) } }).unwrap();
        assert_eq!(run(&mut app, set(1, &id)).unwrap_err().code, ErrorCode::StaleDocument);
        set_uniform(&mut app);
        let before = app.control_state().document;
        let diagonal = dim("Diagonal 3.175 m", [100., 100.], [154., 172.], 3.175); // 90 pt
        let r = report(probe(&mut app, 1, None, vec![diagonal], Some(0.)).unwrap());
        assert!(r.passed && r.verification_id.is_none());
        assert_eq!(before, app.control_state().document);
    }

    #[test]
    fn reject_circular_or_invalid_evidence() {
        let mut app = setup();
        let refs = Calibration::References { horizontal: reference([100., 100.], [100., 172.], 2.54), vertical: reference([100., 100.], [172., 100.], 2.54) };
        let same = dim("Same span, reversed; offset dimension line", [150., 172.], [150., 100.], 2.54);
        assert!(probe(&mut app, 1, Some(refs), vec![same], None).is_err());
        for bad in [dim("", [100., 100.], [172., 100.], 2.54), dim("outside", [0., 0.], [72., 0.], 2.54),
                    dim("zero", [100., 100.], [100., 100.], 2.54), dim("bad value", [100., 100.], [172., 100.], -1.)] {
            assert!(probe(&mut app, 1, Some(proposed(100., None)), vec![bad], None).is_err());
        }
        assert!(probe(&mut app, 1, Some(proposed(100., None)), vec![], None).is_err());
        assert!(probe(&mut app, 1, Some(proposed(100., None)), witnesses(2.54, 2.54), Some(100.)).is_err());
        assert!(read(&mut app, 1).is_none());
    }

    #[test]
    fn recalibrating_one_page_does_not_change_a_linked_page_or_its_default_viewport() {
        let mut app = setup();
        set_uniform(&mut app);
        let session = &mut app.doc.as_mut().unwrap().session;
        let mut scales = session.scales().clone();
        let vp = scales.page_default(0).unwrap().clone();
        scales.copy_page_scale(0, [1], |_| vp.bbox).unwrap();
        session.apply(Command::SetScales(scales));
        let id = accepted(&mut app, 1, proposed(500., Some(100.)), witnesses(2.54, 12.7));
        run(&mut app, set(1, &id)).unwrap();
        let (h, v) = pair(&mut app, 2);
        assert!((h - 100.).abs() < 1e-9 && (v - 100.).abs() < 1e-9);
        let store = app.doc.as_ref().unwrap().session.scales();
        assert_ne!(store.page_default(0).unwrap().scale, vp.scale);
        assert_eq!(store.page_default(1).unwrap().scale, vp.scale);
        assert_eq!(store.page_default(0).unwrap().id, vp.id);
    }

    #[test]
    fn inserting_a_default_preserves_existing_detail_viewport_precedence() {
        let mut app = setup();
        let session = &mut app.doc.as_mut().unwrap().session;
        let mut scales = session.scales().clone();
        let id = ScaleId::new();
        scales.set_scale(Scale::from_ratio(id, 10.).unwrap());
        scales.set_viewport(Viewport { id: ViewportId::new(), page: 0, name: "Detail".into(), scale: id, whole_page: false,
            bbox: PageRect::from_corners(Pt::new(50., 50.), Pt::new(120., 120.)) });
        session.apply(Command::SetScales(scales));
        assert!(read(&mut app, 1).is_none(), "no default, even though a detail has its own scale");
        let crossed = dim("through detail", [40., 75.], [184., 75.], 5.08);
        assert!(probe(&mut app, 1, Some(proposed(100., None)), vec![crossed], None).is_err());
        set_uniform(&mut app);
        let store = app.doc.as_ref().unwrap().session.scales();
        let (detail, _) = store.resolve(0, Some(Pt::new(70., 70.)), ScaleRef::Page).unwrap();
        assert_eq!(detail.id, id, "new default must not hide the detail");
        let (outside, _) = store.resolve(0, Some(Pt::new(150., 150.)), ScaleRef::Page).unwrap();
        assert!((outside.ratio().unwrap() - 100.).abs() < 1e-9);
    }

    #[test]
    fn invalid_calibration_does_not_edit_and_read_is_allowed_while_writes_are_blocked() {
        let mut app = setup();
        let before = app.control_state().document;
        assert!(app.execute_control(api::Request { command: set(1, "unknown"), target: None }).is_err());
        let verify = C::VerifyPageScale { page: 1, calibration: Some(proposed(100., None)), checks: witnesses(2.54, 2.54), tolerance_percent: None };
        assert!(app.execute_control(api::Request { command: verify, target: None }).is_err(), "require the drawing target that supplied the witness geometry");
        let good_v = reference([100.,100.], [172.,100.], 5.);
        for h in [reference([100.,100.],[172.,100.],5.), reference([0.,0.],[0.,72.],5.), reference([100.,100.],[100.,172.],f64::NAN)] {
            let bad = Calibration::References { horizontal: h, vertical: good_v.clone() };
            assert_eq!(probe(&mut app, 1, Some(bad), witnesses(1., 1.), None).unwrap_err().code, ErrorCode::InvalidParameters);
        }
        for n in [0., -1., f64::INFINITY, 1e100] {
            let bad = Calibration::Ratios { horizontal: n, vertical: None };
            assert!(probe(&mut app, 1, Some(bad), witnesses(1., 1.), None).is_err());
        }
        assert_eq!(app.control_state().document, before);
        app.doc.as_mut().unwrap().session.block_editing(true);
        assert!(read(&mut app, 1).is_none());
        let id = accepted(&mut app, 1, proposed(100., None), witnesses(2.54, 2.54));
        assert!(run(&mut app, set(1, &id)).is_err());
        app.doc.as_mut().unwrap().measurements = MeasureRead::Reading;
        assert_eq!(run(&mut app, C::GetPageScale { page: 1 }).unwrap_err().code, ErrorCode::Busy);
    }
}
