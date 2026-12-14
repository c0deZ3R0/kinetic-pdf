//! Shared Markdown import and MCP report planner. Inserts only new sheets, never replaces existing content.
//!
//! PATH: src/app/stories/report.rs
//! CONSUMED BY: File menu, app frame and markup control dispatch.

use super::*;
use std::io::Read;

pub(in crate::app) struct Plan {
    pub sheets: Vec<usize>,
    pub warnings: Vec<String>,
    frames: Vec<MeasureMarkup>,
    size: [f32; 2],
}

impl Plan {
    pub(in crate::app) fn build(
        doc: &Doc,
        source: &str,
        after: usize,
        size: [f32; 2],
        margin: f32,
        name: &str,
        css: &str,
    ) -> Result<Self, String> {
        if !doc.session.can_edit() || !matches!(doc.measurements, MeasureRead::Ready) {
            return Err("Wait for an editable document".into());
        }
        if after > doc.arrange.sheets().len() {
            return Err("Insert after an existing sheet, or use zero for the start".into());
        }
        if source.trim().is_empty() || source.len() > 100_000 || source.contains('\0') {
            return Err("Use 1–100,000 bytes of UTF-8 Markdown".into());
        }
        if !margin.is_finite() || margin < 0. || size.iter().any(|s| !s.is_finite() || *s > 14400. || *s - 2. * margin < 24.) {
            return Err("Choose page dimensions up to 14,400 points with margins leaving at least 24 points".into());
        }
        themes::validate(name, css)?;
        let theme = Theme::compile(css)?;
        let parsed = markdown::parse(source);
        let [w, h] = size;
        let first = doc.arrange.file_pages() + doc.arrange.new_pages().len();
        let slots: Vec<_> = (0..story::MAX_FRAMES).map(|i| ((first + i) as u32, w - 2. * margin, h - 2. * margin)).collect();
        let layout = markdown::paginate(&parsed, &theme, &slots, catalogue());
        if layout.overflow {
            return Err("Report cannot fit in 256 sheets. Check margins, table widths and font size.".into());
        }
        let count = layout.frames.iter().rposition(|f| f.line_count > 0).ok_or("No drawable Markdown")? + 1;
        let [x, y, r, t] = [margin, margin, w - margin, h - margin].map(f64::from);
        let mut frames = Vec::with_capacity(count);
        for i in 0..count {
            let pts = vec![Pt::new(x, y), Pt::new(r, y), Pt::new(r, t), Pt::new(x, t)];
            let mut m = MeasureMarkup::new((first + i) as u32, MarkupKind::Text, Geometry::Polygon { pts, holes: vec![] });
            if !doc.session.layers().is_editable(&m) {
                return Err("The report layer is locked or hidden".into());
            }
            m.style.width = 0.;
            m.meta.created_ms = Some(chrono::Utc::now().timestamp_millis());
            let mut words = TextBox::markdown(if i == 0 { source } else { "" });
            words.padding = 0.;
            words.markdown_theme = Some(Box::new(markup_model::text::MarkdownTheme {
                name: name.into(),
                css: css.into(),
                document: false,
                inherited: None,
            }));
            m.extras.text = Some(words);
            frames.push(m);
        }
        if count > 1 {
            story::bind(&mut frames).map_err(String::from)?;
        }
        let missing = parsed.drawings.iter().filter(|name| !doc.session.frame_sources().any(|m| markup_model::frames::names(m).any(|n| n == name.as_str())));
        let warnings = missing.map(|name| format!("Missing drawing frame: {name}"))
            .chain(parsed.warnings.iter().map(|(r, w)| format!("Byte {}: {w}", r.start))).take(100).collect();
        Ok(Self { sheets: (after + 1..=after + count).collect(), warnings, frames, size })
    }

    pub(in crate::app) fn insert(self, doc: &mut Doc) -> Vec<String> {
        let page = self.frames[0].page as usize;
        let ids = self.frames.iter().map(|m| m.id.to_nm()).collect();
        commit(doc, self.frames);
        doc.session.pair_story_sheets(page);
        doc.arrange.insert_story_pages(self.sheets[0] - 1, self.size, self.sheets.len());
        doc.take_in_new_pages();
        ids
    }
}

