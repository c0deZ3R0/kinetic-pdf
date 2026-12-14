//! Dock pane bodies and settings for held tools, selections and saved tools.
//!
//! Shape previews share page gradient rendering; counts share symbol/interior controls and bounded SVG import.
//!
//! PATH: src/app/tool_panel.rs
//! CONSUMED BY: dock view, toolbar and palette. The signature pane is usable
//! without a PDF and on read-only documents; ordinary pane bodies remain gated.

mod gradient;
use std::io::Read;
use std::path::Path;

use markup_model::count::{CountFillRole, CountMarker, CountSymbol, MAX_SIZE_PT, MAX_SVG_BYTES, MIN_SIZE_PT};
use markup_model::markup::{FillPattern, LabelFont, Style, WidthUnit};
use markup_model::RunFormat;
use markup_model::units::{format_length, LengthUnit, Precision};

use super::tools::{Mixed, TextSettings, ToolKey, ToolSettings, Tools, SAVABLE_MEASURE_TOOLS, TEXT_TOOLS};
use super::*;

pub(super) use super::dock::Tab;

/// What the panel is editing. Each is a `ToolSettings`: the one the next
/// markup will be drawn with, or the one a markup already down has.
#[derive(Clone, Copy)]
enum Subject {
    Tool(ToolKey),
    Measurement { id: MarkupId, key: ToolKey },
    /// A drawn markup picked out on the page: a pen stroke, a box, an
    /// ellipse, a line or an arrow. It carries fewer settings than a
    /// measurement -- nothing about it is measured -- but the same form sets
    /// them.
    Drawing { uid: u64, key: ToolKey },
    /// Several things picked out together, all drawn with the one tool: the
    /// form is that tool's, and a change goes to every one of them. Which
    /// they are is `App::picked_rows`.
    Many(ToolKey),
}

impl Subject {
    fn key(self) -> ToolKey {
        match self {
            Subject::Tool(key) | Subject::Measurement { key, .. } | Subject::Drawing { key, .. } | Subject::Many(key) => key,
        }
    }

    /// Whether what it draws is measured. Only a measurement writes a
    /// quantity on the page, or is priced by a depth or a slope.
    fn measures(self) -> bool {
        self.key().measures()
    }
}

impl App {
    /// The tool in hand, if it is one with settings.
    pub(super) fn held_tool(&self) -> Option<ToolKey> {
        if self.pins.placing { return Some(ToolKey::Pin); }
        if let Some(arrow) = self.text_tool {
            return Some(ToolKey::Text { arrow });
        }
        match (self.measure_tool, self.tool) {
            // Scale actions and Split have no markup appearance to set.
            (Some(MeasureTool::Calibrate | MeasureTool::CalibrateVertical | MeasureTool::Verify | MeasureTool::Split), _) => None,
            (Some(tool), _) => Some(ToolKey::Measure(tool)),
            (None, Some(kind)) => Some(ToolKey::Draw(kind)),
            (None, None) if self.highlighting() => Some(ToolKey::Highlight),
            (None, None) => None,
        }
    }

    /// What the panel is about: whatever is picked out on the page -- a
    /// measurement, or something drawn -- and failing that the tool in hand.
    /// What is picked out wins, since picking it out is asking about that one
    /// rather than about the next one drawn.
    fn subject(&self) -> Option<Subject> {
        // Several picked out are one subject only if one tool draws them all:
        // a form for areas can't set a length. Otherwise there is no form,
        // and the panel says what is picked out instead.
        let several = self.picked_rows();
        if several.len() > 1 {
            let key = self.row_key(several[0])?;
            return several.iter().all(|&id| self.row_key(id) == Some(key)).then_some(Subject::Many(key));
        }
        let picked = self.active_measure.and_then(|id| {
            let markup = self.doc.as_ref()?.session.measures().get(id)?;
            Some(Subject::Measurement { id, key: ToolKey::of_markup(markup)? })
        });
        let drawn = || {
            let uid = self.active?;
            let entry = self.doc.as_ref()?.session.markup(uid)?;
            Some(Subject::Drawing { uid, key: ToolKey::Draw(entry.markup.kind) })
        };
        picked.or_else(drawn).or_else(|| self.held_tool().map(Subject::Tool))
    }

    /// The tool a row of the table was drawn with. A note has none.
    fn row_key(&self, id: RowId) -> Option<ToolKey> {
        let session = &self.doc.as_ref()?.session;
        match id {
            RowId::Measure(id) => ToolKey::of_markup(session.measures().get(id)?),
            RowId::Drawing(uid) => Some(ToolKey::Draw(session.markup(uid)?.markup.kind)),
            RowId::Note(_) => None,
        }
    }

    /// What a row of the table is set to, for the form. A note has no form.
    fn row_settings(&self, id: RowId) -> Option<ToolSettings> {
        let session = &self.doc.as_ref()?.session;
        match id {
            RowId::Measure(id) => Some(ToolSettings::of_markup(session.measures().get(id)?)),
            RowId::Drawing(uid) => Some(ToolSettings::of_drawing(&session.markup(uid)?.markup)),
            RowId::Note(_) => None,
        }
    }

