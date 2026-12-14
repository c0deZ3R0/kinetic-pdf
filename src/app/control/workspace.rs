//! Workspace area - new documents, installed fonts, layout, preferences and saved presets.
//!
//! Runs `control::workspace::Request` on the UI thread through what the window's
//! own controls do: the New PDF dialog's `open_blank_pdf`, the View menu's layout
//! toggles, Settings' unit system, the status bar's author name, and the Tools
//! panel's preset store (`tools::Tools`). Preferences are remembered as the UI
//! remembers them; unit tests never write the user's files (`remember`).
//! Assistant access is not reachable from here.
//!
//! PATH: src/app/control/workspace.rs
//! CONSUMED BY: src/app/control.rs (dispatch of `Command::Workspace`), src/app/control/markups (preset lookup)
use super::super::prefs::{Prefs, UnitSystem};
use super::*;
use crate::control::markups::PresetRef;
use crate::control::workspace::{self as contract, Reply, Units, MAX_AUTHOR, MAX_NEW_PAGES};

fn units_of(system: UnitSystem) -> Units {
    match system {
        UnitSystem::Metric => Units::Metric,
        UnitSystem::Imperial => Units::Imperial,
    }
}

fn system_of(units: Units) -> UnitSystem {
    match units {
        Units::Metric => UnitSystem::Metric,
        Units::Imperial => UnitSystem::Imperial,
    }
}

fn precision_text(precision: markup_model::units::Precision) -> String {
    match precision {
        markup_model::units::Precision::Decimals(places) => format!("{:.*}", places as usize, 10f64.powi(-(places as i32))),
        markup_model::units::Precision::Fraction(parts) => format!("1/{parts}"),
    }
}

fn checked_author(author: &str) -> Result<(), Error> {
    if author.chars().count() > MAX_AUTHOR || author.chars().any(char::is_control) {
        return Err(invalid(format!("An author name is at most {MAX_AUTHOR} characters on one line")));
    }
    Ok(())
}

/// What a preference change writes, kept apart so unit tests never write the
/// user's settings files.
enum Remember<'a> {
    Units(UnitSystem),
    Author(&'a str),
}

#[cfg(not(test))]
fn remember(change: Remember) {
    match change {
        Remember::Units(units) => Prefs { units, ..Prefs::load() }.save(),
        Remember::Author(name) => crate::app::notes::save_author(name),
    }
}

