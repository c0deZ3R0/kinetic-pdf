//! Areas traced from vector shapes - the `vector_shapes` anchor of `place`.
//!
//! The outlines come from `App::vector_outlines`, the one implementation behind
//! the vectors area's `outlines`, so a placed area is exactly the polygon that
//! read reports, subtraction and union included. Each polygon becomes one area
//! measurement with its holes as cutouts, planned like any other placement
//! (`styled`, the shared validity check) so batches stay one undo step. Each polygon
//! keeps its contributing source ids and can receive its own numbered label. A shape
//! whose outline has an error fails its item with that error. Only the area tool
//! takes a traced outline: drawings have no closed-outline tool and highlights
//! cover text.
//!
//! PATH: src/app/control/markups/trace.rs
//! CONSUMED BY: src/app/control/markups.rs (place)
use super::place::{check_label, styled, with_colour, Object, Planned};
use super::*;
use crate::app::tools::ToolKey;
use crate::control::markups::{Anchor, Placement, Traced};
use crate::control::vectors::{OutlineOptions, MAX_IDS as MAX_SHAPES};
use markup_model::outline::Polygon;

/// One item's outlines, in PDF points on its page.
pub(super) struct Outlines {
    pub(super) polygons: Vec<Polygon>,
    sources: Vec<Vec<String>>,
    /// Their area in square points, as the vectors area reports it.
    pub(super) area_pt2: f64,
}

impl Outlines {
    pub(super) fn vertices(&self) -> usize {
        self.polygons.iter().map(Polygon::points).sum()
    }
}

/// Each item's outlines: `None` for an item with another anchor.
pub(super) type TracedItems = Vec<Option<Result<Outlines, Error>>>;

impl App {
    /// Traces every `vector_shapes` item. While any page's vectors are still
    /// being read the whole request is `busy`, so it is retried as one rather
    /// than checked with items missing; other errors belong to their item.
    pub(super) fn trace_items(&mut self, items: &[Placement]) -> Result<TracedItems, Error> {
        let mut traced = Vec::with_capacity(items.len());
        let mut reading = None;
        for item in items {
            let Anchor::VectorShapes { ids, options, .. } = &item.anchor else {
                traced.push(None);
                continue;
            };
            let outlines = self.trace(item.page, ids, options);
            if let Err(error) = &outlines {
                if error.code == ErrorCode::Busy {
                    reading = Some(Error::new(ErrorCode::Busy, error.message.clone()));
                }
            }
            traced.push(Some(outlines));
        }
        match reading {
            Some(busy) => Err(busy),
            None => Ok(traced),
        }
    }

    /// The outlines of shapes `ids` on displayed page `page`. Fails on the first
    /// shape that has no usable outline, with the reason the vectors area gives.
    fn trace(&mut self, page: u32, ids: &[String], options: &OutlineOptions) -> Result<Outlines, Error> {
        if ids.is_empty() || ids.len() > MAX_SHAPES {
            return Err(invalid(format!("Give 1 to {MAX_SHAPES} shape ids from kinetic_read_vectors")));
        }
        let mut polygons = Vec::new();
        let mut area_pt2 = 0.0;
        let mut sources = Vec::new();
        // One outline per id in order, or one for them all with `union`.
        for (at, outline) in self.vector_outlines(page, ids, options)?.into_iter().enumerate() {
            match outline.cleaned {
                Ok(cleaned) => {
                    area_pt2 += cleaned.area;
                    for i in 0..cleaned.polygons.len() {
                        sources.push(if options.union { outline.sources[i].iter().map(|&source| ids[source].clone()).collect() } else { vec![ids[at].clone()] });
                    }
                    polygons.extend(cleaned.polygons);
                }
                Err(why) => {
                    let shapes = if options.union { ids.join(", ") } else { ids[at].clone() };
                    let reason = crate::app::control::vectors::outline_error(why, options.combines());
                    return Err(invalid(format!("Shape {shapes}: {reason}")));
                }
            }
        }
        Ok(Outlines { polygons, sources, area_pt2 })
    }

