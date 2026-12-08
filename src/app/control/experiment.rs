//! Resolves a markup proposal without editing, including render anchors.
//!
//! PATH: src/app/control/experiment.rs
//! CONSUMED BY: live control; commit uses normal Session history.
use super::super::tools::{ToolKey, ToolSettings};
use super::*;
use crate::experiment::{self, Anchor, Preview};

pub(super) struct Draft {
    preview: Preview,
    target: DocumentTarget,
    placement: experiment::Placement,
    settings: ToolSettings,
    shape: Option<markup_model::Markup>,
    comment: String,
    file_page: usize,
    sheet: usize,
    active_layer: markup_model::LayerId,
}

#[cfg(test)]
mod tests {
    use super::super::super::tests::app_with_a_document;
    use super::*;
    fn run(app: &mut App, request: experiment::Request) -> api::Result {
        app.execute_control(api::Request {
            command: api::Command::Experiment { request },
            target: app.control_state().document,
        })
    }
    fn preview(app: &mut App, kind: &str, anchor: Anchor) -> Preview {
        let response = run(
            app,
            experiment::Request::Preview {
                version: 1,
                page: 1,
                kind: kind.into(),
                anchor,
                saved_tool: None,
                comment: "Demo note".into(),
            },
        )
        .unwrap();
        let Some(api::Data::Preview(preview)) = response.data else {
            panic!("missing preview")
        };
        preview
    }
    fn setup() -> App {
        let (mut app, _) = app_with_a_document();
        app.doc.as_mut().unwrap().measurements = MeasureRead::Ready;
        app.tools = super::super::super::tools::Tools::default();
        app.doc.as_mut().unwrap().geometry[0] = Some(PageGeometry {
            rotation: 0,
            bounds: PdfBox {
                left: 30.0,
                bottom: 50.0,
                right: 430.0,
                top: 650.0,
            },
        });
        app
    }
    #[test]
    fn standalone_tools_commit_native_objects() {
        for (kind,n) in [("measure.area",3),("measure.angle",3),("measure.count",1),("measure.polylength",3),
            ("measure.radius",2),("measure.diameter",2),("measure.length",2),("text.box",2),("text.callout",3),("pin",1)] {
            let mut app = setup();
            let p = preview(&mut app,kind,Anchor::PageFractions { points: vec![[0.2,0.2],[0.4,0.4],[0.6,0.2]][..n].to_vec() });
            run(&mut app,experiment::Request::Commit {preview:p.id}).unwrap();
            let session = &app.doc.as_ref().unwrap().session;
            if kind == "pin" { assert_eq!(session.pins()[0].name,"Demo note"); } else {
                let m = session.measures().iter().next().unwrap().0;
                assert_eq!(ToolKey::of_markup(m).unwrap().stored(),kind);
                if let Some(t) = &m.extras.text { assert_eq!(t.text(),"Demo note"); }
            }
        }
    }

    #[test]
    fn self_crossing_area_is_rejected_at_preview() {
        let mut app = setup();
        let bow_tie = vec![[0.2, 0.2], [0.6, 0.6], [0.6, 0.2], [0.2, 0.6]];
        let error = run(&mut app, experiment::Request::Preview { version: 1, page: 1, kind: "measure.area".into(),
            anchor: Anchor::PageFractions { points: bow_tie }, saved_tool: None, comment: String::new() }).unwrap_err();
        assert!(error.message.contains("crosses"));
        assert!(app.control.draft.is_none());
    }