    /// What a row is, in a word, for saying what is picked out.
    fn row_label(&self, id: RowId) -> &'static str {
        let Some(session) = self.doc.as_ref().map(|d| &d.session) else { return "" };
        match id {
            RowId::Measure(id) => session.measures().get(id).map_or("", |m| m.kind.label()),
            RowId::Drawing(uid) => session.markup(uid).map_or("", |e| e.markup.kind.label()),
            RowId::Note(_) => "Note",
        }
    }

    /// Several things of different kinds picked out: how many of each, since
    /// there is no one form to set them all with.
    fn assorted_body(&self, ui: &mut Ui, picked: &[RowId]) {
        let mut kinds: Vec<(&str, usize)> = Vec::new();
        for &id in picked {
            let label = self.row_label(id);
            match kinds.iter_mut().find(|(kind, _)| *kind == label) {
                Some((_, count)) => *count += 1,
                None => kinds.push((label, 1)),
            }
        }
        section(ui, &format!("{} picked out", picked.len()));
        for (kind, count) in kinds {
            ui.label(RichText::new(format!("{count} {}", plural(kind, count))).size(12.5).color(TEXT));
        }
        empty_note(ui, "Pick out things of one kind to change them together.");
    }

    /// Fill one clipped dock pane. Gate only its body, not the rail or the
    /// neighboring pane: identity management does not require an editable PDF.
    pub(super) fn dock_pane_body(&mut self, ui: &mut Ui, tab: Tab) {
        if tab != Tab::Signatures && !self.doc.as_ref().is_some_and(|d| d.session.can_edit()) {
            ui.disable();
        }
        egui::ScrollArea::vertical().id_salt("tool-settings-body").auto_shrink(false).show(ui, |ui| {
            Frame::NONE.inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                match tab {
                    Tab::Find => self.find_body(ui),
                    Tab::Scale => self.scale_side(ui),
                    Tab::Layers => self.layers_body(ui),
                    Tab::Pins => self.pins_body(ui),
                    Tab::Signatures => self.signatures_body(ui),
                    Tab::Markdown => self.markdown_panel(ui),
                    Tab::Tools => self.saved_tools_body(ui),
                    Tab::Details => {
                        ui.spacing_mut().interact_size.y = 28.0;
                        ui.spacing_mut().button_padding = vec2(8.0, 5.0);
                        ui.style_mut().visuals.widgets.inactive.bg_fill = SURFACE;
                        match self.subject() {
                            Some(subject) => self.tool_body(ui, subject),
                            None if self.picked_rows().len() > 1 => self.assorted_body(ui, &self.picked_rows()),
                            None => empty_note(ui, "Pick something out on the page, or take up a tool, to see what it is set to."),
                        }
                    }
                }
            });
        });
    }

    pub(super) fn tool_title(&self, key: ToolKey) -> String {
        match key {
            ToolKey::Pin => "Pin".to_owned(),
            ToolKey::Measure(tool) => tool.label().to_owned(),
            ToolKey::Draw(kind) => kind.label().to_owned(),
            ToolKey::Highlight => "Highlight".to_owned(),
            ToolKey::Text { arrow: false } => "Text box".to_owned(),
            ToolKey::Text { arrow: true } => "Text box with arrow".to_owned(),
        }
    }

    fn tool_body(&mut self, ui: &mut Ui, subject: Subject) {
        // Rich-text formatting controls cannot style Markdown source.
        if self.markdown_tool && matches!(subject, Subject::Tool(ToolKey::Text { .. })) {
            details_section(ui, "Markdown");
            empty_note(ui, "Drag a frame on the page to start writing Markdown. Resize the frame to reflow the text.");
            return;
        }
        if let Subject::Measurement { id, .. } = subject {
            if self.doc.as_ref().and_then(|d| d.session.measures().get(id)).is_some_and(|m| m.extras.text.as_ref().is_some_and(|t| t.markdown)) {
                details_section(ui, "Markdown");
                if !self.text_editing.as_ref().is_some_and(|e| e.id == id) && styled_button(ui, "Edit source", Tone::Secondary, false).clicked() {
                    self.edit_text(id);
                }
                empty_note(ui, "Double-click the frame to edit its source. Drag a corner to reflow the text.");
                return;
            }
        }
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
            icons::paint(ui.painter(), rect.shrink(6.0), self.key_icon(subject.key()), ACCENT_TEXT);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new(self.tool_title(subject.key())).size(15.0).strong().color(TEXT));
                let context = match subject {
                    Subject::Tool(_) => "Tool defaults",
                    Subject::Many(_) => "Multiple selected",
                    _ => "Selected markup",
                };
                ui.label(RichText::new(context).size(11.5).color(MUTED));
            });
        });
        ui.add_space(4.0);
        if subject.key() == ToolKey::Pin {
            let mut settings = self.tools.settings(ToolKey::Pin);
            let before = settings.clone();
            details_section(ui, "Pin");
            colour_row(ui, "Colour", &mut settings.style.stroke, false);
            field(ui, "Name", &mut settings.defaults.name, "Pin name", false);
            if settings != before { self.tools.set(ToolKey::Pin, settings); }
            empty_note(ui, "Click a page to place a pin. In the Pins panel, double-click a name to rename it or right-click to change its layer.");
            return;
        }
        let layer_paths = self.layer_paths();
        let key = subject.key();
        if key == ToolKey::Highlight {
            let before = self.tools.settings(key);
            let mut settings = before.clone();
            details_section(ui, "Highlight");
            colour_row(ui, "Colour", &mut settings.style.stroke, false);
            ui.add_space(6.0);
            details_section(ui, "Default note");
            field(ui, "Default note", &mut settings.defaults.description, "Optional note", false);
            if self.tools.is_changed(key) && styled_button(ui, "Back to defaults", Tone::Ghost, false).clicked() {
                self.tools.reset(key);
            } else if settings != before {
                self.tools.set(key, settings);
            }
            return;
        }
        // Edited as a copy and handed back when it differs, so every change
        // goes through one place whichever setting moved, and whether it is a
        // tool being set up or a measurement being changed.
        let mut mixed = Mixed::default();
        let mut selected_count_fill = CountFillMode::None;
        let before = match subject {
            Subject::Tool(key) => self.tools.settings(key),
            Subject::Measurement { id, .. } => match self.doc.as_ref().and_then(|d| d.session.measures().get(id)) {
                Some(markup) => ToolSettings::of_markup(markup),
                None => return,
            },
            Subject::Drawing { uid, .. } => match self.doc.as_ref().and_then(|d| d.session.markup(uid)) {
                Some(entry) => ToolSettings::of_drawing(&entry.markup),
                None => return,
            },
            // Several at once: the form shows the first of them, and marks
            // the settings they don't share as mixed.
            Subject::Many(_) => {
                // Each as the form will show it, so looking at them is no
                // change to any: see `as_shown`.
                let each: Vec<ToolSettings> = self.picked_rows().into_iter().filter_map(|id| self.row_settings(id)).map(as_shown).collect();
                let Some(first) = each.first() else { return };
                mixed = Mixed::of(&each);
                if key == ToolKey::Measure(MeasureTool::Count) {
                    selected_count_fill = each.iter().map(|s| count_fill_mode(&s.style)).max().unwrap_or_default();
                }
                // A box can't be typed in with two things in it: one that
                // differs starts empty, and is left alone unless something is
                // typed there.
                let mut shown = first.clone();
                let d = &mut shown.defaults;
                for (text, differs) in [(&mut d.name, mixed.name), (&mut d.description, mixed.description), (&mut d.item_code, mixed.item_code), (&mut d.layer, mixed.layer)] {
                    if differs {
                        text.clear();
                    }
                }
                if mixed.depth_m {
                    shown.depth_m = None;
                }
                let count = each.len();
                details_section(ui, &format!("{count} {} picked out", plural(&self.tool_title(key), count)));
                ui.label(RichText::new("A change here goes to all of them. What they don't share shows as mixed.").size(11.5).color(SUBTLE));
                ui.add_space(4.0);
                shown
            }
        };
        let mut s = before.clone();

        field(ui, "Name", &mut s.defaults.name, "What it's called", mixed.name);
        field(ui, "Description", &mut s.defaults.description, "What it's priced as", mixed.description);
        ui.add_space(6.0);

        // The filled track makes each slider's value easy to scan.
        ui.style_mut().visuals.slider_trailing_fill = true;

        let count = key == ToolKey::Measure(MeasureTool::Count);
        let count_edits = if count { count_rows(ui, &mut s.style, mixed.count_marker) } else { CountEdits::default() };
        // A text box is its words first, then the box round them.
        let dash_chosen;
        let mut fill_chosen = false;
        if let ToolKey::Text { arrow } = key {
            let callout = match subject {
                Subject::Measurement { id, .. } => self.doc.as_ref().and_then(|d| d.session.measures().get(id)).and_then(|m| m.extras.text.as_ref()).is_some_and(|t| t.callout.is_some()),
                _ => arrow,
            };
            // Being typed into, the text's settings are what's picked out in
            // it, and change only that; otherwise they're the whole box's,
            // marked where its parts differ.
            let own = s.text.format.clone();
            let picked_out = match subject {
                Subject::Measurement { id, .. } => self.editing_formats(id),
                _ => None,
            };
            let whole = match subject {
                Subject::Measurement { id, .. } => self.doc.as_ref().and_then(|d| d.session.measures().get(id)).and_then(|m| m.extras.text.as_ref()).map(|t| t.formats_in(0..t.char_len())),
                _ => None,
            };
            let formats = picked_out.clone().or(whole).unwrap_or_default();
            let mixed = TextMixed::of(&formats);
            if let Some(first) = formats.first() {
                s.text.format = first.clone();
            }
            // Bold on some of it and not the rest shows as off, so a click
            // turning it on is a change to carry.
            let f = &mut s.text.format;
            f.bold &= !mixed.bold;
            f.italic &= !mixed.italic;
            f.underline &= !mixed.underline;
            if mixed.font {
                f.font.clear();
            }
            let shown = s.text.format.clone();
            dash_chosen = text_rows(ui, &mut s, callout, &mixed);
            // A box already down takes the change itself, so it goes only
            // where the format changed; a tool's is simply set.
            if let Subject::Measurement { id, .. } = subject {
                if s.text.format != shown {
                    let after = s.text.format.clone();
                    let change = move |f: &mut RunFormat| f.carry(&shown, &after);
                    if picked_out.is_some() { self.restyle_editing(change) } else { self.restyle_box(id, change) }
                }
                s.text.format = own;
            }
            // One already down gains or loses its arrow here.
            if let Subject::Measurement { id, .. } = subject {
                let mut on = callout;
                ui.add_space(6.0);
                section_toggle(ui, "Arrow", &mut on, false);
                if on != callout {
                    self.set_callout(id, on);
                }
                if on {
                    ui.label(RichText::new("Drag the arrow's tip to point it.").size(11.5).color(SUBTLE));
                }
            }
        } else {
            // Three layers, in the order they are painted: the inside, whatever is
            // ruled over it, and the line round it.
            details_section(ui, "Line");
            colour_row(ui, "Colour", &mut s.style.stroke, mixed.stroke);
            let explicit_count = count && (s.style.count_marker.is_some() || mixed.count_marker);
            stroke_width_row(ui, &mut s.style, explicit_count, mixed.width);
            opacity_row(ui, "Opacity", &mut s.style.opacity, mixed.opacity);
            dash_chosen = !explicit_count && line_type_row(ui, &mut s.style.dash, mixed.dash);

            if count {
                let own_fill = count_fill_mode(&s.style);
                let mode = if count_edits.symbol.is_some() { own_fill } else { own_fill.max(selected_count_fill) };
                fill_chosen = count_fill_rows(ui, &mut s.style, mode, &mixed);
                if !matches!(subject, Subject::Many(_)) && s.style != before.style {
                    if let Err(error) = validate_count_style(&s.style) {
                        self.toast(error);
                        return;
                    }
                }
            } else if key.fills() {
                details_section(ui, "Fill");
                fill_chosen = fill_rows(ui, &mut s, &mixed);
                if !matches!(subject, Subject::Drawing { .. }) { gradient::rows(ui, &mut s.style, mixed.gradient); }
            }
        }

        // The quantity written on the drawing. It is set straight on the page
        // rather than in a card of its own, so what is on screen is what the
        // file gets. Only a measurement writes one: a pen stroke or a box has
        // no number to put beside it.
        if subject.measures() {
            ui.add_space(6.0);
            details_section(ui, "Quantity label");
            row(ui, "Face", |ui| {
                egui::ComboBox::from_id_salt("quantity-label-face")
                    .selected_text(if mixed.label_font { "Mixed" } else { s.style.label_font.label() })
                    .width(ui.available_width()).show_ui(ui, |ui| {
                    for face in LabelFont::ALL {
                        if ui.selectable_label(!mixed.label_font && s.style.label_font == face, face.label()).clicked() {
                            s.style.label_font = face;
                        }
                    }
                });
            });
            inherited_colour_row(ui, "Colour", &mut s.style.label_colour, s.style.stroke, mixed.label_colour);
            // In points on the page, as the file writes it, so it scales with the
            // drawing the way printed text does.
            slider_row(ui, "Size", &mut s.style.label_size, 4.0..=48.0, "pt", mixed.label_size);
        }

        if key.takes_depth() {
            ui.add_space(4.0);
            details_section(ui, "How it measures");
        }
        if key.takes_depth() {
            // An area with a depth is priced by volume, so setting it here
            // saves typing it into every row of the table.
            let scale = self.page_scale(self.current_page);
            let unit = scale.map_or(self.units.display().length, |scale| scale.display.length);
            let precision = if unit.is_metric() { Precision::Decimals(3) } else { scale.map_or(self.units.precision(), |scale| scale.precision) };
            let mut text = s.depth_m.map_or(String::new(), |m| format_length(m, unit, precision));
            let hint = if mixed.depth_m { MIXED } else if unit.is_metric() { "e.g. 200 mm" } else { "e.g. 8 in" };
            if labelled(ui, "Depth", &mut text, hint).changed() {
                s.depth_m = markup_model::units::parse_length(text.trim(), Some(unit)).ok().filter(|m| *m > 0.0);
            }
            ui.label(RichText::new("An area with a depth is measured as a volume.").size(11.5).color(SUBTLE));
        }
        if matches!(subject, Subject::Tool(_)) {
            ui.add_space(6.0);
            ui.separator();
            layer_choice(ui, &mut s.defaults.layer, &mut s.defaults.layer_colour, &layer_paths, false);
        }
        if matches!(subject, Subject::Measurement { .. } | Subject::Many(_)) {
            let ids: Vec<MarkupId> = match subject {
                Subject::Measurement { id, .. } => vec![id],
                _ => self.picked_rows().into_iter().filter_map(|row| match row { RowId::Measure(id) => Some(id), _ => None }).collect(),
            };
            let mut chosen = None;
            if let Some(doc) = &self.doc {
                if !ids.is_empty() {
                    let stack = doc.session.layers();
                    let current = ids.first().and_then(|id| doc.session.measures().get(*id)).map(|m| m.layer);
                    let mixed = ids.iter().any(|id| doc.session.measures().get(*id).map(|m| m.layer) != current);
                    let label = if mixed { "Mixed".to_owned() } else { current.map_or_else(|| "Select layer".to_owned(), |id| stack.path(id)) };
                    ui.add_space(6.0);
                    ui.separator();
                    row(ui, "Layer", |ui| {
                        egui::ComboBox::from_id_salt("details-selected-layer").selected_text(label).width(ui.available_width()).show_ui(ui, |ui| {
                            for (layer, _) in stack.top_first() {
                                if ui.add_enabled(!stack.is_locked(layer.id), egui::Button::selectable(!mixed && current == Some(layer.id), stack.path(layer.id))).clicked() {
                                    chosen = Some(layer.id);
                                }
                            }
                        });
                    });
                }
            }
            if let Some(layer) = chosen {
                let target = match subject { Subject::Measurement { id, .. } => context::Target::Measurement(id), _ => context::Target::Picked };
                self.move_target_to_layer(target, Some(layer));
            }
        }
        match subject {
            Subject::Tool(key) => {
                if self.tools.is_changed(key) {
                    ui.add_space(6.0);
                    ui.separator();
                    if styled_button(ui, "Reset tool defaults", Tone::Ghost, false).clicked() {
                        self.tools.reset(key);
                        return;
                    }
                }
                if s != before {
                    self.tools.set(key, s);
                }
            }
            Subject::Measurement { id, .. } => {
                ui.add_space(6.0);
                ui.separator();
                // Changing the tool from here is how a measurement already
                // drawn becomes the pattern for the next one.
                if styled_button(ui, "Use as tool defaults", Tone::Ghost, false)
                    .on_hover_text("Draw the next one like this one")
                    .clicked()
                {
                    self.tools.set(key, s.clone());
                }
                if count_edits.changed() {
                    self.apply_count_edits(&[RowId::Measure(id)], &before, &s, &count_edits, fill_chosen);
                } else if s != before {
                    self.change_measurement(id, &s);
                }
            }
            Subject::Drawing { uid, .. } => {
                ui.add_space(6.0);
                ui.separator();
                if styled_button(ui, "Use as tool defaults", Tone::Ghost, false)
                    .on_hover_text("Draw the next one like this one")
                    .clicked()
                {
                    self.tools.set(key, s.clone());
                }
                // One already written carries its own appearance in the file,
                // which nothing here rewrites: see `Command::Restyle`.
                if self.doc.as_ref().and_then(|d| d.session.markup(uid)).is_some_and(|e| e.markup.key.is_some()) {
                    ui.label(
                        RichText::new("Already saved into the file, so how it looks can't be changed here.")
                            .size(11.5)
                            .color(SUBTLE),
                    );
                } else if s != before {
                    self.change_drawing(uid, &s);
                }
            }
            Subject::Many(_) => {
                let picked = self.picked_rows();
                let saved = picked
                    .iter()
                    .filter(|id| matches!(id, RowId::Drawing(uid) if self.doc.as_ref().and_then(|d| d.session.markup(*uid)).is_some_and(|e| e.markup.key.is_some())))
                    .count();
                if saved > 0 {
                    ui.add_space(6.0);
                    ui.separator();
                    let those = if saved == 1 { "One of these is".to_owned() } else { format!("{saved} of these are") };
                    ui.label(RichText::new(format!("{those} already saved into the file, so can't be changed here.")).size(11.5).color(SUBTLE));
                }
                if count && (count_edits.changed() || fill_chosen || s.style.fill_opacity != before.style.fill_opacity || s.style.opacity != before.style.opacity || s.style.width != before.style.width) {
                    self.apply_count_edits(&picked, &before, &s, &count_edits, fill_chosen);
                } else if mixed.fill && fill_chosen {
                    self.change_each(&picked, |own| {
                        own.carry(&before, &s);
                        if s.style.width != before.style.width {
                            own.style.width_unit = s.style.width_unit;
                        }
                        own.style.fill = s.style.fill;
                    });
                } else if s != before {
                    self.change_many(&picked, &before, &s);
                } else if mixed.dash && dash_chosen {
                    self.change_each(&picked, |own| own.style.dash = s.style.dash.clone());
                }
            }
        }
    }

    /// A symbol edit keeps each selected count's size, and vice versa. Remove
    /// unknown future marker metadata only when the symbol was edited deliberately.
    fn apply_count_edits(&mut self, rows: &[RowId], before: &ToolSettings, after: &ToolSettings, edits: &CountEdits, fill_chosen: bool) {
        let mut other = after.clone();
        other.style.count_marker.clone_from(&before.style.count_marker);
        other.style.fill = before.style.fill;
        other.style.fill_opacity = before.style.fill_opacity;
        let mut changes = Vec::new();
        for &row in rows {
            let RowId::Measure(id) = row else { continue };
            let Some(original) = self.row_settings(row) else { continue };
            let mut own = original.clone();
            own.carry(before, &other);
            if after.style.width != before.style.width { own.style.width_unit = after.style.width_unit; }
            edits.apply(&mut own.style);
            if count_fill_mode(&own.style) != CountFillMode::None {
                if fill_chosen { own.style.fill = after.style.fill; }
                if after.style.fill_opacity != before.style.fill_opacity { own.style.fill_opacity = after.style.fill_opacity; }
            }
            if own == original { continue; }
            if own.style != original.style {
                if let Err(error) = validate_count_style(&own.style) {
                    self.toast(format!("No counts changed: {error}"));
                    return;
                }
            }
            if let Some(crate::session::Command::ChangeMeasure(mut markup)) = self.remeasured(id, &own) {
                if edits.changed() { markup.extras.raw_kpdf.remove(b"CountMarker".as_slice()); }
                changes.push(crate::session::Command::ChangeMeasure(markup));
            }
        }
        self.apply_change(crate::session::Command::Batch(changes));
    }

    /// Puts changed settings on a markup already drawn, as one undoable step.
    pub(super) fn change_drawing(&mut self, uid: u64, settings: &ToolSettings) {
        if let Some(restyle) = self.restyled(uid, settings) {
            self.apply_change(restyle);
        }
    }

    /// Puts changed settings on a measurement already drawn, as one undoable
    /// step like any other change to it.
    pub(super) fn change_measurement(&mut self, id: MarkupId, settings: &ToolSettings) {
        if let Some(change) = self.remeasured(id, settings) {
            self.apply_change(change);
        }
    }

    /// Carries what changed between `before` and `after` onto each of several
    /// things picked out -- only that, so what they don't share stays as it
    /// was on each -- as one step to undo, however many there are.
    pub(super) fn change_many(&mut self, ids: &[RowId], before: &ToolSettings, after: &ToolSettings) {
        self.change_each(ids, |own| {
            own.carry(before, after);
            // A thickness is set in the form's own unit, whatever the one it
            // replaces was in.
            if after.style.width != before.style.width {
                own.style.width_unit = after.style.width_unit;
            }
        });
    }

    /// Changes the settings of each of several things, as one step to undo.
    pub(super) fn change_each(&mut self, ids: &[RowId], change: impl Fn(&mut ToolSettings)) {
        let mut commands = Vec::new();
        for &id in ids {
            let Some(mut own) = self.row_settings(id) else { continue };
            change(&mut own);
            let command = match id {
                RowId::Measure(id) => self.remeasured(id, &own),
                RowId::Drawing(uid) => self.restyled(uid, &own),
                RowId::Note(_) => None,
            };
            commands.extend(command);
        }
        self.apply_change(crate::session::Command::Batch(commands));
    }

    /// The change that puts these settings on a drawn markup.
    fn restyled(&self, uid: u64, settings: &ToolSettings) -> Option<crate::session::Command> {
        let entry = self.doc.as_ref()?.session.markup(uid)?;
        let mut markup = entry.markup.clone();
        settings.apply_to_drawing(&mut markup);
        let look = crate::session::Look {
            color: markup.color,
            width: markup.width,
            style: markup.style,
            name: markup.name,
            comment: markup.comment,
        };
        Some(crate::session::Command::Restyle { uid, look: Box::new(look) })
    }

    /// The change that puts these settings on a measurement.
    fn remeasured(&self, id: MarkupId, settings: &ToolSettings) -> Option<crate::session::Command> {
        let mut changed = self.doc.as_ref()?.session.measures().get(id)?.clone();
        settings.apply(&mut changed);
        Some(crate::session::Command::ChangeMeasure(Box::new(changed)))
    }

    fn apply_change(&mut self, command: crate::session::Command) {
        if let Some(doc) = self.doc.as_mut() {
            doc.session.apply(command);
        }
    }
}

/// What a setting shows when the things picked out differ in it.
const MIXED: &str = "mixed";

/// The word beside a control whose things picked out differ in it: the control
/// shows the first of them, and changing it sets them all.
fn mixed_mark(ui: &mut Ui) {
    ui.label(RichText::new(MIXED).size(11.5).italics().color(SUBTLE));
}

/// Settings as the form shows them, where it fills in what is left to follow
/// something else: a quantity or a ruling in the line's colour, a thickness in
/// pixels on screen. Several picked out are compared and changed from this,
/// so that showing them isn't itself a change -- which would give every label
/// that follows its own line the colour of the first one's line.
fn as_shown(mut s: ToolSettings) -> ToolSettings {
    if s.style.count_marker.is_none() {
        s.style.width_unit = WidthUnit::ScreenPixels;
    }
    s.style.label_colour = Some(s.style.label_colour.unwrap_or(s.style.stroke));
    s.style.pattern_colour = Some(s.style.pattern_colour.unwrap_or(s.style.stroke));
    s
}

/// "Area" or "3 Areas": a kind of thing, as many times as there are.
fn plural(word: &str, count: usize) -> String {
    match count {
        1 => word.to_owned(),
        _ if word.ends_with(['s', 'x']) || word.ends_with("sh") || word.ends_with("ch") => format!("{word}es"),
        _ => format!("{word}s"),
    }
}

pub(super) fn section(ui: &mut Ui, name: &str) {
    ui.label(RichText::new(name).size(11.5).strong().color(MUTED));
}

/// A labelled text box that fills the panel's width. One whose things picked
/// out differ starts empty, and says so.
fn field(ui: &mut Ui, name: &str, text: &mut String, hint: &str, mixed: bool) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(RichText::new(name).size(12.0).color(MUTED));
        let hint = if mixed { MIXED } else { hint };
        ui.add_sized([ui.available_width(), 28.0], egui::TextEdit::singleline(text).hint_text(hint).vertical_align(Align::Center));
    });
}