    /// One area per polygon of `outlines`, with the item's tool and label, and
    /// what they measure. Nothing is edited.
    pub(super) fn plan_traced(&self, index: usize, item: &Placement, outlines: &Outlines) -> Result<(Vec<Planned>, Traced), Error> {
        check_label(&item.label)?;
        let (key, kind, settings) = self.placement_tool(item.kind.as_deref(), item.preset.as_ref())?;
        let settings = with_colour(settings, item.colour)?;
        let ToolKey::Measure(tool) = key else {
            return Err(not_an_area());
        };
        if tool.kind() != Some(markup_model::MarkupKind::Area) {
            return Err(not_an_area());
        }
        let sheet = self.control_page(item.page)?;
        let doc = self.control_document()?;
        let geometry = doc
            .sheet_geometry(sheet)
            .ok_or_else(|| Error::new(ErrorCode::Busy, "Page geometry is loading; read the page and retry"))?;
        let file_page = doc.sheet_page(sheet).unwrap();
        let mut planned = Vec::with_capacity(outlines.polygons.len());
        let mut area_m2 = Some(0.0);
        for (i,polygon) in outlines.polygons.iter().enumerate() {
            let label = if matches!(item.anchor, Anchor::VectorShapes { numbered: true, .. }) {
                let base = if item.label.is_empty() { &settings.defaults.description } else { &item.label };
                format!("{base} {}", i + 1).trim_start().to_owned()
            } else { item.label.clone() };
            check_label(&label)?;
            check_on_page(polygon, geometry)?;
            let ring = markup_model::Geometry::Polygon { pts: polygon.outer.clone(), holes: polygon.holes.clone() };
            let shape = styled(markup_model::Markup::new(file_page as u32, markup_model::MarkupKind::Area, ring), &settings, &label)?;
            let measured = measured_area(&doc.session, &shape);
            area_m2 = area_m2.zip(measured).map(|(sum, area)| sum + area);
            planned.push(Planned {
                page: item.page,
                sheet,
                file_page,
                kind: kind.clone(),
                settings: settings.clone(),
                label,
                points: Vec::new(),
                quads: Vec::new(),
                object: Object::Shape(Box::new(shape)),
            });
        }
        let traced = Traced { index, sources: outlines.sources.clone(), ids: Vec::new(), polygons: planned.len(), area_pt2: outlines.area_pt2, area_m2 };
        Ok((planned, traced))
    }
}

fn not_an_area() -> Error {
    Error::new(ErrorCode::Unsupported, "Vector shapes can only be placed as area measurements: use measure.area or an area preset")
}

/// A traced polygon must lie on the visible page, as every placement must.
fn check_on_page(polygon: &Polygon, geometry: PageGeometry) -> Result<(), Error> {
    let page = geometry.bounds;
    let on_page = |p: &markup_model::Pt| page.contains(p.x as f32, p.y as f32);
    if !polygon.outer.iter().all(on_page) {
        return Err(invalid("A traced outline runs off the visible page; pick shapes inside page_bounds or place points instead"));
    }
    Ok(())
}