    #[test]
    fn preview_paints_on_the_requested_duplicate_with_its_rotation() {
        for rotation in 0..4 {
            let mut app = setup();
            let doc = app.doc.as_mut().unwrap();
            doc.arrange.click(0, false, false);
            assert!(doc.arrange.duplicate());
            doc.arrange.rotate(rotation);
            run(
                &mut app,
                experiment::Request::Preview {
                    version: 1,
                    page: 2,
                    kind: "draw.line".into(),
                    anchor: Anchor::PageFractions {
                        points: vec![[0.2, 0.3], [0.8, 0.9]],
                    },
                    saved_tool: None,
                    comment: String::new(),
                },
            )
            .unwrap();
            // Only the duplicate is visible; the original has no screen rectangle.
            app.page_rects.clear();
            app.page_rects.insert(
                1,
                Rect::from_min_size(pos2(200.0, 100.0), vec2(600.0, 400.0)),
            );
            app.viewer_rect = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0));
            let ctx = app.ctx.clone();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(app.viewer_rect),
                    ..Default::default()
                },
                |_ui| app.paint_control_preview(),
            );
            output.textures_delta.clear();
            let points = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Path(path) if path.points.len() == 2 => Some(&path.points),
                    _ => None,
                })
                .expect("preview must be visible on the duplicate");
            for (actual, expected) in points.iter().zip([pos2(320.0, 220.0), pos2(680.0, 460.0)]) {
                assert!(
                    actual.distance(expected) < 0.01,
                    "rotation {rotation}: {actual:?} != {expected:?}"
                );
            }
        }
    }
    #[test]
    fn commit_undo_redo_restores_preset_layers_and_colours_together() {
        for existing in [false, true] {
            let mut app = setup();
            if existing {
                let doc = app.doc.as_mut().unwrap();
                let mut layers = doc.session.layers().clone();
                layers.named_path("Structure/Walls");
                doc.session.load_layers(layers);
            }
            let before = app.doc.as_ref().unwrap().session.layers().clone();
            app.control_configure_tool(
                "Wall".into(),
                "Tests".into(),
                "draw.line".into(),
                Some(serde_json::json!({"defaults": {
                    "layer": "Structure/Walls", "layer_colour": [0.2, 0.4, 0.6]
                }})),
                false,
            )
            .unwrap();
            let response = run(
                &mut app,
                experiment::Request::Preview {
                    version: 1,
                    page: 1,
                    kind: "draw.line".into(),
                    anchor: Anchor::PdfPoints {
                        points: vec![[60.0, 100.0], [200.0, 300.0]],
                    },
                    saved_tool: Some(experiment::SavedTool {
                        name: "Wall".into(),
                        group: "Tests".into(),
                    }),
                    comment: String::new(),
                },
            )
            .unwrap();
            let Some(api::Data::Preview(proposal)) = response.data else {
                panic!("missing preview")
            };
            run(
                &mut app,
                experiment::Request::Commit {
                    preview: proposal.id,
                },
            )
            .unwrap();
            let doc = app.doc.as_mut().unwrap();
            let committed = doc.session.layers().clone();
            let shape = doc.session.measures().iter().next().unwrap().0;
            assert_eq!(
                committed.get(shape.layer).unwrap().colour,
                Some([0.2, 0.4, 0.6])
            );
            assert_ne!(committed, before);
            doc.session.undo();
            assert_eq!(doc.session.layers(), &before);
            assert_eq!(doc.session.measures().iter().count(), 0);
            assert!(!doc.session.is_dirty());
            doc.session.redo();
            assert_eq!(doc.session.layers(), &committed);
            assert_eq!(doc.session.measures().iter().count(), 1);
            assert!(doc.session.is_dirty());
        }
    }
    #[test]
    fn preview_freezes_saved_tool_settings_and_locked_layers_reject_commit() {
        let mut app = setup();
        let configure = |width, replace| api::Command::ConfigureTool {
            name: "Demo line".into(),
            group: "Tests".into(),
            kind: "draw.line".into(),
            settings: Some(serde_json::json!({"style":{"width":width}})),
            replace,
        };
        app.execute_control(api::Request {
            command: configure(9.0, false),
            target: None,
        })
        .unwrap();
        let response = run(
            &mut app,
            experiment::Request::Preview {
                version: 1,
                page: 1,
                kind: "draw.line".into(),
                anchor: Anchor::PdfPoints {
                    points: vec![[60.0, 100.0], [200.0, 300.0]],
                },
                saved_tool: Some(experiment::SavedTool {
                    name: "Demo line".into(),
                    group: "Tests".into(),
                }),
                comment: String::new(),
            },
        )
        .unwrap();
        let Some(api::Data::Preview(proposal)) = response.data else {
            panic!("missing preview")
        };
        app.execute_control(api::Request {
            command: configure(3.0, true),
            target: None,
        })
        .unwrap();
        run(
            &mut app,
            experiment::Request::Commit {
                preview: proposal.id,
            },
        )
        .unwrap();
        assert_eq!(
            app.doc
                .as_ref()
                .unwrap()
                .session
                .measures()
                .iter()
                .next()
                .unwrap()
                .0
                .style
                .width,
            9.0
        );
        let doc = app.doc.as_mut().unwrap();
        let mut layers = doc.session.layers().clone();
        layers.set_locked(doc.session.active_layer(), true);
        doc.session.apply(Command::SetLayers(layers));
        let proposal = preview(
            &mut app,
            "draw.rectangle",
            Anchor::PdfPoints {
                points: vec![[60.0, 100.0], [200.0, 300.0]],
            },
        );
        assert_eq!(
            run(
                &mut app,
                experiment::Request::Commit {
                    preview: proposal.id
                }
            )
            .unwrap_err()
            .code,
            ErrorCode::Unavailable
        );
        assert_eq!(
            app.doc.as_ref().unwrap().session.measures().iter().count(),
            1
        );
    }
    #[test]
    fn all_drawing_proposals_use_the_normal_model_and_undo_history() {
        for rotation in 0..4 {
            for kind in [
                "draw.rectangle",
                "draw.ellipse",
                "draw.line",
                "draw.arrow",
                "draw.pen",
            ] {
                let mut app = setup();
                app.doc.as_mut().unwrap().geometry[0]
                    .as_mut()
                    .unwrap()
                    .rotation = rotation;
                let proposal = preview(
                    &mut app,
                    kind,
                    Anchor::PageFractions {
                        points: vec![[0.2, 0.3], [0.8, 0.9]],
                    },
                );
                assert!(
                    !app.has_unsaved_work(),
                    "preview must not mutate the document"
                );
                run(
                    &mut app,
                    experiment::Request::Commit {
                        preview: proposal.id.clone(),
                    },
                )
                .unwrap();
                let doc = app.doc.as_ref().unwrap();
                assert_eq!(doc.session.measures().iter().count(), 1);
                assert_eq!(
                    doc.session.measures().iter().next().unwrap().0.meta.label,
                    "Demo note"
                );
                assert!(doc.session.is_dirty());
                assert_eq!(
                    run(
                        &mut app,
                        experiment::Request::Commit {
                            preview: proposal.id
                        }
                    )
                    .unwrap_err()
                    .code,
                    ErrorCode::NotFound
                );
                app.execute_control(api::Request {
                    command: api::Command::Invoke {
                        action: api::Action::Undo,
                    },
                    target: app.control_state().document,
                })
                .unwrap();
                assert_eq!(
                    app.doc.as_ref().unwrap().session.measures().iter().count(),
                    0
                );
                assert!(!app.has_unsaved_work());
            }
        }
    }
    #[test]
    fn proposals_require_a_current_target_and_can_be_discarded() {
        let mut app = setup();
        let proposal = preview(
            &mut app,
            "draw.rectangle",
            Anchor::PdfPoints {
                points: vec![[60.0, 100.0], [200.0, 300.0]],
            },
        );
        app.doc
            .as_mut()
            .unwrap()
            .session
            .apply(Command::SetPageLabels(vec![
                Some("Changed".into()),
                None,
                None,
            ]));
        assert_eq!(
            run(
                &mut app,
                experiment::Request::Commit {
                    preview: proposal.id
                }
            )
            .unwrap_err()
            .code,
            ErrorCode::StaleDocument
        );
        assert_eq!(
            app.doc.as_ref().unwrap().session.measures().iter().count(),
            0
        );
        run(&mut app, experiment::Request::Discard).unwrap();
        assert!(app.control.draft.is_none());
    }
    #[test]
    fn text_anchors_highlight_selectable_glyphs_and_invalid_geometry_never_edits() {
        let mut app = setup();
        let chars = "wall"
            .chars()
            .enumerate()
            .map(|(i, ch)| TextChar {
                ch,
                bounds: Some(PdfBox {
                    left: 60.0 + i as f32 * 12.0,
                    bottom: 100.0,
                    right: 70.0 + i as f32 * 12.0,
                    top: 120.0,
                }),
                ink_bounds: None,
            })
            .collect();
        app.doc.as_mut().unwrap().text.insert(0, chars);
        let proposal = preview(
            &mut app,
            "highlight",
            Anchor::Text {
                quote: "wall".into(),
                occurrence: 1,
            },
        );
        assert!(!proposal.quads.is_empty());
        run(
            &mut app,
            experiment::Request::Commit {
                preview: proposal.id,
            },
        )
        .unwrap();
        assert_eq!(app.doc.as_ref().unwrap().session.highlights().len(), 1);
        let invalid = run(
            &mut app,
            experiment::Request::Preview {
                version: 1,
                page: 1,
                kind: "draw.rectangle".into(),
                anchor: Anchor::PdfPoints {
                    points: vec![[60.0, 100.0], [60.0, 300.0]],
                },
                saved_tool: None,
                comment: String::new(),
            },
        );
        assert_eq!(invalid.unwrap_err().code, ErrorCode::InvalidParameters);
        assert_eq!(
            app.doc.as_ref().unwrap().session.measures().iter().count(),
            0
        );
    }
}