/// The same, side by side with its label, for the short number boxes.
fn labelled(ui: &mut Ui, name: &str, text: &mut String, hint: &str) -> egui::Response {
    row(ui, name, |ui| {
        ui.add_sized([ui.available_width(), 28.0], egui::TextEdit::singleline(text).hint_text(hint).vertical_align(Align::Center))
    })
}

/// A row of the panel: what it sets on the left, the control on the right, so
/// the controls line up down the panel however wide their labels are.
fn row<R>(ui: &mut Ui, name: &str, control: impl FnOnce(&mut Ui) -> R) -> R {
    let mut out = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.add_sized([64.0, 28.0], egui::Label::new(RichText::new(name).size(12.0).color(MUTED)).halign(Align::Min));
        ui.spacing_mut().slider_width = (ui.available_width() - 66.0).max(40.0);
        out = Some(control(ui));
    });
    out.expect("the row draws its control")
}

// A displayed fallback is not an override. Only a picker edit breaks inheritance.
fn inherited_colour_row(ui: &mut Ui, name: &str, colour: &mut Option<Rgb>, stroke: Rgb, mixed: bool) {
    let mut rgb = colour.unwrap_or(stroke);
    if colour_row(ui, name, &mut rgb, mixed) {
        *colour = Some(rgb);
    }
}

fn colour_row(ui: &mut Ui, name: &str, rgb: &mut Rgb, mixed: bool) -> bool {
    row(ui, name, |ui| {
        let mut colour = to_color32(*rgb);
        let changed = ui.color_edit_button_srgba(&mut colour).changed();
        if changed {
            *rgb = from_color32(colour);
        }
        ui.label(RichText::new(format!("#{:02X}{:02X}{:02X}", colour.r(), colour.g(), colour.b())).monospace().size(11.5).color(MUTED));
        if mixed {
            mixed_mark(ui);
        }
        changed
    })
}

/// No fill is a colour choice. Opacity and pattern settings stay available
/// and keep their values while the shape has no fill.
fn fill_rows(ui: &mut Ui, settings: &mut ToolSettings, mixed: &Mixed) -> bool {
    let style = &mut settings.style;
    let chosen = fill_colour_row(ui, &mut style.fill, style.stroke, mixed.fill).changed();
    opacity_row(ui, "Opacity", &mut style.fill_opacity, mixed.fill_opacity);
    pattern_row(ui, &mut style.pattern, mixed.pattern);
    if style.pattern.is_ruled() {
        inherited_colour_row(ui, "Hatch", &mut style.pattern_colour, style.stroke, mixed.pattern_colour);
        opacity_row(ui, "Opacity", &mut style.pattern_opacity, mixed.pattern_opacity);
        slider_row(ui, "Size", &mut style.pattern_size, 2.0..=30.0, "pt", mixed.pattern_size);
    }
    chosen
}

fn paint_no_fill(painter: &egui::Painter, rect: Rect) {
    painter.rect(rect, CornerRadius::same(CONTROL_RADIUS), SURFACE, Stroke::new(1.0, INPUT_BORDER), StrokeKind::Inside);
    painter.line_segment([rect.left_top() + vec2(2.0, 2.0), rect.right_bottom() - vec2(2.0, 2.0)], Stroke::new(1.5, DANGER));
}

fn fill_colour_row(ui: &mut Ui, fill: &mut Option<Rgb>, fallback: Rgb, mixed: bool) -> egui::Response {
    fill_colour_choice(ui, fill, fallback, mixed, "No fill")
}

fn fill_colour_choice(ui: &mut Ui, fill: &mut Option<Rgb>, fallback: Rgb, mixed: bool, default: &str) -> egui::Response {
    row(ui, "Colour", |ui| {
        let (rect, mut response) = ui.allocate_exact_size(ui.spacing().interact_size, Sense::click());
        let mut chosen = false;
        if let Some(rgb) = *fill {
            ui.painter().rect_filled(rect, CornerRadius::same(CONTROL_RADIUS), to_color32(rgb));
            ui.painter().rect_stroke(rect, CornerRadius::same(CONTROL_RADIUS), Stroke::new(1.0, INPUT_BORDER), StrokeKind::Inside);
        } else {
            paint_no_fill(ui.painter(), rect);
        }
        if response.hovered() || response.has_focus() {
            ui.painter().rect_stroke(rect.expand(2.0), CornerRadius::same(CONTROL_RADIUS), Stroke::new(1.0, ACCENT), StrokeKind::Outside);
        }
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), "Fill colour"));
        let label = match *fill {
            _ if mixed => "Mixed".to_owned(),
            None => default.to_owned(),
            Some(rgb) => {
                let colour = to_color32(rgb);
                format!("#{:02X}{:02X}{:02X}", colour.r(), colour.g(), colour.b())
            }
        };
        ui.label(RichText::new(label).size(11.5).color(MUTED));
        egui::Popup::menu(&response)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            // Match egui's original colour picker: same width, controls and alpha mode.
            ui.spacing_mut().slider_width = 275.0;
            let mut colour = to_color32(fill.unwrap_or(fallback));
            if egui::color_picker::color_picker_color32(ui, &mut colour, egui::color_picker::Alpha::BlendOrAdditive) {
                *fill = Some(from_color32(colour));
                chosen = true;
            }
            ui.separator();
            let none = ui.add_sized([275.0, 28.0], egui::Button::new(default).selected(fill.is_none() && !mixed));
            paint_no_fill(ui.painter(), Rect::from_center_size(pos2(none.rect.left() + 15.0, none.rect.center().y), vec2(18.0, 18.0)));
            if none.clicked() {
                *fill = None;
                chosen = true;
                ui.close();
            }
        });
        if chosen { response.mark_changed(); }
        response.on_hover_text(format!("Choose a fill colour or {default}"))
    })
}

fn slider_row(ui: &mut Ui, name: &str, value: &mut f64, range: std::ops::RangeInclusive<f64>, suffix: &str, mixed: bool) {
    row(ui, name, |ui| {
        ui.scope(|ui| {
            ui.spacing_mut().interact_size.y = 16.0;
            ui.style_mut().visuals.widgets.inactive.bg_fill = INPUT_BORDER;
            ui.add(egui::Slider::new(value, range).clamping(egui::SliderClamping::Edits).handle_shape(egui::style::HandleShape::Circle).suffix(format!(" {suffix}")).fixed_decimals(1));
        });
        if mixed {
            mixed_mark(ui);
        }
    });
}

fn stroke_width_row(ui: &mut Ui, style: &mut Style, explicit_count: bool, mixed: bool) {
    if explicit_count {
        let before = style.width;
        row(ui, "Stroke", |ui| {
            ui.add(egui::DragValue::new(&mut style.width).range(0.0..=12.0)
                .clamp_existing_to_range(false).speed(0.1).suffix(" pt"));
            if mixed { mixed_mark(ui); }
        });
        if style.width != before {
            match validate_count_style(style) {
                Ok(()) => {
                    style.width_unit = WidthUnit::Points;
                    ui.data_mut(|d| d.remove::<String>(count_error_id(ui)));
                }
                Err(error) => {
                    style.width = before;
                    ui.data_mut(|d| d.insert_temp(count_error_id(ui), error));
                }
            }
        }
        ui.label(RichText::new("Stroke thickness does not resize the symbol or its fills.").size(11.5).color(SUBTLE));
    } else {
        let before = style.width;
        slider_row(ui, "Thickness", &mut style.width, 0.5..=12.0, "px", mixed);
        if style.width != before { style.width_unit = WidthUnit::ScreenPixels; }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum CountFillMode {
    #[default]
    None,
    Optional,
    SvgFallback,
}

fn count_fill_mode(style: &Style) -> CountFillMode {
    let Some(marker) = &style.count_marker else { return CountFillMode::None };
    if marker.symbol.nominally_closed() { return CountFillMode::Optional; }
    if !matches!(marker.symbol, CountSymbol::Svg { .. }) { return CountFillMode::None; }
    let Some(art) = super::count_marker::tool_paths(marker) else { return CountFillMode::None };
    if art.paths.iter().any(|p| p.fill.is_some() && p.fill_role == CountFillRole::Fallback) {
        CountFillMode::SvgFallback
    } else if art.has_fill() {
        CountFillMode::Optional
    } else {
        CountFillMode::None
    }
}

fn count_fill_rows(ui: &mut Ui, style: &mut Style, mode: CountFillMode, mixed: &Mixed) -> bool {
    if mode == CountFillMode::None { return false; }
    details_section(ui, "Fill");
    let default = if mode == CountFillMode::SvgFallback { "No override" } else { "No fill" };
    let chosen = fill_colour_choice(ui, &mut style.fill, style.stroke, mixed.fill, default).changed();
    opacity_row(ui, "Opacity", &mut style.fill_opacity, mixed.fill_opacity);
    if mode == CountFillMode::SvgFallback {
        ui.label(RichText::new("Without an override, imported SVG fills use the stroke colour and opacity.").size(11.5).color(SUBTLE));
    }
    chosen
}

#[derive(Default)]
struct CountEdits {
    symbol: Option<CountSymbol>,
    size_pt: Option<f64>,
}

impl CountEdits {
    fn changed(&self) -> bool { self.symbol.is_some() || self.size_pt.is_some() }

    fn apply(&self, style: &mut Style) {
        if let Some(symbol) = &self.symbol {
            if style.count_marker.is_none() { style.width_unit = WidthUnit::Points; }
            style.count_marker.get_or_insert_with(CountMarker::default).symbol = symbol.clone();
        }
        if let Some(size) = self.size_pt {
            style.count_marker.get_or_insert_with(CountMarker::default).size_pt = size;
        }
    }
}

fn count_error_id(ui: &Ui) -> Id { ui.scope_id().with("count-svg-error") }

fn validate_count_style(style: &Style) -> Result<(), String> {
    style.count_marker.as_ref().map_or(Ok(()), |marker| marker.validate_style(style).map_err(|e| e.to_string()))
}

fn validate_count_marker(marker: &CountMarker, width: f64) -> Result<(), String> {
    marker.validate_for_width(width).map_err(|e| e.to_string())
}

fn count_rows(ui: &mut Ui, style: &mut Style, mixed: bool) -> CountEdits {
    let mut edit = CountEdits::default();
    let builtins = [
        ("Plus", CountSymbol::Plus), ("X", CountSymbol::X), ("Circle", CountSymbol::Circle),
        ("Square", CountSymbol::Square), ("Triangle", CountSymbol::Triangle), ("Diamond", CountSymbol::Diamond),
    ];
    let current = style.count_marker.as_ref().map(|m| &m.symbol);
    let shown = if mixed { "Mixed" } else if let Some(symbol) = current {
        builtins.iter().find(|(_, s)| s == symbol).map_or("Imported SVG", |(label, _)| *label)
    } else { "Legacy cross" };
    details_section(ui, "Count symbol");
    row(ui, "Symbol", |ui| {
        egui::ComboBox::from_id_salt("count-symbol").selected_text(shown).width(ui.available_width()).show_ui(ui, |ui| {
            for (label, symbol) in builtins {
                if ui.selectable_label(!mixed && current == Some(&symbol), label).clicked() {
                    edit.symbol = Some(symbol);
                }
            }
        });
    });
    let error_id = count_error_id(ui);
    if edit.symbol.is_some() { ui.data_mut(|d| d.remove::<String>(error_id)); }
    if styled_button(ui, "Import SVG…", Tone::Secondary, false)
        .on_hover_text("Use a self-contained monochrome vector drawing. External resources and active SVG are not allowed.").clicked()
    {
        if let Some(path) = rfd::FileDialog::new().set_title("Import count symbol").add_filter("SVG", &["svg"]).pick_file() {
            let size = style.count_marker.as_ref().map_or_else(|| CountMarker::default().size_pt, |m| m.size_pt);
            match import_count_svg(&path, size, style.width) {
                Ok(symbol) => {
                    edit.symbol = Some(symbol);
                    ui.data_mut(|d| d.remove::<String>(error_id));
                }
                Err(error) => { ui.data_mut(|d| d.insert_temp(error_id, error)); }
            }
        }
    }
    let before = (style.count_marker.clone(), style.width_unit);
    edit.apply(style);
    if let Some(marker) = &mut style.count_marker {
        row(ui, "Size", |ui| {
            let response = ui.add(egui::DragValue::new(&mut marker.size_pt)
                .range(MIN_SIZE_PT..=MAX_SIZE_PT).clamp_existing_to_range(false).speed(0.1).suffix(" pt"))
                .on_hover_text("Largest symbol dimension on the page, excluding stroke thickness.");
            if response.changed() { edit.size_pt = Some(marker.size_pt); }
            if mixed { mixed_mark(ui); }
        });
    }
    if edit.changed() {
        match validate_count_style(style) {
            Ok(()) => ui.data_mut(|d| d.remove::<String>(error_id)),
            Err(error) => {
                (style.count_marker, style.width_unit) = before;
                edit = CountEdits::default();
                ui.data_mut(|d| d.insert_temp(error_id, error));
            }
        }
    }
    if let Some(error) = ui.data(|d| d.get_temp::<String>(error_id)) {
        ui.label(RichText::new(error).size(11.5).color(egui::Color32::LIGHT_RED));
    }
    edit
}

fn import_count_svg(path: &Path, size_pt: f64, width: f64) -> Result<CountSymbol, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path).and_then(|file| file.take(MAX_SVG_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("Couldn't read SVG: {e}. Choose a readable local file."))?;
    if bytes.len() > MAX_SVG_BYTES {
        return Err(format!("SVG exceeds the {} KiB limit. Simplify the drawing and export it again.", MAX_SVG_BYTES / 1024));
    }
    let svg = String::from_utf8(bytes).map_err(|_| "The file isn't UTF-8. Re-export it as plain UTF-8 SVG.".to_owned())?;
    let marker = CountMarker { size_pt, symbol: CountSymbol::Svg { svg } };
    validate_count_marker(&marker, width).map_err(|e| format!("Can't import this SVG: {e} Export a simple, self-contained SVG using paths or shapes."))?;
    Ok(marker.symbol)
}

/// Shown as a percentage, which reads better than a hundredth of a unit.
fn opacity_row(ui: &mut Ui, name: &str, value: &mut f32, mixed: bool) {
    row(ui, name, |ui| {
        let mut percent = f64::from(*value) * 100.0;
        let response = ui.scope(|ui| {
            ui.spacing_mut().interact_size.y = 16.0;
            ui.style_mut().visuals.widgets.inactive.bg_fill = INPUT_BORDER;
            ui.add(egui::Slider::new(&mut percent, 0.0..=100.0).handle_shape(egui::style::HandleShape::Circle).suffix("%").fixed_decimals(0))
        }).inner;
        if response.changed() {
            *value = (percent / 100.0) as f32;
        }
        if mixed {
            mixed_mark(ui);
        }
    });
}

fn line_type_row(ui: &mut Ui, dash: &mut Vec<f64>, mixed: bool) -> bool {
    let mut chosen = false;
    row(ui, "Line style", |ui| {
        let shown = if mixed { "Mixed" } else {
            line_style::TYPES.iter().find(|(_, pattern)| dash.as_slice() == *pattern).map_or("Custom", |(name, _)| *name)
        };
        egui::ComboBox::from_id_salt("details-line-style").selected_text(shown).width(ui.available_width()).show_ui(ui, |ui| {
            for (name, pattern) in line_style::TYPES {
                if ui.selectable_label(!mixed && dash.as_slice() == pattern, name).clicked() {
                    *dash = pattern.to_vec();
                    chosen = true;
                }
            }
        });
    });
    chosen
}

fn pattern_row(ui: &mut Ui, pattern: &mut FillPattern, mixed: bool) {
    row(ui, "Pattern", |ui| {
        egui::ComboBox::from_id_salt("details-fill-pattern")
            .selected_text(if mixed { "Mixed" } else { pattern.label() }).width(ui.available_width()).show_ui(ui, |ui| {
                for choice in FillPattern::ALL {
                    if ui.selectable_label(!mixed && *pattern == choice, choice.label()).clicked() {
                        *pattern = choice;
                    }
                }
            });
    });
}

fn details_section(ui: &mut Ui, name: &str) {
    ui.add_space(6.0);
    ui.separator();
    ui.add_space(2.0);
    ui.label(RichText::new(name).size(12.0).strong().color(TEXT));
}

/// A section heading that can be turned off, for the parts of a shape that
/// needn't be drawn at all. Neither ticked nor clear when some of the things
/// picked out have it and some don't.
fn section_toggle(ui: &mut Ui, name: &str, on: &mut bool, mixed: bool) {
    ui.add_space(6.0);
    ui.separator();
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.add(egui::Checkbox::new(on, RichText::new(name).size(12.0).strong().color(TEXT)).indeterminate(mixed));
    });
}