pub(in crate::app) struct Import {
    generation: u64,
    source: String,
    size: [f32; 2],
    margin: f32,
    after: usize,
    library: themes::Library,
    name: String,
    preview: Option<Result<String, String>>,
}

impl App {
    pub(in crate::app) fn import_markdown(&mut self) {
        let Some(doc) = &self.doc else { return };
        let Some(path) = rfd::FileDialog::new().add_filter("Markdown", &["md", "markdown"]).pick_file() else { return };
        let mut source = String::new();
        if let Err(e) = std::fs::File::open(path).and_then(|f| f.take(100_004).read_to_string(&mut source)) {
            return self.toast(format!("Cannot read UTF-8 Markdown: {e}"));
        }
        if source.starts_with('\u{feff}') {
            source.remove(0);
        }
        if source.len() > 100_000 {
            return self.toast("Markdown exceeds 100,000 bytes".into());
        }
        let library = themes::Library::load();
        let name = library.default.clone().unwrap_or_else(|| themes::DEFAULT.into());
        self.markdown_import = Some(Import {
            generation: doc.generation,
            source,
            size: [595., 842.],
            margin: 48.,
            after: self.current_page + 1,
            library,
            name,
            preview: None,
        });
    }

    pub(in crate::app) fn show_markdown_import(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.markdown_import.take() else { return };
        let Some(doc) = self.doc.as_mut().filter(|d| d.generation == draft.generation) else { return };
        let mut open = true;
        let mut insert = false;
        egui::Window::new("Import Markdown").open(&mut open).collapsible(false).show(ctx, |ui| {
            let before = (draft.size, draft.margin, draft.after, draft.name.clone());
            ui.horizontal(|ui| {
                ui.label("Insert after sheet");
                ui.add(egui::DragValue::new(&mut draft.after).range(0..=doc.arrange.sheets().len()))
                    .on_hover_text("0 inserts before the first sheet");
                egui::ComboBox::from_id_salt("report-theme").selected_text(&draft.name).show_ui(ui, |ui| {
                    for name in draft.library.themes.keys() {
                        ui.selectable_value(&mut draft.name, name.clone(), name);
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.label("Page (pt)");
                for v in &mut draft.size {
                    ui.add(egui::DragValue::new(v).range(24.0..=14400.0));
                }
                ui.label("Margin");
                ui.add(egui::DragValue::new(&mut draft.margin).range(0.0..=7200.0));
            });
            if before != (draft.size, draft.margin, draft.after, draft.name.clone()) {
                draft.preview = None;
            }
            egui::ScrollArea::vertical().max_height(180.).show(ui, |ui| {
                ui.monospace(draft.source.chars().take(1500).collect::<String>());
            });
            if let Some(result) = &draft.preview {
                match result {
                    Ok(s) => {
                        ui.label(s);
                    }
                    Err(e) => {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                }
            }
            insert = ui
                .add_enabled(
                    matches!(draft.preview, Some(Ok(_))) && doc.session.can_edit(),
                    egui::Button::new("Insert editable pages"),
                )
                .clicked();
        });
        if !open {
            return;
        }
        if insert || draft.preview.is_none() {
            let css = draft.library.themes.get(&draft.name).map(String::as_str).unwrap_or_default();
            match Plan::build(doc, &draft.source, draft.after, draft.size, draft.margin, &draft.name, css) {
                Ok(plan) if insert => {
                    plan.insert(doc);
                    self.go_to_page(draft.after);
                    return;
                }
                Ok(plan) => draft.preview = Some(Ok(format!("{} pages · {} warnings", plan.sheets.len(), plan.warnings.len()))),
                Err(error) => draft.preview = Some(Err(error)),
            }
            ctx.request_repaint();
        }
        self.markdown_import = Some(draft);
    }
}
