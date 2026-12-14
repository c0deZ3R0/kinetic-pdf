//! Visual and CSS views of one temporary theme, inside the existing Markdown dock.
//!
//! PATH: src/app/text/markdown/editor.rs
//! CONSUMED BY: text/markdown.rs and the page preview. Only Apply edits the session.

use super::*;
use markup_model::text::MarkdownTheme;
use std::collections::BTreeMap;
use text_layout::markdown::Theme;

const ELEMENTS: [(&str, &str); 11] = [("body", "Body"), ("p", "Paragraph"), ("h1", "Heading 1"), ("h2", "Heading 2"), ("h3", "Heading 3"), ("h4", "Heading 4"), ("h5", "Heading 5"), ("h6", "Heading 6"), ("li", "List item"), ("blockquote", "Quote"), ("code", "Code")];

pub(in crate::app::text) struct Editor {
    pub(in crate::app::text) original: TextBox,
    pub(in crate::app::text) preview: TextBox,
    pub(super) name: String,
    pub(super) css: String,
    pub(super) document: bool,
    library: themes::Library,
    base: String,
    overrides: BTreeMap<(&'static str, &'static str), String>,
    compiled: Theme,
    advanced: bool,
    element: usize,
    pending: Option<f64>,
    error: Option<String>,
    pub(super) notice: Option<String>,
    replace: bool,
    make_default: bool,
}

pub(super) enum Action { Stay, Back, Apply }

impl Editor {
    pub(super) fn new(words: &TextBox) -> Self {
        let saved = words.markdown_theme.as_deref();
        let mut draft = Self {
            original: words.clone(), preview: words.clone(),
            name: saved.map_or_else(|| themes::DEFAULT.to_owned(), |t| t.name.clone()),
            css: saved.map_or_else(String::new, |t| t.css.clone()), document: false,
            library: themes::Library::load(), base: String::new(), overrides: Default::default(),
            compiled: Theme::default(), advanced: false, element: 0, pending: None, error: None, notice: None,
            replace: false, make_default: false,
        };
        draft.base = draft.css.clone();
        draft.refresh();
        draft.advanced = draft.error.is_some();
        draft
    }

    fn refresh(&mut self) {
        self.pending = None;
        match Theme::compile(&self.css) {
            Err(e) => self.error = Some(e),
            Ok(theme) => {
                self.error = None;
                if self.library.themes.get(&self.name).is_some_and(|s| *s != self.css) && !self.replace {
                    self.name = format!("{} copy", self.name);
                }
                self.compiled = theme;
                if let Some(story) = self.preview.link.as_mut().and_then(|l| l.story.as_mut()) {
                    Arc::make_mut(story).css.clone_from(&self.css);
                }
                self.preview.markdown_theme = Some(Box::new(MarkdownTheme { name: self.name.clone(), css: self.css.clone(), document: false, inherited: None }));
            }
        }
    }