/// A row of a list: the full width of the panel, lit as the pointer passes,
/// with no button drawn round it.
///
/// The closure gives back the area inside the row that takes its own clicks,
/// and the row stops short of it. Without that the row's own interaction,
/// registered last and over the whole width, swallows the clicks meant for the
/// button sitting in it.
fn list_row(ui: &mut Ui, id: Id, selected: bool, add: impl FnOnce(&mut Ui) -> Option<Rect>) -> bool {
    let background = ui.painter().add(Shape::Noop);
    let mut its_own = None;
    let inner = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.add_space(4.0);
        its_own = add(ui);
    });
    let rect = Rect::from_min_max(
        pos2(ui.min_rect().left(), inner.response.rect.top() - 3.0),
        pos2(ui.min_rect().right(), inner.response.rect.bottom() + 3.0),
    );
    let mine = match its_own {
        Some(theirs) => Rect::from_min_max(rect.min, pos2((theirs.left() - 4.0).max(rect.left()), rect.max.y)),
        None => rect,
    };
    let response = ui.interact(mine, id, Sense::click());
    let fill = if selected {
        ACCENT_SOFT
    } else if response.hovered() {
        HOVER_FILL
    } else {
        Color32::TRANSPARENT
    };
    if fill != Color32::TRANSPARENT {
        ui.painter().set(background, Shape::rect_filled(rect, CornerRadius::same(CONTROL_RADIUS), fill));
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response.clicked()
}

/// What a tool draws, in miniature: its fill, whatever is ruled over it, and
/// the line round the outside. Ruled by the same code the drawing uses, so the
/// hatch in the list is the hatch on the page.
fn tool_preview(ui: &mut Ui, settings: &ToolSettings, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    paint_tool_preview(ui.painter(), rect, settings);
}

/// The sample outlines are convex. Composite translucent stops on white paper,
/// not the panel background, and flip screen Y to match PDF gradient coordinates.
fn preview_gradient(painter: &egui::Painter, points: &[Pos2], style: &Style) -> bool {
    if style.fill.is_none() || !style.gradient.as_ref().is_some_and(|g| g.valid()) { return false; }
    let bounds = Rect::from_points(points);
    if !bounds.is_positive() { return false; }
    painter.add(Shape::convex_polygon(points.to_vec(), Color32::WHITE, Stroke::NONE));
    let vertices = points[1..].windows(2).flat_map(|edge| [points[0], edge[0], edge[1]]).map(|p| {
        (p, pos2((p.x - bounds.left()) / bounds.width(), (bounds.bottom() - p.y) / bounds.height()))
    });
    measure::paint_gradient_mesh(painter, style, vertices)
}

pub(super) fn paint_tool_preview(painter: &egui::Painter, rect: Rect, settings: &ToolSettings) {
    let style = &settings.style;
    if style.count_marker.is_some() {
        paint_count_sample(painter, &[rect.center()], style, rect.width() - 2.0);
        return;
    }
    let ring = vec![rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()];
    let gradient = preview_gradient(painter, &ring, style);
    if let Some(fill) = style.fill {
        if !gradient {
            painter.rect_filled(rect, CornerRadius::same(3), to_color32(fill).gamma_multiply(style.fill_opacity));
        }
        if style.pattern.is_ruled() {
            let colour = to_color32(style.pattern_colour.unwrap_or(style.stroke)).gamma_multiply(style.pattern_opacity);
            let spacing = 4.0;
            for [from, to] in measure::hatch(std::slice::from_ref(&ring), rect, style.pattern, spacing) {
                if style.pattern == FillPattern::Dots {
                    let steps = ((to - from).length() / spacing).floor() as i32;
                    for step in 0..=steps {
                        painter.circle_filled(from + (to - from).normalized() * (step as f32 * spacing), 0.9, colour);
                    }
                } else {
                    painter.line_segment([from, to], Stroke::new(1.0, colour));
                }
            }
        }
    }
    let stroke = Stroke::new(1.5, to_color32(style.stroke).gamma_multiply(style.opacity));
    if !line_style::paint_dashed(painter, &ring, true, stroke, &style.dash, 1.0) {
        let radius = if gradient { CornerRadius::ZERO } else { CornerRadius::same(3) };
        painter.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    }
}

fn paint_count_sample(painter: &egui::Painter, centres: &[Pos2], style: &Style, available: f32) {
    let ink = to_color32(style.stroke).gamma_multiply(style.opacity);
    if let Some(marker) = style.count_marker.as_ref().and_then(super::count_marker::tool_paths) {
        let bounds = marker.bounds(style.width);
        let scale = (available / bounds.width().max(bounds.height()) as f32).min(1.0);
        if scale <= 0.0 { return; }
        let centres: Vec<_> = centres.iter().map(|p| markup_model::Pt::new(f64::from(p.x / scale), f64::from(-p.y / scale))).collect();
        let fill = style.fill.map(|rgb| to_color32(rgb).gamma_multiply(style.fill_opacity));
        if super::count_marker::paint(painter, &centres, &marker, style.width, ink, fill, &|p| pos2(p.x as f32 * scale, -p.y as f32 * scale)) {
            return;
        }
    }
    measure::paint_marks(painter, centres, Stroke::new((style.width as f32).max(1.0), ink), &style.dash, 1.0);
}

fn saved_tool_action(ui: &mut Ui, icon: Icon, hint: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(CONTROL_RADIUS), HOVER_FILL);
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(rect, CornerRadius::same(CONTROL_RADIUS), Stroke::new(1.0, ACCENT), StrokeKind::Inside);
    }
    icons::paint(ui.painter(), rect.shrink(4.0), icon, MUTED);
    response.on_hover_text(hint)
}

/// The triangle beside a group: along when it is rolled up, down when open.
pub(super) fn caret(painter: &egui::Painter, rect: Rect, rolled: bool) {
    let c = rect.center();
    let r = rect.width() * 0.34;
    let points = if rolled {
        vec![pos2(c.x - r * 0.6, c.y - r), pos2(c.x + r * 0.8, c.y), pos2(c.x - r * 0.6, c.y + r)]
    } else {
        vec![pos2(c.x - r, c.y - r * 0.6), pos2(c.x + r, c.y - r * 0.6), pos2(c.x, c.y + r * 0.8)]
    };
    painter.add(Shape::convex_polygon(points, MUTED, Stroke::NONE));
}

/// A draft stays separate from the saved tool until Create or Save is pressed.
pub(super) struct ToolCreator {
    editing: Option<usize>,
    was_active: bool,
    name: String,
    group: String,
    new_group: bool,
    group_open: bool,
    kind_open: bool,
    group_search: String,
    kind_search: String,
    group_selected: usize,
    kind_selected: usize,
    focus_group_search: bool,
    focus_kind_search: bool,
    focus_new_group: bool,
    key: ToolKey,
    settings: ToolSettings,
    depth_text: String,
    focus_name: bool,
}

impl ToolCreator {
    fn new() -> Self {
        let key = ToolKey::Measure(MeasureTool::Area);
        Self {
            editing: None, was_active: false,
            name: String::new(), group: String::new(), new_group: false,
            group_open: false, kind_open: false, group_search: String::new(), kind_search: String::new(),
            group_selected: 0, kind_selected: 0,
            focus_group_search: false, focus_kind_search: false, focus_new_group: false,
            key, settings: ToolSettings::new(key), depth_text: String::new(), focus_name: true,
        }
    }

    fn edit(at: usize, tool: &tools::SavedTool, was_active: bool) -> Option<Self> {
        let key = tool.key()?;
        let depth_text = tool.settings.depth_m.map_or(String::new(), |m| format_length(m, LengthUnit::Metre, Precision::Decimals(3)));
        Some(Self {
            editing: Some(at), was_active,
            name: tool.name.clone(), group: tool.group.clone(), new_group: false,
            group_open: false, kind_open: false, group_search: String::new(), kind_search: String::new(),
            group_selected: 0, kind_selected: 0,
            focus_group_search: false, focus_kind_search: false, focus_new_group: false,
            key, settings: tool.settings.clone().for_tool(key), depth_text, focus_name: true,
        })
    }

    fn depth_m(&self) -> Option<Option<f64>> {
        if self.depth_text.trim().is_empty() {
            Some(None)
        } else {
            markup_model::units::parse_length(self.depth_text.trim(), Some(LengthUnit::Metre)).ok().filter(|m| *m > 0.0).map(Some)
        }
    }

    fn can_submit(&self, tools: &Tools) -> bool {
        !self.name.trim().is_empty()
            && (!self.new_group || !self.group.trim().is_empty())
            && !tools.has_saved_name_except(&self.name, &self.group, self.editing)
            && self.depth_m().is_some()
    }
}

#[derive(Clone)]
enum CreatorGroupChoice {
    New,
    None,
    Existing(String),
}

fn creator_picker_button(ui: &mut Ui, label: &str, icon: Option<Icon>) -> egui::Response {
    let caption = if icon.is_some() { format!("    {label}") } else { label.to_owned() };
    let response = ui.add_sized([ui.available_width(), 28.0], egui::Button::new(caption));
    if let Some(icon) = icon {
        icons::paint(ui.painter(), Rect::from_min_size(response.rect.min + vec2(10.0, 5.0), vec2(18.0, 18.0)), icon, MUTED);
    }
    let center = pos2(response.rect.right() - 16.0, response.rect.center().y);
    ui.painter().add(Shape::convex_polygon(
        vec![center + vec2(-4.0, -2.0), center + vec2(4.0, -2.0), center + vec2(0.0, 3.0)],
        MUTED,
        Stroke::NONE,
    ));
    response
}