#[cfg(test)]
thread_local! {
    /// What unit tests' preference changes would have written.
    static REMEMBERED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn remember(change: Remember) {
    let written = match change {
        Remember::Units(units) => format!("units {units:?}"),
        Remember::Author(name) => format!("author {name}"),
    };
    REMEMBERED.with(|remembered| remembered.borrow_mut().push(written));
}

impl App {
    /// The reply, and the operation a new PDF starts.
    pub(super) fn control_workspace(&mut self, request: contract::Request) -> Result<(api::Data, Option<api::Operation>), Error> {
        use contract::Request as R;
        let mut started = None;
        let reply = match request {
            R::Preferences => self.workspace_preferences(),
            R::SetPreferences { units, author } => self.set_preferences(units, author)?,
            R::SetLayout { side_by_side, shrink_wide } => self.set_layout(side_by_side, shrink_wide),
            R::NewFromTemplate { validate_only } => {
                self.control_may_replace_document()?;
                self.control.operation_slot()?;
                self.template_copy(validate_only).map_err(invalid)?;
                if !validate_only { started = Some(self.control.begin(operations::Wait::Open, self.generation)); }
                Reply::TemplateCopy { validate_only }
            }
            R::NewPdf { size, pages } => {
                started = Some(self.new_blank_pdf(size, pages)?);
                Reply::Creating { pages }
            }
            R::ListTools => self.control_tools(),
            R::ListFonts { family, offset } => {
                let fonts = text_layout::catalogue();
                let query = family.unwrap_or_default().to_lowercase();
                let matches = fonts.installed().iter().filter(|e| e.family.to_lowercase().contains(&query));
                let total = matches.clone().count();
                let faces = matches.skip(offset.min(total)).take(100).map(|e| contract::Font {
                    family: e.family.clone(), postscript: e.postscript.clone(), weight: e.weight,
                    bold: e.bold, italic: e.italic, restriction: e.restriction.map(str::to_owned), selectable: fonts.selectable(e),
                }).collect();
                let next = offset.saturating_add(100);
                Reply::Fonts { faces, total, next_offset: (next < total).then_some(next) }
            }
            R::ToolSchema => Reply::Schema { schema: serde_json::from_str(&super::super::tools::Tools::schema_json()).map_err(|e| Error::new(ErrorCode::Failed, e.to_string()))? },
            R::SavePreset(spec) => self.save_preset(spec)?,
            R::RenamePreset { preset, name, group } => self.rename_preset(&preset, name, group)?,
            R::DeletePreset { preset, confirm } => self.delete_preset(&preset, confirm)?,
            R::SelectTool { kind } => {
                self.control_idle()?;
                self.control_document()?;
                self.control_select_tool(&kind)?;
                Reply::Selected
            }
            R::SelectPreset { preset } => {
                self.control_idle()?;
                self.control_document()?;
                self.control_select_saved(&preset)?;
                Reply::Selected
            }
        };
        Ok((api::Data::Workspace(reply), started))
    }

    fn workspace_preferences(&self) -> Reply {
        let recent_files = Prefs::load().recent_files.iter().map(|path| path.to_string_lossy().into_owned()).collect();
        Reply::Preferences {
            units: units_of(self.units),
            precision: precision_text(self.units.precision()),
            author: self.author.trim().to_owned(),
            side_by_side: self.side_by_side,
            shrink_wide: self.shrink_wide,
            recent_files,
        }
    }

    /// As Settings' unit choice and the status bar's name box do.
    fn set_preferences(&mut self, units: Option<Units>, author: Option<String>) -> Result<Reply, Error> {
        if units.is_none() && author.is_none() {
            return Err(invalid("Give units, author or both"));
        }
        if let Some(author) = &author {
            checked_author(author)?;
        }
        if let Some(units) = units.map(system_of).filter(|units| *units != self.units) {
            self.units = units;
            remember(Remember::Units(units));
        }
        if let Some(author) = author {
            self.author = author;
            remember(Remember::Author(&self.author));
        }
        Ok(self.workspace_preferences())
    }

    /// As the View menu's toggles do.
    fn set_layout(&mut self, side_by_side: Option<bool>, shrink_wide: Option<bool>) -> Reply {
        if let Some(on) = side_by_side.filter(|on| *on != self.side_by_side) {
            self.hold_still(None);
            self.side_by_side = on;
        }
        if let Some(on) = shrink_wide {
            self.set_shrink_wide(on);
        }
        self.workspace_preferences()
    }

    /// As the New PDF dialog does once confirmed, with the same guards as `open`.
    fn new_blank_pdf(&mut self, size: [f32; 2], pages: u16) -> Result<api::Operation, Error> {
        if pages == 0 || pages > MAX_NEW_PAGES || size.iter().any(|v| !v.is_finite() || !(1.0..=14400.0).contains(v)) {
            return Err(invalid(format!("Give a page size of 1 to 14,400 points each way and 1 to {MAX_NEW_PAGES} pages")));
        }
        self.control_may_replace_document()?;
        self.control.operation_slot()?;
        self.open_blank_pdf(size, pages).map_err(|message| Error::new(ErrorCode::Failed, message))?;
        Ok(self.control.begin(operations::Wait::Open, self.generation))
    }

    /// The index of a saved preset, by group and name.
    pub(super) fn preset_at(&self, preset: &PresetRef) -> Result<usize, Error> {
        (0..self.tools.saved_count())
            .find(|&at| self.tools.saved_tool(at).is_some_and(|saved| saved.name == preset.name && saved.group == preset.group))
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "Saved preset not found; check its group and name with list_tools"))
    }

    fn save_preset(&mut self, spec: contract::SavePreset) -> Result<Reply, Error> {
        let preset = PresetRef { name: spec.name.trim().into(), group: spec.group.trim().into() };
        let placeable = self.control_save_preset(spec.name, spec.group, spec.kind.clone(), spec.settings, spec.replace)?;
        Ok(Reply::SavedPreset { preset, kind: spec.kind, placeable })
    }

    /// As editing a preset's name and group in the Tools panel does.
    fn rename_preset(&mut self, preset: &PresetRef, name: Option<String>, group: Option<String>) -> Result<Reply, Error> {
        if name.is_none() && group.is_none() {
            return Err(invalid("Give a new name, a group, or both"));
        }
        let at = self.preset_at(preset)?;
        let saved = self.tools.saved_tool(at).unwrap().clone();
        let key = saved.key().ok_or_else(|| Error::new(ErrorCode::Unsupported, "This preset's tool is not one this version keeps"))?;
        let name = name.unwrap_or_else(|| saved.name.clone());
        let group = group.unwrap_or_else(|| saved.group.clone());
        checked_name(&name)?;
        if group.len() > 256 {
            return Err(invalid("A group name is at most 256 bytes"));
        }
        if !self.tools.update_tool(at, &name, &group, key, saved.settings) {
            return Err(Error::new(ErrorCode::NeedsConfirmation, "A preset with that name is already in that group; choose another name or delete it first"));
        }
        Ok(Reply::Renamed { preset: PresetRef { name: name.trim().into(), group: group.trim().into() } })
    }

    /// As the Tools panel's delete does; markups drawn with it are untouched.
    fn delete_preset(&mut self, preset: &PresetRef, confirm: bool) -> Result<Reply, Error> {
        let at = self.preset_at(preset)?;
        if !confirm {
            return Err(Error::new(ErrorCode::NeedsConfirmation, format!("Deleting preset {} cannot be undone; repeat with confirm: true", preset.name)));
        }
        self.tools.forget_tool(at);
        Ok(Reply::Deleted { preset: preset.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app_with_a_document;
    use contract::Request as R;

    fn run(app: &mut App, request: R) -> Result<Reply, Error> {
        let response = app.execute_control(api::Request { command: api::Command::Workspace { request }, target: None })?;
        match response.data {
            Some(api::Data::Workspace(reply)) => Ok(reply),
            other => panic!("not a workspace reply: {other:?}"),
        }
    }

    fn preset(name: &str, group: &str) -> PresetRef {
        PresetRef { name: name.into(), group: group.into() }
    }

    fn save(app: &mut App, name: &str, group: &str) -> Reply {
        let spec = contract::SavePreset { name: name.into(), group: group.into(), kind: "measure.area".into(), settings: None, replace: false };
        run(app, R::SavePreset(spec)).unwrap()
    }

    #[test]
    fn preferences_change_units_and_author_as_settings_and_the_status_bar_do() {
        let (mut app, _) = app_with_a_document();
        app.units = UnitSystem::Metric;
        let set = R::SetPreferences { units: Some(Units::Imperial), author: Some("A. Surveyor".into()) };
        let Reply::Preferences { units, precision, author, .. } = run(&mut app, set).unwrap() else { panic!() };
        assert_eq!((units, precision.as_str(), author.as_str()), (Units::Imperial, "1/16", "A. Surveyor"));
        assert_eq!((app.units, app.author_name()), (UnitSystem::Imperial, "A. Surveyor".to_owned()));
        let written = REMEMBERED.with(|remembered| remembered.borrow().clone());
        assert_eq!(written, ["units Imperial", "author A. Surveyor"], "remembered as Settings and the status bar remember them");
        let long = R::SetPreferences { units: None, author: Some("x".repeat(61)) };
        assert_eq!(run(&mut app, long).unwrap_err().code, ErrorCode::InvalidParameters);
        let two_lines = R::SetPreferences { units: None, author: Some("A\nB".into()) };
        assert!(run(&mut app, two_lines).is_err());
        assert!(run(&mut app, R::SetPreferences { units: None, author: None }).is_err());
        let Reply::Preferences { precision, .. } = run(&mut app, R::SetPreferences { units: Some(Units::Metric), author: Some(String::new()) }).unwrap() else { panic!() };
        assert_eq!((precision.as_str(), app.author_name()), ("0.01", "me".to_owned()), "an empty name signs new work 'me'");
    }

    #[test]
    fn layout_follows_the_view_menu_and_needs_no_target() {
        let (mut app, _) = app_with_a_document();
        let before = app.control_state().document;
        let Reply::Preferences { side_by_side, shrink_wide, .. } = run(&mut app, R::SetLayout { side_by_side: Some(true), shrink_wide: Some(false) }).unwrap() else { panic!() };
        assert!(side_by_side && !shrink_wide);
        assert!(app.side_by_side && !app.shrink_wide);
        run(&mut app, R::SetLayout { side_by_side: None, shrink_wide: Some(true) }).unwrap();
        assert!(app.side_by_side && app.shrink_wide, "only what is given changes");
        assert_eq!(app.control_state().document, before, "the document is untouched");
    }

    #[test]
    fn automation_template_uses_a_private_copy_of_the_saved_snapshot() {
        let (mut app, _) = app_with_a_document();
        let page = pdf_io::markdown::Page::new("Reusable cover", [400., 600.], 32.).unwrap();
        let source = tempfile::tempdir().unwrap();
        let path = source.path().join("Template.pdf");
        std::fs::write(&path, page.bytes()).unwrap();
        let doc = app.doc.as_mut().unwrap();
        doc.path = path.clone();
        doc.snapshot = crate::document::Snapshot::new(page.bytes().to_vec());
        run(&mut app, R::NewFromTemplate { validate_only: true }).unwrap();
        assert!(app.temporary_documents.is_empty());
        run(&mut app, R::NewFromTemplate { validate_only: false }).unwrap();
        let copy = app.temporary_documents.last().unwrap().path().join("Untitled.pdf");
        assert!(app.is_untitled(&copy));
        assert_eq!(std::fs::read(&copy).unwrap(), page.bytes());
        std::fs::write(copy, b"changed project").unwrap();
        assert_eq!(std::fs::read(path).unwrap(), page.bytes());
    }

    #[test]
    fn a_new_pdf_needs_no_unsaved_work_and_valid_pages() {
        let (mut app, _) = app_with_a_document();
        assert_eq!(run(&mut app, R::NewPdf { size: [595.0, 842.0], pages: 0 }).unwrap_err().code, ErrorCode::InvalidParameters);
        assert!(run(&mut app, R::NewPdf { size: [0.0, 842.0], pages: 1 }).is_err());
        let label = crate::session::Command::SetPageLabels(vec![Some("Edited".into())]);
        app.doc.as_mut().unwrap().session.apply(label);
        assert_eq!(run(&mut app, R::NewPdf { size: [595.0, 842.0], pages: 2 }).unwrap_err().code, ErrorCode::NeedsConfirmation);
        assert!(app.temporary_documents.is_empty());
        app.doc.as_mut().unwrap().session.undo();
        let response = app.execute_control(api::Request { command: api::Command::Workspace { request: R::NewPdf { size: [595.0, 842.0], pages: 2 } }, target: None }).unwrap();
        assert!(response.operation.is_some(), "opening is an operation to poll");
        let path = app.temporary_documents.last().unwrap().path().join("Untitled.pdf");
        assert_eq!(gpu_lines::lopdf::Document::load(path).unwrap().get_pages().len(), 2);
    }

    #[test]
    fn presets_are_saved_renamed_regrouped_deleted_and_taken_up() {
        let (mut app, _) = app_with_a_document();
        app.tools = crate::app::tools::Tools::default();
        let Reply::SavedPreset { preset: saved, placeable, .. } = save(&mut app, " Slab ", "Concrete") else { panic!() };
        assert_eq!((saved, placeable), (preset("Slab", "Concrete"), true));
        save(&mut app, "Kerb", "Concrete");
        let Reply::Tools { saved, available } = run(&mut app, R::ListTools).unwrap() else { panic!() };
        assert_eq!(saved.len(), 2);
        assert!(available.iter().any(|tool| tool.kind == "measure.area"));
        assert!(available.iter().any(|tool| tool.kind == "text.markdown"));
        run(&mut app, R::SelectTool { kind: "text.markdown".into() }).unwrap();
        assert!(app.markdown_tool);
        assert!(matches!(run(&mut app, R::ToolSchema).unwrap(), Reply::Schema { schema } if schema.is_object()));

        let rename = |name: Option<&str>, group: Option<&str>| R::RenamePreset { preset: preset("Slab", "Concrete"), name: name.map(Into::into), group: group.map(Into::into) };
        assert_eq!(run(&mut app, rename(Some("Kerb"), None)).unwrap_err().code, ErrorCode::NeedsConfirmation, "names are unique in a group");
        let Reply::Renamed { preset: moved } = run(&mut app, rename(Some("Slab 200"), Some("Pavement"))).unwrap() else { panic!() };
        assert_eq!(moved, preset("Slab 200", "Pavement"));
        let kept = app.tools.saved_tool(app.preset_at(&moved).unwrap()).unwrap();
        assert_eq!((kept.key.as_str(), kept.settings.defaults.name.as_str()), ("measure.area", "Slab 200"), "the measurements it draws take its name");
        assert_eq!(run(&mut app, rename(None, None)).unwrap_err().code, ErrorCode::InvalidParameters);

        run(&mut app, R::SelectPreset { preset: moved.clone() }).unwrap();
        assert_eq!(app.measure_tool, Some(crate::app::scale::MeasureTool::Area));
        assert!(!app.markdown_tool);
        run(&mut app, R::SelectTool { kind: "draw.rectangle".into() }).unwrap();
        assert_eq!(run(&mut app, R::SelectTool { kind: "nonsense".into() }).unwrap_err().code, ErrorCode::InvalidParameters);

        let delete = |confirm| R::DeletePreset { preset: moved.clone(), confirm };
        assert_eq!(run(&mut app, delete(false)).unwrap_err().code, ErrorCode::NeedsConfirmation);
        assert_eq!(app.tools.saved_count(), 2);
        run(&mut app, delete(true)).unwrap();
        assert_eq!(app.tools.saved_count(), 1);
        assert_eq!(run(&mut app, delete(true)).unwrap_err().code, ErrorCode::NotFound);
    }
}