    // Only override changed properties. Keep hand-written rules and comments intact.
    fn visual(&mut self, ui: &mut Ui) {
        egui::ComboBox::from_id_salt("theme-element").selected_text(ELEMENTS[self.element].1).width(ui.available_width()).show_ui(ui, |ui| {
            for (i, (_, label)) in ELEMENTS.iter().enumerate() { ui.selectable_value(&mut self.element, i, *label); }
        });
        let selector = ELEMENTS[self.element].0;
        let (mut font, mut spacing, mut after) = self.compiled.typography(selector);
        let mut changes = Vec::new();
        ui.small("Font family");
        let mut family_changed = false;
        egui::ComboBox::from_id_salt("theme-font").selected_text(&font.font).width(ui.available_width()).show_ui(ui, |ui| {
            for name in catalogue().families() {
                if ui.selectable_label(name == font.font, &name).clicked() { font.font = name; family_changed = true; }
            }
        });
        if !catalogue().has(&font.font) { ui.colored_label(DANGER, "Font unavailable. Preview uses a substitute."); }
        if family_changed {
            let family = font.font.replace('\\', "\\\\").replace('"', "\\\"");
            if !family.trim().is_empty() { changes.push(("font-family", format!("\"{family}\""))); }
        }
        ui.horizontal(|ui| {
            let mut rgb = font.colour.map(|v| (v * 255.).round() as u8);
            if ui.color_edit_button_srgb(&mut rgb).changed() {
                changes.push(("color", format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])));
            }
            if ui.add(egui::DragValue::new(&mut font.size).range(1.0..=512.).speed(0.25).suffix(" pt")).changed() {
                changes.push(("font-size", format!("{}pt", font.size)));
            }
            if ui.selectable_label(font.bold, RichText::new("B").strong()).on_hover_text("Bold").clicked() {
                changes.push(("font-weight", if font.bold { "normal" } else { "bold" }.into()));
            }
            if ui.selectable_label(font.italic, RichText::new("I").italics()).on_hover_text("Italic").clicked() {
                changes.push(("font-style", if font.italic { "normal" } else { "italic" }.into()));
            }
        });
        ui.horizontal(|ui| {
            ui.label("Line height");
            if ui.add(egui::DragValue::new(&mut spacing).speed(0.01).range(0.75..=4.)).changed() { changes.push(("line-height", format!("{spacing:.2}"))); }
        });
        ui.horizontal(|ui| {
            ui.label("Space after");
            if ui.add(egui::DragValue::new(&mut after).speed(0.25).range(0.0..=1000.).suffix(" pt")).changed() { changes.push(("margin-bottom", format!("{after}pt"))); }
        });
        if changes.is_empty() { return; }
        for (key, value) in changes { self.overrides.insert((selector, key), value); }
        self.css.clone_from(&self.base);
        for ((tag, key), value) in &self.overrides {
            self.css.push_str(&format!("\n{tag} {{ {key}: {value}; }}"));
        }
        self.notice = None;
        self.refresh();
        ui.ctx().request_repaint();
    }

    pub(super) fn show(&mut self, ui: &mut Ui, overflow: bool) -> Action {
        let mut action = Action::Stay;
        ui.horizontal(|ui| {
            if styled_button(ui, "Back", Tone::Ghost, false).on_hover_text("Discard preview and return to source").clicked() { action = Action::Back; }
            ui.strong("Theme");
        });
        let mut choice = None;
        egui::ComboBox::from_id_salt("markdown-theme").selected_text(&self.name).width(ui.available_width()).show_ui(ui, |ui| {
            for (name, css) in &self.library.themes {
                if ui.selectable_label(*name == self.name && *css == self.css, name).clicked() { choice = Some((name.clone(), css.clone())); }
            }
        });
        if let Some((name, css)) = choice {
            self.name = name;
            self.base = css.clone();
            self.css = css;
            self.overrides.clear();
            self.notice = None;
            self.replace = false;
            self.refresh();
        }
        ui.horizontal(|ui| {
            ui.add_enabled_ui(self.error.is_none() && self.pending.is_none(), |ui| { ui.selectable_value(&mut self.advanced, false, "Visual"); });
            ui.selectable_value(&mut self.advanced, true, "CSS");
        });
        if self.advanced {
            let now = ui.input(|i| i.time);
            let response = ui.add(TextEdit::multiline(&mut self.css).font(egui::TextStyle::Monospace).desired_rows(9).desired_width(f32::INFINITY)
                .hint_text("h1 { color: #12385a; }\nbody { font-size: 11pt; }"));
            if response.changed() {
                self.notice = None;
                self.pending = Some(now + 0.15);
                self.overrides.clear();
            }
            if let Some(at) = self.pending {
                if now >= at { self.base.clone_from(&self.css); self.refresh(); ui.ctx().request_repaint(); }
                else { ui.ctx().request_repaint_after(std::time::Duration::from_millis(155)); }
            }
            ui.small("body, p, h1–h6, li, blockquote, code · sizes in pt · #RRGGBB");
        } else { self.visual(ui); }
        if let Some(e) = self.error.as_ref() { ui.colored_label(DANGER, e); }
        else if overflow { ui.colored_label(DANGER, "Overflow — text exceeds the frame."); }
        ui.separator();
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.document, false, if self.original.link.is_some() { "This story" } else { "This frame" });
            ui.selectable_value(&mut self.document, true, "Document");
        });
        if self.document { ui.small("Replace styles on every Markdown frame and use for new frames."); }
        let valid = self.error.is_none() && self.pending.is_none() && !self.name.trim().is_empty();
        if ui.add_enabled(valid, egui::Button::new("Apply theme")).clicked() { action = Action::Apply; }
        ui.collapsing("Save to my themes", |ui| {
            if ui.text_edit_singleline(&mut self.name).changed() { self.replace = false; self.notice = None; }
            ui.checkbox(&mut self.make_default, "Default for new documents");
            if self.library.themes.get(&self.name).is_some_and(|old| *old != self.css) { ui.checkbox(&mut self.replace, "Replace existing theme"); }
            if ui.add_enabled(valid, egui::Button::new("Save to profile")).clicked() {
                match themes::Library::save(&self.name, &self.css, self.replace, self.make_default, false) {
                    Ok(()) => { self.library = themes::Library::load(); self.notice = Some("Saved to your profile".into()); self.replace = false; }
                    Err(e) => self.notice = Some(e),
                }
            }
        });
        if let Some(note) = &self.notice { ui.label(note); }
        action
    }
}