/// A small drawing made with the draft's current style.
fn creator_preview(ui: &mut Ui, key: ToolKey, settings: &ToolSettings, name: &str, icon: Icon) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Preview").size(11.5).strong().color(MUTED));
        if !name.trim().is_empty() {
            ui.label(RichText::new(name.trim()).size(11.5).color(SUBTLE));
        }
    });
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 88.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(8), BG);
    painter.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.0, BORDER), StrokeKind::Inside);
    let sample = Rect::from_min_max(rect.min + vec2(28.0, 13.0), pos2(rect.min.x + rect.width() * 0.60, rect.max.y - 13.0));
    let at = |x: f32, y: f32| pos2(sample.left() + x * sample.width(), sample.top() + y * sample.height());
    let style = &settings.style;
    let ink = to_color32(style.stroke).gamma_multiply(style.opacity);
    let stroke = Stroke::new(style.width as f32, ink);
    let draw_line = |points: Vec<Pos2>, closed: bool| {
        if !line_style::paint_dashed(&painter, &points, closed, stroke, &style.dash, 1.0) {
            if closed { measure::paint_joined(&painter, &points, true, stroke); }
            else { painter.add(Shape::line(points, stroke)); }
        }
    };
    let fill = style.fill.map(|rgb| measure::Fill {
        colour: to_color32(rgb).gamma_multiply(style.fill_opacity),
        pattern: style.pattern,
        ruling: to_color32(style.pattern_colour.unwrap_or(style.stroke)).gamma_multiply(style.pattern_opacity),
        cell: style.pattern_size,
    });
    let polygon = match key {
        ToolKey::Measure(MeasureTool::Area | MeasureTool::Polygon | MeasureTool::Cutout) => Some(vec![at(0.10, 0.80), at(0.25, 0.20), at(0.77, 0.13), at(0.91, 0.68), at(0.55, 0.88)]),
        ToolKey::Draw(MarkupKind::Rectangle) => Some(vec![at(0.13, 0.20), at(0.86, 0.20), at(0.86, 0.80), at(0.13, 0.80)]),
        ToolKey::Draw(MarkupKind::Ellipse) => {
            // A preset stores style, not geometry. Keep its sample round at any panel width.
            let radius = sample.width().min(sample.height()) * 0.5;
            Some((0..64).map(|i| {
                let angle = i as f32 * std::f32::consts::TAU / 64.0;
                sample.center() + Vec2::angled(angle) * radius
            }).collect())
        }
        _ => None,
    };
    if let Some(points) = polygon {
        let patterned = line_style::is_dashed(&style.dash, 1.0);
        let gradient = preview_gradient(&painter, &points, style);
        if !gradient {
            painter.add(Shape::convex_polygon(points.clone(), fill.map_or(Color32::TRANSPARENT, |f| f.colour),
                if patterned { Stroke::NONE } else { stroke }));
        }
        if let Some(fill) = fill.filter(|f| f.pattern.is_ruled()) {
            measure::paint_pattern(&painter, &[points.clone()], fill, 1.0);
        }
        if patterned || gradient { draw_line(points, true); }
    } else {
        match key {
            ToolKey::Pin => { icons::paint(&painter, Rect::from_center_size(sample.center(), vec2(48.0, 48.0)), Icon::Pin, ink); }
            ToolKey::Highlight => {
                let band = Rect::from_min_max(at(0.13, 0.24), at(0.87, 0.76));
                painter.rect_filled(band, CornerRadius::same(2), ink);
                painter.text(band.center(), Align2::CENTER_CENTER, "Sample text", FontId::proportional(17.0), Color32::BLACK);
            }
            ToolKey::Measure(MeasureTool::Count) => {
                let centres = [at(0.22, 0.35), at(0.48, 0.70), at(0.77, 0.31)];
                paint_count_sample(&painter, &centres, style, (sample.width() * 0.27).min(sample.height() * 0.5));
            }
            ToolKey::Measure(MeasureTool::Radius | MeasureTool::Diameter) => {
                let center = at(0.50, 0.50);
                let ring: Vec<_> = (0..=48).map(|i| {
                    let angle = i as f32 * std::f32::consts::TAU / 48.0;
                    center + vec2(angle.cos(), angle.sin()) * sample.height() * 0.37
                }).collect();
                draw_line(ring, false);
                let from = if key == ToolKey::Measure(MeasureTool::Diameter) { at(0.24, 0.72) } else { center };
                draw_line(vec![from, at(0.76, 0.28)], false);
            }
            ToolKey::Measure(MeasureTool::Angle) => {
                draw_line(vec![at(0.18, 0.76), at(0.47, 0.76), at(0.80, 0.16)], false);
            }
            // The words as they're set, in the box as it's drawn.
            ToolKey::Text { arrow } => {
                let area = Rect::from_min_max(at(if arrow { 0.34 } else { 0.08 }, 0.08), at(0.96, 0.92));
                if let Some(rgb) = style.fill {
                    painter.rect_filled(area, CornerRadius::ZERO, to_color32(rgb).gamma_multiply(style.fill_opacity));
                }
                if style.width > 0.0 {
                    let corners = vec![area.left_top(), area.right_top(), area.right_bottom(), area.left_bottom()];
                    if !line_style::paint_dashed(&painter, &corners, true, stroke, &style.dash, 1.0) {
                        measure::paint_joined(&painter, &corners, true, stroke);
                    }
                }
                if arrow {
                    let (from, tip) = (area.left_center(), at(0.0, 0.98));
                    let arrow_stroke = Stroke::new(style.width.max(0.75) as f32, ink);
                    painter.line_segment([from, tip], arrow_stroke);
                    let back = (from - tip).normalized() * 7.0;
                    let side = vec2(-back.y, back.x) * 0.45;
                    painter.add(Shape::convex_polygon(vec![tip, tip + back + side, tip + back - side], ink, Stroke::NONE));
                }
                let t = &settings.text;
                let inner = area.shrink(t.padding as f32);
                let x = match t.align {
                    markup_model::HAlign::Centre => (inner.center().x, Align::Center),
                    markup_model::HAlign::Right => (inner.right(), Align::Max),
                    _ => (inner.left(), Align::Min),
                };
                let y = match t.valign {
                    markup_model::VAlign::Top => (inner.top(), Align::Min),
                    markup_model::VAlign::Middle => (inner.center().y, Align::Center),
                    markup_model::VAlign::Bottom => (inner.bottom(), Align::Max),
                };
                let colour = to_color32(t.format.colour);
                let format = TextFormat {
                    font_id: FontId::proportional((t.format.size as f32).clamp(8.0, 22.0)),
                    color: colour,
                    italics: t.format.italic,
                    underline: if t.format.underline { Stroke::new(1.0, colour) } else { Stroke::NONE },
                    ..Default::default()
                };
                let galley = painter.layout_job(LayoutJob::single_section("Sample text".to_owned(), format));
                let at = Align2([x.1, y.1]).align_size_within_rect(galley.size(), Rect::from_center_size(pos2(x.0, y.0), Vec2::ZERO)).min;
                painter.galley(at, galley.clone(), colour);
                if t.format.bold {
                    painter.galley(at + vec2(0.6, 0.0), galley, colour);
                }
            }
            ToolKey::Measure(MeasureTool::Polylength) | ToolKey::Draw(MarkupKind::Pen) => {
                draw_line(vec![at(0.12, 0.75), at(0.32, 0.26), at(0.58, 0.65), at(0.86, 0.20)], false);
            }
            ToolKey::Draw(MarkupKind::Arrow) => {
                let tip = at(0.86, 0.22);
                draw_line(vec![at(0.13, 0.78), tip], false);
                painter.line_segment([at(0.68, 0.20), tip], stroke);
                painter.line_segment([at(0.78, 0.43), tip], stroke);
            }
            _ => { draw_line(vec![at(0.13, 0.76), at(0.86, 0.24)], false); }
        }
    }
    let icon_rect = Rect::from_center_size(pos2(rect.min.x + rect.width() * 0.77, rect.center().y - 15.0), vec2(24.0, 24.0));
    icons::paint(&painter, icon_rect, icon, MUTED);
    if let ToolKey::Measure(tool) = key {
        let text = match tool {
            MeasureTool::Polygon => return,
            MeasureTool::Area | MeasureTool::Cutout => "12.4 m²",
            MeasureTool::Count => "3",
            MeasureTool::Angle => "42°",
            MeasureTool::Radius | MeasureTool::Diameter => "2.4 m",
            _ => "5.2 m",
        };
        let font = match style.label_font {
            LabelFont::Sans => FontId::proportional(style.label_size as f32),
            LabelFont::Mono => FontId::monospace(style.label_size as f32),
        };
        painter.text(pos2(icon_rect.center().x, rect.center().y + 20.0), Align2::CENTER_CENTER, text, font,
            to_color32(style.label_colour.unwrap_or(style.stroke)));
    }
}

fn creator_text(ui: &mut Ui, text: &mut String, hint: &str) -> egui::Response {
    ui.add_sized([ui.available_width(), 28.0], egui::TextEdit::singleline(text).hint_text(hint).vertical_align(Align::Center))
}

fn creator_field(ui: &mut Ui, label: &str, text: &mut String, hint: &str) {
    ui.label(RichText::new(label).size(12.0).color(MUTED));
    creator_text(ui, text, hint);
}

const LAYER_HINT: &str = "Whichever layer is active";

/// Which layer a tool draws on: a path typed, `Structure / Walls`, made if the
/// document hasn't got it, or one of `existing` picked. Empty draws on the
/// active layer.
fn layer_choice(ui: &mut Ui, text: &mut String, colour: &mut Option<[f32; 3]>, existing: &[String], creator: bool) {
    if creator {
        creator_field(ui, "Layer", text, LAYER_HINT);
    } else {
        field(ui, "Layer", text, LAYER_HINT, false);
    }
    if !existing.is_empty() {
        egui::ComboBox::from_id_salt(("tool-layer", creator)).selected_text("Pick one the document has").width((ui.available_width() - 8.0).max(60.0)).show_ui(ui, |ui| {
            if ui.selectable_label(text.is_empty(), "Whichever is active").clicked() {
                text.clear();
            }
            for path in existing {
                if ui.selectable_label(text.eq_ignore_ascii_case(path), path).clicked() {
                    text.clone_from(path);
                }
            }
        });
    }
    // The colour a layer this makes is given, and one it already has is left as it is.
    ui.horizontal(|ui| {
        ui.label(RichText::new("Layer colour").size(12.0).color(MUTED));
        let (_, chosen) = super::layers::palette_picker(ui, *colour, "Choose the colour a layer made for this tool is given");
        if chosen.is_some() {
            *colour = chosen;
        }
        if let Some([r, g, b]) = *colour {
            let (chip, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            ui.painter().rect_filled(chip, CornerRadius::same(3), Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8));
            if ui.small_button("Clear").clicked() {
                *colour = None;
            }
        }
    });
    ui.label(RichText::new("A new one is made when it is first drawn on. Structure / Walls puts a Walls layer inside Structure.").size(11.5).color(SUBTLE));
}

fn move_creator_selection(selected: &mut usize, len: usize, up: bool, down: bool) {
    if len == 0 { return; }
    if down { *selected = (*selected + 1) % len; }
    if up { *selected = (*selected + len - 1) % len; }
}

/// Which of a text format's settings differ across the text they're for.
#[derive(Default)]
struct TextMixed {
    font: bool,
    size: bool,
    tracking: bool,
    bold: bool,
    italic: bool,
    underline: bool,
    colour: bool,
}

impl TextMixed {
    fn of(formats: &[RunFormat]) -> TextMixed {
        let differ = |same: fn(&RunFormat, &RunFormat) -> bool| formats.windows(2).any(|pair| !same(&pair[0], &pair[1]));
        TextMixed {
            font: differ(|a, b| a.font == b.font),
            size: differ(|a, b| a.size == b.size),
            tracking: differ(|a, b| a.tracking == b.tracking),
            bold: differ(|a, b| a.bold == b.bold),
            italic: differ(|a, b| a.italic == b.italic),
            underline: differ(|a, b| a.underline == b.underline),
            colour: differ(|a, b| a.colour == b.colour),
        }
    }
}

/// A text box's form: how its words are set, then the line round it and
/// what's behind them. `arrow` when it has one, whose line is the border's.
/// Whether a line type was chosen, as `line_type_row` says.
fn text_rows(ui: &mut Ui, s: &mut ToolSettings, arrow: bool, mixed: &TextMixed) -> bool {
    let t: &mut TextSettings = &mut s.text;
    details_section(ui, "Text");
    row(ui, "Font", |ui| font_picker(ui, &mut t.format.font, mixed.font));
    if !mixed.font && !mixed.bold && !mixed.italic {
        let fonts = text_layout::catalogue();
        let f = &t.format;
        match fonts.face(&f.font, f.bold, f.italic) {
            Some(face) if face.entry.family.eq_ignore_ascii_case(&f.font) && face.entry.bold == f.bold && face.entry.italic == f.italic => {}
            Some(face) => {
                let reason = fonts.restriction_for(&f.font, f.bold, f.italic).unwrap_or("Face unavailable");
                ui.small(format!("{reason}; using {}", face.entry.postscript));
            }
            None => { ui.small("No usable font installed"); }
        }
    }
    slider_row(ui, "Size", &mut t.format.size, 4.0..=144.0, "pt", mixed.size);
    row(ui, "Style", |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let styles = [("B", &mut t.format.bold, "Bold (Ctrl+B)", mixed.bold), ("I", &mut t.format.italic, "Italic (Ctrl+I)", mixed.italic), ("U", &mut t.format.underline, "Underline (Ctrl+U)", mixed.underline)];
            for (label, on, hover, mixed) in styles {
                // Some of it and not the rest: a click makes it all so.
                if styled_button(ui, label, Tone::Secondary, *on && !mixed).on_hover_text(hover).clicked() {
                    *on = mixed || !*on;
                }
            }
        });
    });
    colour_row(ui, "Colour", &mut t.format.colour, mixed.colour);
    row(ui, "Align", |ui| {
        egui::ComboBox::from_id_salt("text-horizontal-align").selected_text(t.align.label())
            .width(ui.available_width()).show_ui(ui, |ui| {
            for align in markup_model::HAlign::ALL {
                ui.selectable_value(&mut t.align, align, align.label());
            }
        });
    });
    row(ui, "Vertical", |ui| {
        egui::ComboBox::from_id_salt("text-vertical-align").selected_text(t.valign.label())
            .width(ui.available_width()).show_ui(ui, |ui| {
            for valign in markup_model::VAlign::ALL {
                ui.selectable_value(&mut t.valign, valign, valign.label());
            }
        });
    });
    ui.collapsing("Spacing and lists", |ui| {
        use markup_model::text::ListStyle;
        row(ui, "Tracking", |ui| {
            ui.add(egui::DragValue::new(&mut t.format.tracking).range(-0.1..=1.0).clamp_existing_to_range(false).speed(0.005).suffix(" em"));
            if mixed.tracking { mixed_mark(ui); }
        });
        row(ui, "Lines", |ui| ui.add(egui::DragValue::new(&mut t.flow.line_spacing).range(0.5..=4.0).speed(0.01).suffix(" ×")));
        row(ui, "After", |ui| ui.add(egui::DragValue::new(&mut t.flow.paragraph_spacing).range(0.0..=1000.0).speed(0.2).suffix(" pt")))
            .on_hover_text("Space between paragraphs");
        row(ui, "Indent", |ui| ui.add(egui::DragValue::new(&mut t.flow.indent).range(0.0..=1000.0).speed(0.2).suffix(" pt")));
        row(ui, "List", |ui| {
            egui::ComboBox::from_id_salt("list-style").selected_text(format!("{:?}", t.flow.list)).show_ui(ui, |ui| {
                for style in [ListStyle::None, ListStyle::Bullets, ListStyle::Numbered] {
                    ui.selectable_value(&mut t.flow.list, style, format!("{style:?}"));
                }
            });
        });
    });
    slider_row(ui, "Padding", &mut t.padding, 0.0..=36.0, "pt", false);
    row(ui, "Fit", |ui| ui.checkbox(&mut t.fit, "Size the text to fill the box"))
        .on_hover_text("As big as fits: a few words fill the box, and more shrink to fit. Sizes set above keep their proportions.");

    // In points on the page, as printed: a text box is part of the drawing,
    // and its line scales with it the way its words do.
    s.style.width_unit = WidthUnit::Points;
    ui.add_space(6.0);
    let mut bordered = s.style.width > 0.0;
    section_toggle(ui, "Border", &mut bordered, false);
    let mut dash_chosen = false;
    if bordered || arrow {
        colour_row(ui, "Colour", &mut s.style.stroke, false);
    }
    if bordered {
        if s.style.width <= 0.0 {
            s.style.width = 1.0;
        }
        slider_row(ui, "Thickness", &mut s.style.width, 0.25..=8.0, "pt", false);
        opacity_row(ui, "Opacity", &mut s.style.opacity, false);
        dash_chosen = line_type_row(ui, &mut s.style.dash, false);
    } else {
        s.style.width = 0.0;
    }
    ui.add_space(6.0);
    details_section(ui, "Background");
    fill_colour_row(ui, &mut s.style.fill, [1.0, 1.0, 1.0], false);
    opacity_row(ui, "Opacity", &mut s.style.fill_opacity, false);
    dash_chosen
}

/// Any font installed here, found by typing part of its name.
fn font_picker(ui: &mut Ui, font: &mut String, mixed: bool) {
    let fonts = text_layout::catalogue();
    let shown = if mixed {
        "Mixed".to_owned()
    } else if fonts.has(font) {
        font.clone()
    } else if fonts.only_embedded(font) {
        format!("{font} (from a file)")
    } else {
        format!("{font} (not installed)")
    };
    let search_id = ui.id().with("font-search");
    egui::ComboBox::from_id_salt(ui.id().with("text-font"))
        .selected_text(shown)
        .width(ui.available_width().min(210.0))
        .height(320.0)
        .show_ui(ui, |ui| {
            let mut search = ui.data(|d| d.get_temp::<String>(search_id)).unwrap_or_default();
            let edit = ui.add(egui::TextEdit::singleline(&mut search).hint_text("Search fonts…").desired_width(f32::INFINITY));
            if ui.memory(|m| m.focused().is_none()) {
                edit.request_focus();
            }
            let query = search.trim().to_lowercase();
            ui.data_mut(|d| d.insert_temp(search_id, search));
            for family in fonts.families().into_iter().filter(|f| f.to_lowercase().contains(&query)) {
                // Not installed here: in the list as the file brought it.
                let label = if fonts.only_embedded(&family) { format!("{family} (from a file)") } else { family.clone() };
                if ui.selectable_label(&family == font, label).clicked() {
                    *font = family;
                }
            }
        });
}