impl App {
    pub(super) fn control_experiment(
        &mut self,
        request: experiment::Request,
    ) -> std::result::Result<Option<api::Data>, Error> {
        match request {
            experiment::Request::Discard => {
                self.control.draft = None;
                Ok(None)
            }
            experiment::Request::Preview {
                version,
                page,
                kind,
                anchor,
                saved_tool,
                comment,
            } => {
                if version != 1 || comment.len() > 100000 {
                    return Err(invalid("Unsupported experiment version or note length"));
                }
                self.control_measurements()?;
                let saved = saved_tool.as_ref().map(|tool| {
                    (0..self.tools.saved_count()).filter_map(|i| self.tools.saved_tool(i))
                        .find(|t| t.name == tool.name && t.group == tool.group)
                        .ok_or_else(|| Error::new(ErrorCode::NotFound, "Saved preset not found; check its group and name"))
                }).transpose()?;
                let kind = match saved.as_ref() {
                    Some(t) if kind.is_empty() => t.key.clone(),
                    Some(t) if t.key != kind => return Err(invalid("Saved tool kind does not match the proposal")),
                    _ => kind,
                };
                let key = ToolKey::from_stored(&kind).ok_or_else(|| invalid("Unknown markup kind"))?;
                if !key.supports_placement() {
                    return Err(Error::new(
                        ErrorCode::Unsupported,
                        "This tool does not create a standalone markup",
                    ));
                }
                let sheet = self.control_page(page)?;
                let anchor = match anchor {
                    Anchor::RenderPixels { render_id, points } => Anchor::PdfPoints {
                        points: self.points_from_render(sheet, &render_id, points)?,
                    },
                    anchor => anchor,
                };
                let doc = self.doc.as_ref().unwrap();
                let geometry = doc
                    .sheet_geometry(sheet)
                    .ok_or_else(|| Error::new(ErrorCode::Busy, "Page geometry has not loaded"))?;
                let file_page = doc.sheet_page(sheet).unwrap();
                let text = doc.selectable_text(file_page);
                let mut placement = experiment::resolve(&anchor, geometry, text.as_deref())?;
                let settings = saved.map_or_else(|| self.tools.settings(key), |t| t.settings.clone());
                let mut shape = None;
                if key == ToolKey::Highlight {
                    if placement.quads.is_empty() {
                        if placement.points.len() != 2 {
                            return Err(invalid("Geometric highlights require two box corners"));
                        }
                        let [a, b] = [placement.points[0], placement.points[1]];
                        let rect = checked_rect(api::PdfRect {
                            left: a[0].min(b[0]),
                            bottom: a[1].min(b[1]),
                            right: a[0].max(b[0]),
                            top: a[1].max(b[1]),
                        })?;
                        placement.quads.push(rect);
                    }
                } else {
                    if matches!(anchor, Anchor::Text { .. }) {
                        return Err(Error::new(
                            ErrorCode::Unsupported,
                            "Text anchors currently propose highlights only",
                        ));
                    }
                    let points = &placement.points;
                    if let ToolKey::Measure(tool) = key {
                        use super::super::measure::{finished_at, geometry_of, least_points};
                        let kind = tool.kind().ok_or_else(|| invalid("Not a measurement placement tool"))?;
                        if points.len() < least_points(kind) || finished_at(kind).is_some_and(|n| points.len() != n) || points.windows(2).any(|p| p[0] == p[1]) {
                            return Err(invalid("Wrong number of vertices or repeated adjacent measurement points"));
                        }
                        let geom = geometry_of(kind, &points.iter().map(|p| (p[0],p[1])).collect::<Vec<_>>());
                        if let markup_model::Geometry::Polygon {pts,..} = &geom {
                            // Same rule Kinetic uses before trusting an area; reject before commit, not after.
                            if !markup_model::geom::is_simple(pts) { return Err(invalid("Area outline crosses, touches or doubles back on itself; remove the stray vertices and preview again")); }
                        }
                        shape = Some(markup_model::Markup::new(file_page as u32, kind, geom));
                    } else if let ToolKey::Text { arrow } = key {
                        if points.len() != if arrow {3} else {2} || comment.trim().is_empty() { return Err(invalid("Text needs a comment as its body, two opposite box corners and, for a callout, an arrow tip")); }
                        let (x,y) = geometry.to_view(points[0][0],points[0][1]);
                        let (u,v) = geometry.to_view(points[1][0],points[1][1]);
                        if x == u || y == v { return Err(invalid("Text box has no extent")); }
                        let pts = [(x.min(u),y.max(v)),(x.max(u),y.max(v)),(x.max(u),y.min(v)),(x.min(u),y.min(v))].map(|(a,b)| { let (a,b) = geometry.from_view(a,b); markup_model::Pt::new(a.into(),b.into()) }).to_vec();
                        let mut m = markup_model::Markup::new(file_page as u32,markup_model::MarkupKind::Text,markup_model::Geometry::Polygon { pts, holes:vec![] });
                        let mut text = markup_model::TextBox::plain(&comment,&settings.text.format,settings.text.align);
                        text.callout = points.get(2).map(|p| markup_model::Pt::new(p[0].into(),p[1].into()));
                        m.extras.text = Some(text);
                        shape = Some(m);
                    } else if key == ToolKey::Pin {
                        if points.len() != 1 { return Err(invalid("A pin needs one point")); }
                    } else {
                    if placement.points.len() < 2
                        || (!matches!(key, ToolKey::Draw(MarkupKind::Pen))
                            && placement.points.len() != 2)
                    {
                        return Err(invalid(
                            "Drawing needs two corners/endpoints, or a pen path",
                        ));
                    }
                    let points = &placement.points;
                    if points
                        .windows(2)
                        .all(|p| (p[1][0] - p[0][0]).hypot(p[1][1] - p[0][1]) < 0.01)
                    {
                        return Err(invalid("Drawing has no extent"));
                    }
                    if matches!(
                        key,
                        ToolKey::Draw(MarkupKind::Rectangle | MarkupKind::Ellipse)
                    ) && ((points[0][0] - points[1][0]).abs() < 0.01
                        || (points[0][1] - points[1][1]).abs() < 0.01)
                    {
                        return Err(invalid("Box needs positive width and height"));
                    }
                    let ToolKey::Draw(draw) = key else { return Err(invalid("Unsupported tool")); };
                    let (kind,geom) = super::super::markups::shape_of_points(draw,points).ok_or_else(|| invalid("Shape could not be constructed"))?;
                    shape = Some(markup_model::Markup::new(file_page as u32,kind,geom));
                    }
                }
                let id = format!("{}-{}", self.control.instance, self.control.next_preview);
                self.control.next_preview += 1;
                let preview = Preview {
                    id,
                    page,
                    kind,
                    points: placement.points.clone(),
                    quads: placement
                        .quads
                        .iter()
                        .map(|b| api::PdfRect {
                            left: b.left,
                            bottom: b.bottom,
                            right: b.right,
                            top: b.top,
                        })
                        .collect(),
                    settings: serde_json::to_value(&settings)
                        .map_err(|e| invalid(e.to_string()))?,
                };
                let active_layer = doc.session.active_layer();
                self.control.draft = Some(Draft {
                    target: self.control_state().document.unwrap(),
                    preview: preview.clone(),
                    placement,
                    shape,
                    settings,
                    comment,
                    file_page,
                    sheet,
                    active_layer,
                });
                Ok(Some(api::Data::Preview(preview)))
            }
            experiment::Request::Commit { preview } => {
                self.control_measurements()?;
                let draft = self
                    .control
                    .draft
                    .as_ref()
                    .ok_or_else(|| Error::new(ErrorCode::NotFound, "No current preview"))?;
                if draft.preview.id != preview {
                    return Err(Error::new(
                        ErrorCode::NotFound,
                        "Preview was replaced; inspect the new preview",
                    ));
                }
                if self.control_state().document.as_ref() != Some(&draft.target) {
                    return Err(Error::new(
                        ErrorCode::StaleDocument,
                        "Document changed after preview; preview again",
                    ));
                }
                let layer = self.doc.as_ref().unwrap().session.active_layer();
                let layers = self.doc.as_ref().unwrap().session.layers();
                if layer != draft.active_layer {
                    return Err(Error::new(
                        ErrorCode::StaleDocument,
                        "Active layer changed after preview; preview again",
                    ));
                }
                if layers.is_locked(layer) || !layers.is_visible(layer) {
                    return Err(Error::new(
                        ErrorCode::Unavailable,
                        "Select a visible unlocked layer before committing",
                    ));
                }
                let draft = self.control.draft.take().unwrap();
                let doc = self.doc.as_mut().unwrap();
                if draft.preview.kind == "highlight" {
                    let ids = doc.session.apply(Command::AddHighlights(vec![Highlight {
                        key: None,
                        page: draft.file_page,
                        quads: draft.placement.quads,
                        color: draft.settings.style.stroke,
                        comment: draft.comment,
                        author: self.author.clone(),
                        snippet: String::new(),
                    }]));
                    Ok(Some(api::Data::Identifiers(
                        ids.into_iter().map(|id| id.to_string()).collect(),
                    )))
                } else {
                    let mut layers = doc.session.layers().clone();
                    let layer = crate::layering::target_for_new(
                        &mut layers,
                        doc.session.active_layer(),
                        &draft.settings.defaults.layer,
                        draft.settings.defaults.layer_colour,
                    );
                    if layers.is_locked(layer) || !layers.is_visible(layer) {
                        return Err(Error::new(
                            ErrorCode::Unavailable,
                            "Tool's layer is locked or hidden",
                        ));
                    }
                    if draft.preview.kind == "pin" {
                        let mut pins = doc.session.pins().to_vec();
                        let mut name = draft.comment;
                        if name.is_empty() { name = draft.settings.defaults.name.clone(); }
                        if name.is_empty() { let n = (1..).find(|n| !pins.iter().any(|p| p.name == format!("Pin {n}"))).unwrap(); name = format!("Pin {n}"); }
                        let mut pin = crate::pins::Pin::new(draft.file_page,draft.placement.points[0],name,draft.settings.style.stroke);
                        pin.layer = layer;
                        let id = pin.id.clone();
                        pins.push(pin);
                        doc.session.apply(Command::Batch(vec![Command::SetLayers(layers),Command::SetPins(pins)]));
                        return Ok(Some(api::Data::Identifiers(vec![id])));
                    }
                    let mut shape = draft.shape.ok_or_else(|| invalid("Missing proposed shape"))?;
                    draft.settings.apply(&mut shape);
                    if !draft.comment.is_empty() && shape.kind != markup_model::MarkupKind::Text { shape.meta.label = draft.comment; }
                    shape.meta.author = self.author.clone();
                    shape.meta.created_ms = Some(chrono::Utc::now().timestamp_millis());
                    shape.meta.modified_ms = shape.meta.created_ms;
                    shape.layer = layer;
                    let id = shape.id.to_nm();
                    doc.session.apply(Command::Batch(vec![
                        Command::SetLayers(layers),
                        Command::AddMeasure(Box::new(shape)),
                    ]));
                    Ok(Some(api::Data::Identifiers(vec![id])))
                }
            }
        }
    }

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
        let sheet = draft.sheet;
        let (Some(rect), Some(g)) = (self.page_rects.get(&sheet), doc.sheet_geometry(sheet)) else {
            return;
        };
        let painter = self
            .ctx
            .layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("markup-proposal"),
            ))
            .with_clip_rect(self.viewer_rect);
        let at = |[x, y]: [f32; 2]| {
            let (x, y) = g.to_view(x, y);
            rect.min + rect.size() * vec2(x, y)
        };
        let stroke = egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 190, 50));
        for quad in &draft.placement.quads {
            painter.rect_stroke(
                Rect::from_two_pos(at([quad.left, quad.bottom]), at([quad.right, quad.top])),
                0.0,
                stroke,
                egui::StrokeKind::Middle,
            );
        }
        let points: Vec<_> = draft.placement.points.iter().copied().map(at).collect();
        if points.len() == 2
            && matches!(
                draft.preview.kind.as_str(),
                "draw.rectangle" | "draw.ellipse"
            )
        {
            painter.rect_stroke(
                Rect::from_two_pos(points[0], points[1]),
                0.0,
                stroke,
                egui::StrokeKind::Middle,
            );
        } else if draft.preview.kind == "measure.area" { painter.add(egui::Shape::closed_line(points, stroke));
        } else if matches!(draft.preview.kind.as_str(), "pin" | "measure.count") { for p in points { painter.circle_stroke(p,4.,stroke); }
        } else if draft.preview.kind.starts_with("text.") { let rect = Rect::from_two_pos(points[0],points[1]); painter.rect_stroke(rect,0.,stroke,egui::StrokeKind::Middle); if let Some(tip) = points.get(2) { painter.line_segment([rect.clamp(*tip),*tip],stroke); }
        } else if points.len() >= 2 {
            painter.add(egui::Shape::line(points, stroke));
        }
    }
}