/// The area in square metres `shape` would measure once placed, with the
/// scale the measurement store would give it.
fn measured_area(session: &crate::session::Session, shape: &markup_model::Markup) -> Option<f64> {
    let scale = session.scales().resolve(shape.page, shape.geometry.first_point(), shape.scale_ref);
    let quantities = markup_model::quantity::quantities(shape, scale.map(|(scale, _)| scale)).ok()?;
    if quantities.uncalibrated {
        return None;
    }
    quantities.area_m2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app_with_a_document;
    use crate::control::markups::{Reply, Request};
    use crate::control::vectors::{self as vectors, Filter};
    use gpu_lines::lopdf::{dictionary, Document, Object, Stream};
    use markup_model::{Geometry, Scale, ScaleId, Viewport, ViewportId};
    use std::time::{Duration, Instant};

    /// A page turned a quarter and cropped away from the origin: a red paving
    /// fill with a blue driveway painted inside it, a kerb line, and a red fill
    /// running off the crop box.
    const PLAN: &str = "1 0 0 rg 100 100 200 100 re f \
        0 0 1 rg 150 120 30 40 re f \
        0 g 2 w 100 300 m 300 300 l S \
        1 0 0 rg 20 400 100 50 re f 310 310 12 12 re f \
        q 1 0 0 1 110 510 cm 0 0 m 6 0 l 5 3 l S 1 4 m 2 5 l S Q \
        q 0 1 -1 0 140 510 cm 0 0 m 6 0 l 5 3 l S 1 4 m 2 5 l S Q \
        q -2 0 0 2 180 510 cm 0 0 m 6 0 l 5 3 l S 1 4 m 2 5 l S Q \
        q -1 0 0 -1 210 510 cm 0 0 m 6 0 l 5 3 l S 1 4 m 2 5 l S Q \
        q 0 -1 1 0 240 510 cm 0 0 m 6 0 l 5 3 l S 1 4 m 2 5 l S Q \
        q 1 0 0 1 270 510 cm 0 0 m 6 0 l 5 3 l S 1 8 m 2 9 l S Q \
        q 1 0 0 RG 1 0 0 1 300 510 cm 0 0 m 6 0 l 5 3 l S 1 4 m 2 5 l S Q";

    fn plan_pdf() -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let content = doc.add_object(Stream::new(dictionary! {}, PLAN.as_bytes().to_vec()));
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content, "Rotate" => 90,
            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            "CropBox" => vec![50.into(), 60.into(), 590.into(), 790.into()],
        });
        doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![Object::from(page)], "Count" => 1 }));
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn app_with_the_plan() -> App {
        let (mut app, _) = app_with_a_document();
        app.tools = crate::app::tools::Tools::default();
        let doc = app.doc.as_mut().unwrap();
        doc.snapshot = crate::document::Snapshot::new(plan_pdf());
        doc.measurements = MeasureRead::Ready;
        doc.geometry[0] = Some(PageGeometry { rotation: 1, bounds: crate::domain::PdfBox { left: 50.0, bottom: 60.0, right: 590.0, top: 790.0 } });
        app
    }

    /// Runs `command` with the current target, waiting while the page's vectors are read.
    fn run(app: &mut App, command: api::Command) -> Result<api::Data, Error> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let target = app.control_state().document;
            match app.execute_control(api::Request { command: command.clone(), target }) {
                Err(e) if e.code == ErrorCode::Busy && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Err(e) => return Err(e),
                Ok(response) => return Ok(response.data.expect("a reply")),
            }
        }
    }

    fn place(app: &mut App, items: Vec<Placement>, validate_only: bool) -> Result<Reply, Error> {
        match run(app, api::Command::Markups { request: Request::Place { items, validate_only } })? {
            api::Data::Markups(reply) => Ok(reply),
            other => panic!("{other:?}"),
        }
    }

    /// Shape ids by painting order.
    fn shape_ids(app: &mut App) -> Vec<String> {
        let list = vectors::Request::List { page: 1, fields: None, filter: Filter { off_page: true, ..Filter::default() }, offset: 0, limit: None };
        let Ok(api::Data::Vectors(vectors::Reply::Shapes { mut shapes, .. })) = run(app, api::Command::Vectors { request: list }) else { panic!("no shapes") };
        shapes.sort_by_key(|shape| shape.order);
        shapes.into_iter().map(|shape| shape.id).collect()
    }

    fn outline_area(app: &mut App, ids: &[String], options: &OutlineOptions) -> f64 {
        let request = vectors::Request::Outlines { page: 1, ids: ids.to_vec(), options: options.clone(), offset: 0, max_points: None };
        let Ok(api::Data::Vectors(vectors::Reply::Outlines { outlines, .. })) = run(app, api::Command::Vectors { request }) else { panic!("no outlines") };
        outlines.iter().map(|outline| outline.area_pt2.unwrap()).sum()
    }

    fn area(ids: &[String], kind: &str, subtract_above: bool) -> Placement {
        let options = OutlineOptions { subtract_above, ..OutlineOptions::default() };
        let anchor = Anchor::VectorShapes { ids: ids.to_vec(), options, numbered: false };
        Placement { kind: Some(kind.into()), preset: None, page: 1, anchor, label: "Paving".into(), colour: None }
    }

    fn checked(reply: Reply) -> Vec<crate::control::markups::Check> {
        let Reply::Validated { items, .. } = reply else { panic!("{reply:?}") };
        items
    }

    #[test]
    fn areas_trace_exactly_what_the_vectors_area_outlines_with_and_without_what_is_painted_on_top() {
        let mut app = app_with_the_plan();
        let first = app.execute_control(api::Request { command: api::Command::Markups { request: Request::Place { items: vec![area(&["x".into()], "measure.area", false)], validate_only: true } }, target: app.control_state().document });
        assert_eq!(first.unwrap_err().code, ErrorCode::Busy, "the whole request waits for the page's vectors");
        let ids = shape_ids(&mut app);
        let (paving, driveway) = (&ids[0..1], &ids[1..2]);
        let whole = outline_area(&mut app, paving, &OutlineOptions::default());
        let showing = outline_area(&mut app, paving, &OutlineOptions { subtract_above: true, ..OutlineOptions::default() });
        assert_eq!((whole, showing), (20_000.0, 18_800.0));

        let before = app.control_state().document;
        let checks = checked(place(&mut app, vec![area(paving, "measure.area", false), area(paving, "measure.area", true)], true).unwrap());
        let traced: Vec<_> = checks.iter().map(|check| check.traced.clone().unwrap()).collect();
        assert_eq!((traced[0].area_pt2, traced[1].area_pt2), (whole, showing));
        assert_eq!((traced[0].polygons, traced[0].area_m2, traced[0].ids.len()), (1, None, 0), "no scale, nothing placed");
        assert_eq!(app.control_state().document, before, "checking edits nothing");

        // With a 1:100 scale, the area is in square metres as Kinetic measures it.
        let session = &mut app.doc.as_mut().unwrap().session;
        let mut scales = session.scales().clone();
        let scale = ScaleId::new();
        scales.set_scale(Scale::from_ratio(scale, 100.0).unwrap());
        let bbox = markup_model::Rect::from_corners(markup_model::Pt::new(0.0, 0.0), markup_model::Pt::new(600.0, 800.0));
        scales.set_viewport(Viewport { id: ViewportId::new(), page: 0, name: String::new(), scale, whole_page: true, bbox });
        session.apply(Command::SetScales(scales));
        let Reply::Placed { ids: placed, traced, .. } = place(&mut app, vec![area(paving, "measure.area", true), area(driveway, "measure.area", false)], false).unwrap() else { panic!() };
        let metres_per_point = 0.0254 / 72.0 * 100.0;
        let expected = showing * metres_per_point * metres_per_point;
        assert!((traced[0].area_m2.unwrap() - expected).abs() < 1e-9);
        assert_eq!((traced[0].ids.clone(), traced[1].ids.clone()), (vec![placed[0].clone()], vec![placed[1].clone()]));
        let doc = app.doc.as_ref().unwrap();
        let id = markup_model::MarkupId::from_nm(&placed[0]).unwrap();
        let shape = doc.session.measures().get(id).unwrap();
        let Geometry::Polygon { holes, .. } = &shape.geometry else { panic!() };
        assert_eq!((shape.kind, holes.len(), shape.meta.label.as_str()), (markup_model::MarkupKind::Area, 1, "Paving"), "the driveway is a cutout");
        let measured = doc.session.measures().measured(id).unwrap().result.as_ref().unwrap();
        assert!((measured.area_m2.unwrap() - expected).abs() < 1e-9, "the list measures what placing reported");

        let undo = api::Command::Invoke { action: api::Action::Undo };
        app.execute_control(api::Request { command: undo, target: app.control_state().document }).unwrap();
        assert_eq!(app.doc.as_ref().unwrap().session.measures().len(), 0, "one undo step for the batch");
    }

    #[test]
    fn labelled_union_reports_the_actual_sources_per_polygon() {
        let mut app = app_with_the_plan();
        let ids = shape_ids(&mut app);
        let mut item = area(&[], "measure.area", false);
        item.anchor = Anchor::VectorShapes { ids: vec![ids[0].clone(),ids[1].clone(),ids[4].clone()], options: OutlineOptions { union: true, ..Default::default() }, numbered: true };
        let Reply::Placed { ids: placed, traced, .. } = place(&mut app, vec![item], false).unwrap() else { panic!() };
        let sources = &traced[0].sources;
        assert!(sources.contains(&ids[0..2].to_vec()) && sources.contains(&vec![ids[4].clone()]));
        for (i,id) in placed.iter().enumerate() {
            let m = app.doc.as_ref().unwrap().session.measures().get(markup_model::MarkupId::from_nm(id).unwrap()).unwrap();
            assert_eq!(m.meta.label, format!("Paving {}", i+1));
        }
    }

    #[test]
    fn symbol_search_groups_rotations_and_size_variants_and_places_their_count() {
        let mut app = app_with_the_plan();
        let ids = shape_ids(&mut app);
        let example = vectors::Example::Ids { ids: ids[5..7].to_vec() };
        let opts = vectors::MatchOptions { mirror: true, tolerance_pt: Some(0.05) };
        let search = |app: &mut App, example, options| {
            let request = vectors::Request::Matches { page: 1, example, options, limit: Some(1), offset: 0 };
            let api::Data::Vectors(vectors::Reply::Matches { paging, variants, matches, .. }) = run(app, api::Command::Vectors { request }).unwrap() else { panic!() };
            assert_eq!(matches.len(), 1);
            (paging.total, variants.into_iter().map(|v| (v.percent,v.count)).collect::<Vec<_>>())
        };
        assert_eq!(search(&mut app, example.clone(), Default::default()), (4, vec![(100,4)]));
        let region = vectors::Example::Region { region: api::PdfRect { left:109.0,bottom:509.0,right:117.0,top:516.0 } };
        assert_eq!(search(&mut app, region, opts.clone()), (5, vec![(100,4),(200,1)]));
        let mut count = area(&[], "measure.count", false);
        count.anchor = Anchor::VectorMatches { example: example.clone(), options: opts.clone(), percent: None };
        let before = app.control_state().document;
        for (kind, variant, tolerance) in [("measure.area", None, 0.1), ("measure.count", Some(51), 0.1), ("measure.count", None, 5.5)] {
            let anchor = Anchor::VectorMatches { example: example.clone(), options: vectors::MatchOptions { tolerance_pt: Some(tolerance), mirror: true }, percent: variant };
            let bad = Placement { kind: Some(kind.into()), anchor, ..count.clone() };
            assert!(checked(place(&mut app, vec![bad.clone()], true).unwrap())[0].error.is_some());
            assert!(place(&mut app, vec![bad], false).is_err());
        }
        assert_eq!(app.control_state().document, before);
        let subset = Placement { anchor: Anchor::VectorMatches { example, options: opts, percent: Some(200) }, ..count.clone() };
        let Reply::Placed { ids, .. } = place(&mut app, vec![count,subset], false).unwrap() else { panic!() };
        let row = app.doc.as_ref().unwrap().session.measures().measured(markup_model::MarkupId::from_nm(&ids[0]).unwrap()).unwrap();
        assert_eq!(row.result.as_ref().unwrap().count, Some(5));
        let subset = app.doc.as_ref().unwrap().session.measures().measured(markup_model::MarkupId::from_nm(&ids[1]).unwrap()).unwrap();
        assert_eq!(subset.result.as_ref().unwrap().count, Some(1));
        assert!(app.doc.as_mut().unwrap().session.undo());
        assert!(app.doc.as_ref().unwrap().session.measures().is_empty());
    }

    #[test]
    fn errored_outlines_other_tools_and_shapes_off_the_page_fail_their_item() {
        let mut app = app_with_the_plan();
        let ids = shape_ids(&mut app);
        let (paving, kerb, off_page) = (&ids[0..1], &ids[2..3], &ids[3..4]);
        let repeated = area(&[ids[0].clone(), ids[0].clone()], "measure.area", false);
        assert!(place(&mut app, vec![repeated], false).unwrap_err().message.contains("twice"));
        let items = vec![
            area(paving, "measure.area", false),
            area(kerb, "measure.area", false),
            area(paving, "measure.length", false),
            area(paving, "highlight", false),
            area(off_page, "measure.area", false),
            area(&["nonsense".into()], "measure.area", false),
        ];
        let checks = checked(place(&mut app, items.clone(), true).unwrap());
        assert!(checks[0].error.is_none() && checks[0].traced.is_some());
        assert!(checks[1].error.as_deref().unwrap().contains("isn't closed"), "{:?}", checks[1].error);
        assert!(checks[1].traced.is_none());
        assert!(checks[2].error.as_deref().unwrap().contains("area measurements"));
        assert!(checks[3].error.as_deref().unwrap().contains("area measurements"));
        assert!(checks[4].error.as_deref().unwrap().contains("off the visible page"));
        assert!(checks[5].error.is_some());

        let refused = place(&mut app, items, false).unwrap_err();
        assert!(refused.message.starts_with("5 of 6 items failed; nothing was placed"), "{}", refused.message);
        assert_eq!(app.doc.as_ref().unwrap().session.measures().len(), 0);

        let preview = Request::Preview { item: area(paving, "measure.area", false) };
        assert_eq!(run(&mut app, api::Command::Markups { request: preview }).unwrap_err().code, ErrorCode::Unsupported);
    }
}