fn creator_settings(ui: &mut Ui, settings: &mut ToolSettings, key: ToolKey, depth_text: &mut String, layers: &[String]) {
    if key == ToolKey::Pin {
        colour_row(ui, "Colour", &mut settings.style.stroke, false);
        layer_choice(ui, &mut settings.defaults.layer, &mut settings.defaults.layer_colour, layers, true);
        return;
    }
    if let ToolKey::Text { arrow } = key {
        text_rows(ui, settings, arrow, &TextMixed::default());
        ui.add_space(10.0);
        section(ui, "Given to each one");
        layer_choice(ui, &mut settings.defaults.layer, &mut settings.defaults.layer_colour, layers, true);
        return;
    }
    if key == ToolKey::Highlight {
        section(ui, "Highlight");
        colour_row(ui, "Colour", &mut settings.style.stroke, false);
        return;
    }
    let count = key == ToolKey::Measure(MeasureTool::Count);
    if count { count_rows(ui, &mut settings.style, false); }
    let explicit_count = count && settings.style.count_marker.is_some();
    section(ui, "Line");
    colour_row(ui, "Colour", &mut settings.style.stroke, false);
    stroke_width_row(ui, &mut settings.style, explicit_count, false);
    opacity_row(ui, "Opacity", &mut settings.style.opacity, false);
    if !explicit_count { line_type_row(ui, &mut settings.style.dash, false); }

    if count {
        let mode = count_fill_mode(&settings.style);
        count_fill_rows(ui, &mut settings.style, mode, &Mixed::default());
    } else if key.fills() {
        details_section(ui, "Fill");
        fill_rows(ui, settings, &Mixed::default());
        gradient::rows(ui, &mut settings.style, false);
    }
    if key.measures() {
        ui.add_space(10.0);
        section(ui, "Quantity label");
        row(ui, "Face", |ui| {
            for face in LabelFont::ALL {
                if styled_button(ui, face.label(), Tone::Secondary, settings.style.label_font == face).clicked() {
                    settings.style.label_font = face;
                }
            }
        });
        inherited_colour_row(ui, "Colour", &mut settings.style.label_colour, settings.style.stroke, false);
        slider_row(ui, "Size", &mut settings.style.label_size, 4.0..=48.0, "pt", false);
    }

    ui.add_space(10.0);
    section(ui, "Given to each one");
    layer_choice(ui, &mut settings.defaults.layer, &mut settings.defaults.layer_colour, layers, true);
    if key.takes_depth() {
        ui.add_space(10.0);
        section(ui, "How it measures");
        ui.label(RichText::new("Depth").size(12.0).color(MUTED));
        creator_text(ui, depth_text, "e.g. 200 mm");
        ui.label(RichText::new("An area with a depth is measured as a volume.").size(11.5).color(SUBTLE));
    }
}

impl App {
    pub(super) fn open_tool_creator(&mut self) {
        self.tool_creator = Some(ToolCreator::new());
    }

    pub(super) fn open_tool_creator_from(&mut self, key: ToolKey, settings: ToolSettings, name: String) {
        let mut draft = ToolCreator::new();
        draft.key = key;
        draft.depth_text = settings.depth_m.map_or(String::new(), |m| format_length(m, LengthUnit::Metre, Precision::Decimals(3)));
        draft.settings = settings.for_tool(key);
        draft.name = name;
        self.tool_creator = Some(draft);
    }

    fn open_tool_editor(&mut self, at: usize) {
        self.tool_creator = self.tools.saved_tool(at).and_then(|tool| {
            let key = tool.key()?;
            let was_active = self.held_tool() == Some(key) && self.tools.settings(key) == tool.settings.clone().for_tool(key);
            ToolCreator::edit(at, tool, was_active)
        });
    }

    fn submit_tool(&mut self, mut draft: ToolCreator) {
        if !draft.can_submit(&self.tools) { return; }
        if draft.key == ToolKey::Measure(MeasureTool::Count) {
            if let Err(error) = validate_count_style(&draft.settings.style) {
                self.toast(error);
                self.tool_creator = Some(draft);
                return;
            }
        }
        let name = draft.name.trim().to_owned();
        let group = draft.group.trim().to_owned();
        draft.settings.depth_m = draft.depth_m().flatten();
        if let Some(at) = draft.editing {
            if self.tools.update_tool(at, &name, &group, draft.key, draft.settings) {
                if draft.was_active { self.take_up_saved(at); }
                self.toast(format!("Updated tool {name}"));
            }
            return;
        }
        self.tools.save_tool(&name, &group, draft.key, draft.settings);
        if self.doc.is_some() { self.take_up_saved(self.tools.saved_count() - 1); }
        self.show_tool_panel(Tab::Tools);
        self.toast(format!("Created tool {name}"));
    }

    pub(super) fn show_tool_creator(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.tool_creator.take() else { return };
        let layer_paths = self.layer_paths();
        let groups: Vec<String> = self.tools.groups().into_iter().map(|(name, _)| name).filter(|name| !name.is_empty()).collect();
        let mut create = false;
        let mut cancel = false;
        let response = egui::Modal::new(Id::new("tool-creator"))
            .frame(Frame::NONE.fill(SURFACE).stroke(Stroke::new(1.0, BORDER)).corner_radius(CornerRadius::same(4)).inner_margin(Margin::same(20)))
            .show(ctx, |ui| {
                ui.set_width(680.0_f32.min((ctx.content_rect().width() - 64.0).max(280.0)));
                ui.style_mut().visuals.slider_trailing_fill = true;
                ui.label(RichText::new(if draft.editing.is_some() { "Edit tool" } else { "Create tool" }).size(18.0).strong().color(TEXT));
                ui.add_space(12.0);
                ui.scope(|ui| {
                    ui.set_width(ui.available_width());
                    let wide = ui.available_width() >= 580.0;
                    let column_count = if wide { 2 } else { 1 };
                    ui.columns(column_count, |columns| {
                    {
                    let ui = &mut columns[0];
                    section(ui, "Tool");
                    ui.label(RichText::new("Name").size(12.0).color(MUTED));
                    let name = creator_text(ui, &mut draft.name, "Concrete slab 200");
                    if std::mem::take(&mut draft.focus_name) { name.request_focus(); }
                    if draft.key != ToolKey::Pin {
                        let label = if draft.key == ToolKey::Highlight { "Default note" } else { "Description" };
                        creator_field(ui, label, &mut draft.settings.defaults.description, "Optional description");
                    }
                    ui.label(RichText::new("Group").size(12.0).color(MUTED));
                    let group_label = if draft.new_group { "New group" } else if draft.group.is_empty() { "No group" } else { &draft.group };
                    let group_button = creator_picker_button(ui, group_label, None);
                    let mut group_opened = false;
                    if group_button.clicked() {
                        draft.group_open = !draft.group_open;
                        draft.kind_open = false;
                        group_opened = draft.group_open;
                        draft.group_search.clear();
                        draft.group_selected = 0;
                        draft.focus_group_search = draft.group_open;
                    }
                    let mut group_open = draft.group_open;
                    let mut group_choice = None;
                    egui::Popup::menu(&group_button)
                        .open_bool(&mut group_open)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .width(group_button.rect.width())
                        .show(|ui| {
                            ui.set_min_width(group_button.rect.width());
                            let search_id = ui.make_persistent_id("creator-group-search");
                            let focus_before = ui.memory(|m| m.focused());
                            let (up, down, enter) = if focus_before == Some(search_id) {
                                ui.input_mut(|i| (
                                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                                    i.consume_key(Modifiers::NONE, Key::Enter),
                                ))
                            } else { (false, false, false) };
                            let search = ui.add_sized([ui.available_width(), 28.0], egui::TextEdit::singleline(&mut draft.group_search)
                                .id(search_id).hint_text("Search groups…").vertical_align(Align::Center));
                            if std::mem::take(&mut draft.focus_group_search) { search.request_focus(); }
                            ui.memory_mut(|m| m.set_focus_lock_filter(search.id, egui::EventFilter { vertical_arrows: true, ..Default::default() }));
                            if search.changed() { draft.group_selected = 0; }
                            let query = draft.group_search.trim().to_lowercase();
                            let mut options = vec![CreatorGroupChoice::New];
                            if query.is_empty() { options.push(CreatorGroupChoice::None); }
                            options.extend(groups.iter().filter(|group| group.to_lowercase().contains(&query))
                                .cloned().map(CreatorGroupChoice::Existing));
                            draft.group_selected = draft.group_selected.min(options.len() - 1);
                            move_creator_selection(&mut draft.group_selected, options.len(), up, down);
                            if up || down { search.request_focus(); }
                            if !group_opened && enter {
                                group_choice = options.get(draft.group_selected).cloned();
                            }
                            ui.separator();
                            egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
                                for (i, option) in options.iter().enumerate() {
                                    let label = match option {
                                        CreatorGroupChoice::New => "Create new group…",
                                        CreatorGroupChoice::None => "No group",
                                        CreatorGroupChoice::Existing(group) => group,
                                    };
                                    let response = ui.selectable_label(i == draft.group_selected, label);
                                    if (up || down) && i == draft.group_selected { response.scroll_to_me(None); }
                                    if response.clicked() { group_choice = Some(option.clone()); }
                                }
                            });
                        });
                    draft.group_open = group_open;
                    if let Some(choice) = group_choice {
                        match choice {
                            CreatorGroupChoice::New => {
                                draft.group = draft.group_search.trim().to_owned();
                                draft.new_group = true;
                                draft.focus_new_group = true;
                            }
                            CreatorGroupChoice::None => { draft.group.clear(); draft.new_group = false; }
                            CreatorGroupChoice::Existing(group) => { draft.group = group; draft.new_group = false; }
                        }
                        draft.group_open = false;
                        if !draft.new_group { group_button.request_focus(); }
                    }
                    if draft.new_group {
                        let group_name = creator_text(ui, &mut draft.group, "Group name");
                        if std::mem::take(&mut draft.focus_new_group) { group_name.request_focus(); }
                    }
                    ui.label(RichText::new("Type").size(12.0).color(MUTED));
                    let kind_button = creator_picker_button(ui, &self.tool_title(draft.key), Some(self.key_icon(draft.key)));
                    let mut kind_opened = false;
                    if kind_button.clicked() {
                        draft.kind_open = !draft.kind_open;
                        draft.group_open = false;
                        kind_opened = draft.kind_open;
                        draft.kind_search.clear();
                        draft.kind_selected = 0;
                        draft.focus_kind_search = draft.kind_open;
                    }
                    let mut kind_open = draft.kind_open;
                    let mut kind_choice = None;
                    egui::Popup::menu(&kind_button)
                        .open_bool(&mut kind_open)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .width(kind_button.rect.width())
                        .show(|ui| {
                            ui.set_min_width(kind_button.rect.width());
                            let search_id = ui.make_persistent_id("creator-kind-search");
                            let focus_before = ui.memory(|m| m.focused());
                            let (up, down, enter) = if focus_before == Some(search_id) {
                                ui.input_mut(|i| (
                                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                                    i.consume_key(Modifiers::NONE, Key::Enter),
                                ))
                            } else { (false, false, false) };
                            let search = ui.add_sized([ui.available_width(), 28.0], egui::TextEdit::singleline(&mut draft.kind_search)
                                .id(search_id).hint_text("Search types…").vertical_align(Align::Center));
                            if std::mem::take(&mut draft.focus_kind_search) { search.request_focus(); }
                            ui.memory_mut(|m| m.set_focus_lock_filter(search.id, egui::EventFilter { vertical_arrows: true, ..Default::default() }));
                            if search.changed() { draft.kind_selected = 0; }
                            let query = draft.kind_search.trim().to_lowercase();
                            let matching: Vec<ToolKey> = SAVABLE_MEASURE_TOOLS.into_iter().map(ToolKey::Measure)
                                .chain(MarkupKind::TOOLS.into_iter().map(ToolKey::Draw))
                                .chain([ToolKey::Highlight])
                                .chain(TEXT_TOOLS)
                                .chain([ToolKey::Pin])
                                .filter(|key| self.tool_title(*key).to_lowercase().contains(&query)).collect();
                            if !matching.is_empty() {
                                draft.kind_selected = draft.kind_selected.min(matching.len() - 1);
                                move_creator_selection(&mut draft.kind_selected, matching.len(), up, down);
                            } else { draft.kind_selected = 0; }
                            if up || down { search.request_focus(); }
                            if !kind_opened && enter {
                                kind_choice = matching.get(draft.kind_selected).copied();
                            }
                            ui.separator();
                            egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
                                if matching.is_empty() {
                                    ui.label(RichText::new("No matching type").size(12.0).color(MUTED));
                                }
                                for (i, key) in matching.into_iter().enumerate() {
                                    let response = ui.horizontal(|ui| {
                                        let (icon_rect, icon_response) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
                                        icons::paint(ui.painter(), icon_rect, self.key_icon(key), MUTED);
                                        let label = ui.selectable_label(i == draft.kind_selected, self.tool_title(key));
                                        icon_response.clicked() || label.clicked()
                                    });
                                    if (up || down) && i == draft.kind_selected { response.response.scroll_to_me(None); }
                                    if response.inner { kind_choice = Some(key); }
                                }
                            });
                        });
                    draft.kind_open = kind_open;
                    if let Some(key) = kind_choice {
                        if draft.key != key {
                            draft.key = key;
                            draft.settings = ToolSettings::new(key);
                            draft.depth_text.clear();
                        }
                        draft.kind_open = false;
                        kind_button.request_focus();
                    }
                    ui.add_space(12.0);
                    creator_preview(ui, draft.key, &draft.settings, &draft.name, self.key_icon(draft.key));
                    }
                    let ui = &mut columns[if wide { 1 } else { 0 }];
                    egui::ScrollArea::vertical().id_salt("creator-settings-scroll")
                        .max_height((ctx.content_rect().height() - 190.0).clamp(80.0, 430.0))
                        .show(ui, |ui| {
                    creator_settings(ui, &mut draft.settings, draft.key, &mut draft.depth_text, &layer_paths);
                    });
                    });
                });
                ui.add_space(10.0);
                let name = draft.name.trim();
                let group = draft.group.trim();
                let duplicate = self.tools.has_saved_name_except(name, group, draft.editing);
                if duplicate {
                    ui.label(RichText::new("A tool with this name is already in that group.").size(12.0).color(MUTED));
                } else if draft.depth_m().is_none() {
                    ui.label(RichText::new("Enter a depth greater than zero, such as 200 mm.").size(12.0).color(MUTED));
                }
                ui.horizontal(|ui| {
                    if styled_button(ui, "Cancel", Tone::Ghost, false).clicked() { cancel = true; }
                    let valid = draft.can_submit(&self.tools);
                    let action = if draft.editing.is_some() { "Save changes" } else { "Create tool" };
                    if ui.add_enabled_ui(valid, |ui| styled_button(ui, action, Tone::Primary, false)).inner.clicked() { create = true; }
                });
            });
        if response.should_close() || cancel { return; }
        if create {
            self.submit_tool(draft);
        } else {
            self.tool_creator = Some(draft);
        }
    }

    /// The picture on a tool's button, whichever kind of tool it is.
    pub(super) fn key_icon(&self, key: ToolKey) -> Icon {
        match key {
            ToolKey::Pin => Icon::Pin,
            ToolKey::Measure(tool) => tool.icon(),
            ToolKey::Draw(kind) => markups::tool_icon(kind),
            ToolKey::Highlight => Icon::Highlighter,
            ToolKey::Text { arrow: false } => Icon::TextBox,
            ToolKey::Text { arrow: true } => Icon::Callout,
        }
    }

    /// The tools kept by name, in their groups.
    fn saved_tools_body(&mut self, ui: &mut Ui) {
        // Worked out as the list is walked and acted on after it, since taking
        // one up or forgetting one changes the list.
        let mut take_up: Option<usize> = None;
        let mut edit: Option<usize> = None;
        let mut forget: Option<usize> = None;
        let mut roll: Option<String> = None;

        if styled_button(ui, "Create new tool…", Tone::Secondary, false).clicked() {
            self.open_tool_creator();
        }
        ui.add_space(8.0);

        if self.tools.saved_count() == 0 {
            empty_note(ui, "No tools kept yet. Create one here or press Ctrl+K.");
        }
        for (group, tools) in self.tools.groups() {
            let rolled = self.tools.is_collapsed(&group);
            // The ungrouped ones read as a plain list, with nothing to roll.
            if !group.is_empty() {
                let (name, count) = (group.clone(), tools.len());
                let rolled_up = rolled;
                if list_row(ui, Id::new(("tool-group", &group)), false, |ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                    caret(ui.painter(), rect, rolled_up);
                    ui.label(RichText::new(&name).size(12.5).strong().color(TEXT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(count.to_string()).size(11.5).color(SUBTLE));
                    });
                    None
                }) {
                    roll = Some(group.clone());
                }
            }
            if rolled && !group.is_empty() {
                continue;
            }
            let indent = if group.is_empty() { 0.0 } else { 10.0 };
            for (at, tool) in tools {
                let key = tool.key();
                let held = key.is_some_and(|key| self.held_tool() == Some(key) && self.tools.settings(key) == tool.settings.clone().for_tool(key));
                let icon = key.map(|key| self.key_icon(key));
                let mut hit_cross = false;
                let mut hit_edit = false;
                let opened = list_row(ui, Id::new(("tool-kept", at)), held, |ui| {
                    ui.add_space(indent);
                    // What kind of tool it is, then what it draws with.
                    let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    if let Some(icon) = icon {
                        icons::paint(ui.painter(), rect, icon, if held { ACCENT_TEXT } else { MUTED });
                    }
                    if key == Some(ToolKey::Measure(MeasureTool::Count)) && tool.settings.style.count_marker.is_none() {
                        tool_preview(ui, &tool.settings.clone().for_tool(ToolKey::Measure(MeasureTool::Count)), 16.0);
                    } else {
                        tool_preview(ui, &tool.settings, 16.0);
                    }
                    ui.label(RichText::new(&tool.name).size(12.5).color(if held { ACCENT_TEXT } else { TEXT }));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let cross = styled_button(ui, "\u{00d7}", Tone::Ghost, false).on_hover_text("Forget this tool");
                        hit_cross = cross.clicked();
                        let edit_button = saved_tool_action(ui, Icon::Edit, "Edit this tool");
                        hit_edit = edit_button.clicked();
                        Some(edit_button.rect)
                    })
                    .inner
                });
                if hit_cross {
                    forget = Some(at);
                } else if hit_edit {
                    edit = Some(at);
                } else if opened && key.is_some() {
                    take_up = Some(at);
                }
            }
            ui.add_space(4.0);
        }

        // A set of tools is worth handing round an office, so it goes out and
        // comes back as a file of its own.
        ui.add_space(6.0);
        ui.separator();
        let mut copied = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if ui
                .add_enabled_ui(self.tools.saved_count() > 0, |ui| {
                    paint_button(ui, "Export…", FontId::proportional(12.0), Tone::Ghost, false, Vec2::ZERO)
                })
                .inner
                .on_hover_text("Save these tools as a file to share")
                .clicked()
            {
                self.export_tools();
            }
            if paint_button(ui, "Import…", FontId::proportional(12.0), Tone::Ghost, false, Vec2::ZERO)
                .on_hover_text("Take in tools from a file")
                .clicked()
            {
                self.import_tools();
            }
            // What a tool file holds, to hand to whoever -- or whatever -- is
            // writing one.
            if paint_button(ui, "Schema", FontId::proportional(12.0), Tone::Ghost, false, Vec2::ZERO)
                .on_hover_text("Copy what a tool file holds, field by field, to the clipboard")
                .clicked()
            {
                ui.ctx().copy_text(tools::Tools::schema_json());
                copied = true;
            }
        });
        if copied {
            self.toast("The tool file's schema is on the clipboard".to_owned());
        }

        if let Some(group) = roll {
            self.tools.toggle_collapsed(&group);
        }
        if let Some(at) = forget {
            self.tools.forget_tool(at);
        }
        if let Some(at) = edit {
            self.open_tool_editor(at);
        }
        if let Some(at) = take_up {
            self.take_up_saved(at);
        }
    }

    /// Writes the tools kept by name out as a file to hand to someone else.
    fn export_tools(&mut self) {
        let Ok(text) = self.tools.export_json() else {
            self.toast("Those tools could not be written out".to_owned());
            return;
        };
        let Some(path) = rfd::FileDialog::new().add_filter("JSON", &["json"]).set_file_name("kinetic-pdf tools.json").save_file() else {
            return;
        };
        let count = self.tools.saved_count();
        match std::fs::write(&path, text) {
            Ok(()) => self.toast(format!("{count} tools written to {}", path.display())),
            Err(e) => self.toast(format!("Could not write that file: {e}")),
        }
    }

    /// Takes in tools from a file someone else wrote.
    fn import_tools(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("JSON", &["json"]).pick_file() else { return };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => return self.toast(format!("Could not read that file: {e}")),
        };
        match self.tools.import_json(&text) {
            Ok(count) => {
                self.show_tool_panel(Tab::Tools);
                self.toast(format!("{count} tools taken in"));
            }
            Err(why) => self.toast(format!("Nothing taken in: {why}")),
        }
    }

    /// Takes up a tool kept by name: its settings become that tool's, and that
    /// tool goes in hand, so the next measurement is drawn as it says. The
    /// list stays up, since picking tools off it is usually a run of them.
    pub(super) fn take_up_saved(&mut self, at: usize) {
        let found = self
            .tools
            .groups()
            .into_iter()
            .flat_map(|(_, tools)| tools)
            .find(|(i, _)| *i == at)
            .and_then(|(_, tool)| Some((tool.key()?, tool.settings.clone())));
        let Some((key, settings)) = found else { return };
        self.tools.set(key, settings);
        match key {
            ToolKey::Pin => self.take_up_pin(),
            ToolKey::Measure(tool) => {
                self.pins.placing = false;
                self.measure_tool = Some(tool);
                self.tool = None;
                self.highlighter = false;
                self.text_tool = None;
                self.markdown_tool = false;
                self.finish_text_edit();
            }
            ToolKey::Draw(kind) => self.take_up_drawing(kind),
            ToolKey::Highlight => self.take_up_highlighter(),
            ToolKey::Text { arrow } => self.take_up_text(arrow),
        }
        self.active_measure = None;
        self.active = None;
    }
}

#[cfg(test)]
mod tests {
    use super::super::quantities::tests::Table;
    use super::*;

    #[test]
    fn font_picker_replaces_an_unavailable_family_and_clears_the_warning() {
        let fonts = text_layout::catalogue();
        let Some(first) = fonts.families().into_iter().find(|f| fonts.knows(f, false, false)) else { return };
        let ctx = egui::Context::default();
        let mut settings = ToolSettings::new(ToolKey::Text { arrow: false });
        settings.text.format.font = "Absent".into();
        let mut draw = |events| {
            let input = egui::RawInput { events, screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480., 840.))), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| { text_rows(ui, &mut settings, false, &TextMixed::default()); });
            output.textures_delta.clear();
            output.shapes.into_iter().filter_map(|s| {
                let egui::Shape::Text(t) = s.shape else { return None };
                Some((t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5))
            }).collect::<Vec<_>>()
        };
        let labels = draw(vec![]);
        assert!(labels.iter().any(|(s, _)| s.contains("Face unavailable")));
        for label in ["Absent (not installed)", first.as_str()] {
            let pos = (0..5).find_map(|_| draw(vec![]).into_iter().find(|(s, _)| s == label)).expect("font choice").1;
            for pressed in [true, false] {
                draw(vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                }]);
            }
        }
        assert!(!draw(vec![]).iter().any(|(s, _)| s.contains("Face unavailable")));
        assert_eq!(settings.text.format.font, first);
    }

    #[test]
    fn count_svg_file_import_rejects_active_and_oversized_artwork() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("marker.svg");
        std::fs::write(&file, r#"<svg viewBox="0 0 10 10"><rect width="10" height="10"/></svg>"#).unwrap();
        assert!(matches!(import_count_svg(&file, 10.0, 2.0), Ok(CountSymbol::Svg { .. })));
        std::fs::write(&file, r#"<svg viewBox="0 0 10 10"><script/><rect width="10" height="10"/></svg>"#).unwrap();
        let err = import_count_svg(&file, 10.0, 2.0).unwrap_err();
        assert!(err.contains("script") && err.contains("Export"), "{err}");
        std::fs::write(&file, vec![b' '; MAX_SVG_BYTES + 1]).unwrap();
        assert!(import_count_svg(&file, 10.0, 2.0).unwrap_err().contains("64 KiB"));
    }

    #[test]
    fn changing_the_count_symbol_keeps_each_marks_size() {
        let mut style = ToolSettings::new(ToolKey::Measure(MeasureTool::Count)).style;
        style.count_marker.as_mut().unwrap().size_pt = 25.0;
        CountEdits { symbol: Some(CountSymbol::Diamond), size_pt: None }.apply(&mut style);
        assert_eq!(style.count_marker, Some(CountMarker { size_pt: 25.0, symbol: CountSymbol::Diamond }));
        CountEdits { symbol: None, size_pt: Some(12.0) }.apply(&mut style);
        assert_eq!(style.count_marker, Some(CountMarker { size_pt: 12.0, symbol: CountSymbol::Diamond }));
    }

    #[test]
    fn creating_a_count_tool_from_legacy_settings_defaults_to_an_explicit_plus() {
        let mut table = Table::named(&[]);
        table.app.tools = Tools::default();
        let key = ToolKey::Measure(MeasureTool::Count);
        let mut legacy = ToolSettings::new(key);
        legacy.style.count_marker = None;
        table.app.open_tool_creator_from(key, legacy.clone(), "Old count".to_owned());
        let draft = table.app.tool_creator.take().unwrap();
        assert_eq!(draft.settings.style.count_marker, Some(CountMarker::default()));
        table.app.submit_tool(draft);
        assert_eq!(table.app.tools.saved_tool(0).unwrap().settings.style.count_marker, Some(CountMarker::default()));
        assert_eq!(legacy.style.count_marker, None);
    }

    #[test]
    fn invisible_count_draft_stays_open_until_a_visible_fill_is_chosen() {
        let mut table = Table::named(&[]);
        table.app.tools = Tools::default();
        let key = ToolKey::Measure(MeasureTool::Count);
        let mut settings = ToolSettings::new(key);
        settings.style.width = 0.0;
        settings.style.count_marker.as_mut().unwrap().symbol = CountSymbol::Circle;
        table.app.open_tool_creator_from(key, settings, "Targets".into());
        let draft = table.app.tool_creator.take().unwrap();
        table.app.submit_tool(draft);
        assert_eq!(table.app.tools.saved_count(), 0);
        let mut draft = table.app.tool_creator.take().unwrap();
        draft.settings.style.fill = Some([0.0, 0.0, 1.0]);
        draft.settings.style.fill_opacity = 0.5;
        table.app.submit_tool(draft);
        assert_eq!(table.app.tools.saved_count(), 1);
    }

    #[test]
    fn mixed_count_fill_changes_only_fillable_marks_in_one_undo_step() {
        let mut table = Table::named(&[]);
        let mut counts: Vec<_> = [CountSymbol::X, CountSymbol::Square, CountSymbol::Circle].into_iter().enumerate().map(|(i, symbol)| {
            let geometry = markup_model::Geometry::Points { pts: vec![markup_model::Pt::new(100.0 + i as f64, 300.0)] };
            let mut m = markup_model::Markup::new(0, markup_model::MarkupKind::Count, geometry);
            m.style.count_marker = Some(CountMarker { size_pt: 10.0 + i as f64, symbol });
            m.style.fill_opacity = 0.1 * i as f32;
            m
        }).collect();
        counts[2].style.fill = Some([1.0, 0.0, 0.0]);
        let rows: Vec<_> = counts.iter().map(|m| RowId::Measure(m.id)).collect();
        table.app.doc.as_mut().unwrap().session.load_measures(counts.clone());
        let before = table.app.row_settings(rows[0]).unwrap();
        let mut after = before.clone();
        after.style.fill = Some([0.0, 1.0, 0.0]);
        table.app.apply_count_edits(&rows, &before, &after, &CountEdits::default(), true);
        let session = &mut table.app.doc.as_mut().unwrap().session;
        for (i, old) in counts.iter().enumerate() {
            let m = session.measures().get(old.id).unwrap();
            assert_eq!(m.style.count_marker, old.style.count_marker);
            assert_eq!(m.style.fill_opacity, old.style.fill_opacity);
            assert_eq!(m.style.fill, if i == 0 { None } else { after.style.fill });
            assert_eq!(m.geometry, old.geometry);
        }
        session.undo();
        for old in counts { assert_eq!(session.measures().get(old.id).unwrap().style, old.style); }
        assert!(!session.can_undo());
    }

    #[test]
    fn ellipse_creator_and_saved_swatch_share_gradient_and_opacity() {
        use markup_model::markup::{ColourStop, Gradient};
        let ctx = egui::Context::default();
        let key = ToolKey::Draw(MarkupKind::Ellipse);
        let mut settings = ToolSettings::new(key);
        settings.style.fill_opacity = 0.6;
        settings.style.gradient = Some(Gradient { radial: true, centre: [0.3, 0.8], angle: 0.0, stops: vec![
            ColourStop { at: 0.0, colour: [1., 0., 0.], opacity: 1. },
            ColourStop { at: 1.0, colour: [0., 0., 1.], opacity: 0.2 },
        ] });
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            creator_preview(ui, key, &settings, "Ellipse", Icon::Ellipse);
            tool_preview(ui, &settings, 16.0);
        });
        // Exclude the separate SVG icon drawn beside the creator sample.
        let gradient_id = ctx.tex_manager().read().allocated().find(|(_, texture)| texture.name == "gradient").map(|(id, _)| *id);
        output.textures_delta.clear();
        let meshes: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
            Shape::Mesh(mesh) if Some(mesh.texture_id) == gradient_id => Some(mesh),
            _ => None,
        }).collect();
        assert_eq!(meshes.len(), 2);
        assert_eq!(meshes[0].texture_id, meshes[1].texture_id);
        assert!(meshes[0].vertices.len() > 6, "ellipse clipped to its outline");
        let bounds = meshes[0].calc_bounds();
        assert!((bounds.width() - bounds.height()).abs() < 0.01, "wide preview must not flatten the ellipse: {bounds:?}");
        for mesh in meshes {
            assert!(mesh.vertices.iter().all(|v| v.color == Color32::WHITE.gamma_multiply(0.6)));
            let top = mesh.vertices.iter().min_by(|a, b| a.pos.y.total_cmp(&b.pos.y)).unwrap();
            assert_eq!(top.uv.y, 1.0);
        }
    }

    #[test]
    fn no_fill_keeps_appearance_controls_visible_without_changing_the_style() {
        let ctx = egui::Context::default();
        let mut settings = ToolSettings::new(ToolKey::Measure(MeasureTool::Area));
        settings.style.fill = None;
        settings.style.fill_opacity = 0.37;
        settings.style.pattern = FillPattern::Diagonal;
        settings.style.pattern_colour = Some([0.2, 0.3, 0.4]);
        let before = settings.clone();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320.0, 700.0))), ..Default::default() };
        let mut output = ctx.run_ui(raw, |ui| { fill_rows(ui, &mut settings, &Mixed::default()); });
        output.textures_delta.clear();
        assert_eq!(settings, before, "looking at an unfilled shape must preserve its appearance settings");
        for label in ["No fill", "Opacity", "Pattern", "Hatch", "Size"] {
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, Shape::Text(text) if text.galley.job.text == label)), "{label} stays visible with no fill");
        }
    }

    #[test]
    fn taking_up_a_saved_highlight_uses_its_settings() {
        let mut table = Table::named(&[]);
        table.app.tools = Tools::default();
        let mut settings = ToolSettings::new(ToolKey::Highlight);
        settings.style.stroke = [0.45, 0.76, 1.0];
        settings.defaults.description = "Review this".to_owned();
        table.app.tools.save_tool("Review", "", ToolKey::Highlight, settings.clone());
        table.app.take_up_saved(0);
        assert!(table.app.highlighting());
        assert_eq!(table.app.held_tool(), Some(ToolKey::Highlight));
        settings.defaults.name = "Review".to_owned();
        assert_eq!(table.app.tools.settings(ToolKey::Highlight), settings);
    }

    #[test]
    fn editing_a_saved_tool_keeps_its_place_and_updates_the_active_tool() {
        let mut table = Table::named(&[]);
        table.app.tools = Tools::default();
        let key = ToolKey::Measure(MeasureTool::Area);
        let mut settings = ToolSettings::new(key);
        settings.depth_m = Some(0.2);
        table.app.tools.save_tool("Slab", "Concrete", key, settings);
        table.app.tools.save_tool("Wall", "Concrete", key, ToolSettings::new(key));
        table.app.take_up_saved(0);

        table.app.open_tool_editor(0);
        let mut draft = table.app.tool_creator.take().unwrap();
        assert_eq!(draft.editing, Some(0));
        assert_eq!(draft.name, "Slab");
        assert_eq!(draft.group, "Concrete");
        assert_eq!(draft.depth_m(), Some(Some(0.2)));
        assert!(draft.can_submit(&table.app.tools));
        draft.name = "Wall".to_owned();
        assert!(!draft.can_submit(&table.app.tools));
        draft.name = "Slab revised".to_owned();
        draft.group = "Earth".to_owned();
        draft.settings.style.stroke = [0.0, 0.5, 1.0];
        table.app.submit_tool(draft);

        assert_eq!(table.app.tools.saved_count(), 2);
        let saved = table.app.tools.saved_tool(0).unwrap();
        assert_eq!((&saved.name[..], &saved.group[..]), ("Slab revised", "Earth"));
        assert_eq!(saved.settings.defaults.name, "Slab revised");
        assert_eq!(table.app.tools.saved_tool(1).unwrap().name, "Wall");
        assert_eq!(table.app.tools.settings(key).style.stroke, [0.0, 0.5, 1.0]);
    }

    #[test]
    fn creator_text_fields_match_picker_height() {
        let ctx = egui::Context::default();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
        let mut heights = (0.0, 0.0);
        let mut output = ctx.run_ui(raw, |ui| {
            ui.set_width(300.0);
            let mut text = String::new();
            heights.0 = creator_text(ui, &mut text, "Name").rect.height();
            heights.1 = creator_picker_button(ui, "No group", None).rect.height();
        });
        output.textures_delta.clear();
        assert_eq!(heights, (28.0, 28.0));
    }

    #[test]
    fn creator_saves_a_grouped_area_with_its_settings_and_takes_it_up() {
        let mut table = Table::named(&[]);
        table.app.tools = Tools::default();
        let mut draft = ToolCreator::new();
        draft.name = "Slab 200".to_owned();
        draft.group = "Concrete".to_owned();
        draft.new_group = true;
        draft.settings.defaults.description = "Ground floor slab".to_owned();
        draft.settings.style.stroke = [0.0, 0.5, 1.0];
        draft.depth_text = "200 mm".to_owned();
        assert!(draft.can_submit(&table.app.tools));
        table.app.submit_tool(draft);
        let groups = table.app.tools.groups();
        assert_eq!(groups[0].0, "Concrete");
        let saved = groups[0].1[0].1;
        assert_eq!(saved.name, "Slab 200");
        assert_eq!(saved.settings.defaults.description, "Ground floor slab");
        assert_eq!(saved.settings.depth_m, Some(0.2));
        assert_eq!(table.app.measure_tool, Some(MeasureTool::Area));
        assert_eq!(table.app.tools.settings(ToolKey::Measure(MeasureTool::Area)).style.stroke, [0.0, 0.5, 1.0]);

        let mut duplicate = ToolCreator::new();
        duplicate.name = "Slab 200".to_owned();
        duplicate.group = "Concrete".to_owned();
        assert!(!duplicate.can_submit(&table.app.tools));
        duplicate.group = "Other".to_owned();
        duplicate.depth_text = "bad depth".to_owned();
        assert!(!duplicate.can_submit(&table.app.tools));
    }

    #[test]
    fn creator_modal_opens_and_escape_discards_its_draft() {
        let mut table = Table::named(&[]);
        table.app.tools = Tools::default();
        table.app.open_tool_creator();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0))), ..Default::default() };
        let mut output = table.ctx.run_ui(raw, |ui| table.app.show_tool_creator(ui.ctx()));
        output.textures_delta.clear();
        assert!(table.app.tool_creator.is_some());
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0))),
            events: vec![egui::Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }],
            ..Default::default()
        };
        let mut output = table.ctx.run_ui(raw, |ui| table.app.show_tool_creator(ui.ctx()));
        output.textures_delta.clear();
        assert!(table.app.tool_creator.is_none());
        assert_eq!(table.app.tools.saved_count(), 0);
    }

    #[test]
    fn creator_group_list_can_be_opened_and_chosen_from_keyboard() {
        let mut table = Table::named(&[]);
        table.app.tools = Tools::default();
        table.app.open_tool_creator();
        let frame = |table: &mut Table, events: Vec<egui::Event>| {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0))), events, ..Default::default() };
            let mut output = table.ctx.run_ui(raw, |ui| table.app.show_tool_creator(ui.ctx()));
            output.textures_delta.clear();
        };
        let key = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        frame(&mut table, Vec::new());
        frame(&mut table, vec![key(Key::Tab)]);
        frame(&mut table, vec![key(Key::Tab)]);
        frame(&mut table, vec![key(Key::Enter)]);
        assert!(table.app.tool_creator.as_ref().unwrap().group_open);
        frame(&mut table, vec![key(Key::Tab)]);
        frame(&mut table, vec![key(Key::Enter)]);
        let draft = table.app.tool_creator.as_ref().unwrap();
        assert!(draft.new_group);
        assert!(!draft.group_open);
    }

    #[test]
    fn creator_kind_list_can_be_chosen_from_keyboard() {
        let mut table = Table::named(&[]);
        table.app.open_tool_creator();
        let frame = |table: &mut Table, events: Vec<egui::Event>| {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0))), events, ..Default::default() };
            let mut output = table.ctx.run_ui(raw, |ui| table.app.show_tool_creator(ui.ctx()));
            output.textures_delta.clear();
        };
        let key = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        frame(&mut table, Vec::new());
        frame(&mut table, vec![key(Key::Tab)]);
        frame(&mut table, vec![key(Key::Tab)]);
        frame(&mut table, vec![key(Key::Tab)]);
        frame(&mut table, vec![key(Key::Enter)]);
        assert!(table.app.tool_creator.as_ref().unwrap().kind_open);
        frame(&mut table, Vec::new());
        frame(&mut table, vec![key(Key::ArrowDown)]);
        assert_eq!(table.app.tool_creator.as_ref().unwrap().kind_selected, 1);
        frame(&mut table, vec![key(Key::Enter)]);
        assert_eq!(table.app.tool_creator.as_ref().unwrap().key, ToolKey::Measure(MeasureTool::Polylength));
        frame(&mut table, vec![key(Key::Enter)]);
        frame(&mut table, Vec::new());
        frame(&mut table, vec![egui::Event::Text("radius".to_owned())]);
        frame(&mut table, vec![key(Key::Enter)]);
        let draft = table.app.tool_creator.as_ref().unwrap();
        assert_eq!(draft.key, ToolKey::Measure(MeasureTool::Radius));
        assert!(!draft.kind_open);
    }

    #[test]
    fn creator_group_search_selects_an_existing_group() {
        let mut table = Table::named(&[]);
        table.app.tools = Tools::default();
        let key = ToolKey::Measure(MeasureTool::Area);
        table.app.tools.save_tool("Slab", "Concrete", key, ToolSettings::new(key));
        table.app.open_tool_creator();
        let frame = |table: &mut Table, events: Vec<egui::Event>| {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0))), events, ..Default::default() };
            let mut output = table.ctx.run_ui(raw, |ui| table.app.show_tool_creator(ui.ctx()));
            output.textures_delta.clear();
        };
        let key_event = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        frame(&mut table, Vec::new());
        frame(&mut table, vec![key_event(Key::Tab)]);
        frame(&mut table, vec![key_event(Key::Tab)]);
        frame(&mut table, vec![key_event(Key::Enter)]);
        frame(&mut table, Vec::new());
        frame(&mut table, vec![egui::Event::Text("conc".to_owned())]);
        frame(&mut table, vec![key_event(Key::ArrowDown)]);
        assert_eq!(table.app.tool_creator.as_ref().unwrap().group_selected, 1);
        frame(&mut table, vec![key_event(Key::Enter)]);
        let draft = table.app.tool_creator.as_ref().unwrap();
        assert_eq!(draft.group, "Concrete");
        assert!(!draft.new_group && !draft.group_open);
    }

    impl Table {
        /// One frame of the details panel alone, open on its Details side.
        fn details(&mut self) {
            self.app.prefs.dock.reveal(Tab::Details);
            let raw = egui::RawInput { time: Some(self.time), screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 900.0))), ..Default::default() };
            let app = &mut self.app;
            let mut output = self.ctx.run_ui(raw, |ui| {
                app.settle_picked();
                app.dock_ui(ui, false);
            });
            output.textures_delta.clear();
        }

        fn name_of(&self, i: usize) -> String {
            let RowId::Measure(id) = self.measure(i) else { unreachable!("only measurements here") };
            self.app.doc.as_ref().unwrap().session.measures().get(id).unwrap().meta.name.clone()
        }

        fn can_undo(&self) -> bool {
            self.app.doc.as_ref().unwrap().session.can_undo()
        }
    }

    #[test]
    fn viewing_one_measurement_preserves_inherited_and_explicit_labels_and_history() {
        let mut table = Table::named(&["Kerb"]);
        let row = table.measure(0);
        let RowId::Measure(id) = row else { unreachable!() };
        table.app.pick(&[row]);
        let original = table.app.row_settings(row).unwrap();
        assert_eq!(original.style.label_colour, None);
        let mut edited = original.clone();
        edited.style.label_colour = Some([0.1, 0.2, 0.3]);
        edited.style.width = 16.0; // Valid stored width outside the slider's editing range.
        table.app.change_measurement(id, &edited);
        table.details();
        assert_eq!(table.app.row_settings(row).unwrap().style, edited.style);
        assert!(table.app.doc.as_mut().unwrap().session.undo());
        table.details();
        assert_eq!(table.app.row_settings(row).unwrap().style, original.style);
        assert!(!table.can_undo());
        assert!(table.app.doc.as_mut().unwrap().session.redo());
        assert_eq!(table.app.row_settings(row).unwrap().style, edited.style);
    }

    /// Several of one kind picked out share one form: showing it changes none
    /// of them, even where they differ, and a change made in it goes to each
    /// one as a single step to undo -- that change and nothing else.
    #[test]
    fn several_of_one_kind_are_changed_together_as_one_step() {
        let mut table = Table::named(&["Kerb", "Wall", "Fence"]);
        let (first, third) = (table.measure(0), table.measure(2));
        table.app.pick(&[first, third]);
        assert!(matches!(table.app.subject(), Some(Subject::Many(ToolKey::Measure(MeasureTool::Length)))));
        for _ in 0..3 {
            table.details();
        }
        assert!(!table.can_undo(), "looking changes nothing");

        // What the form starts from: the first one, with the name they don't
        // share left empty. A new colour is all that is changed.
        let mut before = as_shown(table.app.row_settings(first).unwrap());
        before.defaults.name.clear();
        let mut after = before.clone();
        after.style.stroke = [0.0, 0.5, 1.0];
        table.app.change_many(&[first, third], &before, &after);

        let stroke = |table: &Table, id| table.app.row_settings(id).unwrap().style.stroke;
        assert_eq!((stroke(&table, first), stroke(&table, third)), ([0.0, 0.5, 1.0], [0.0, 0.5, 1.0]));
        assert_ne!(stroke(&table, table.measure(1)), [0.0, 0.5, 1.0], "the one not picked out is left alone");
        assert_eq!((table.name_of(0), table.name_of(2)), ("Kerb".to_owned(), "Fence".to_owned()), "the mixed names stay their own");
        let label = |table: &Table, id| table.app.row_settings(id).unwrap().style.label_colour;
        assert_eq!((label(&table, first), label(&table, third)), (None, None), "their quantities still follow their lines");

        let session = &mut table.app.doc.as_mut().unwrap().session;
        assert!(session.undo());
        assert!(!session.can_undo(), "one step for both");
        assert_ne!(stroke(&table, first), [0.0, 0.5, 1.0]);
        assert_ne!(stroke(&table, third), [0.0, 0.5, 1.0]);
    }

    /// Things of different kinds have no one form: the panel counts them
    /// instead, and a note, which has no form at all, counts too.
    #[test]
    fn different_kinds_are_counted_rather_than_edited() {
        let mut table = Table::named(&["Kerb", "Wall"]);
        let (kerb, wall) = (table.measure(0), table.measure(1));
        let drawing = crate::domain::Markup {
            key: None,
            page: 0,
            kind: MarkupKind::Rectangle,
            points: vec![[10.0, 10.0], [60.0, 40.0]],
            bounds: PdfBox { left: 10.0, bottom: 10.0, right: 60.0, top: 40.0 },
            color: [1.0, 0.0, 0.0],
            width: 1.0,
            style: crate::domain::DrawStyle::default(),
            name: String::new(),
            comment: String::new(),
            author: String::new(),
        };
        let uid = table.app.doc.as_mut().unwrap().session.apply(crate::session::Command::AddMarkup(drawing))[0];
        table.app.pick(&[kerb, RowId::Drawing(uid), wall]);
        assert!(table.app.subject().is_none());
        assert_eq!(table.app.picked_rows().len(), 3);
        table.details();
        // Without the box, the two lengths share a form.
        table.app.pick(&[kerb, wall]);
        assert!(matches!(table.app.subject(), Some(Subject::Many(_))));
    }

    #[test]
    fn kinds_are_counted_in_the_plural() {
        assert_eq!(plural("Area", 1), "Area");
        assert_eq!(plural("Area", 3), "Areas");
        assert_eq!(plural("Box", 2), "Boxes");
        assert_eq!(plural("Note", 0), "Notes");
    }
}
