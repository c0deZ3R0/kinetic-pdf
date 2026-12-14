//! Named Markdown styles, profile defaults and atomic frame/document theme edits.
//!
//! PATH: src/app/themes.rs
//! CONSUMED BY: text/markdown.rs and control/markups. Profiles are never consulted to render a PDF.

use super::*;
use markup_model::text::MarkdownTheme;
use std::{collections::BTreeMap, path::{Path, PathBuf}};
use text_layout::markdown::Theme;

pub(super) const DEFAULT: &str = "Kinetic";
const REPORT: &str = include_str!("../../assets/themes/report.css");
const COMPACT: &str = include_str!("../../assets/themes/compact.css");
const BUILTINS: [(&str, &str); 3] = [(DEFAULT, ""), ("Report", REPORT), ("Compact", COMPACT)];

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Library {
    pub themes: BTreeMap<String, String>,
    pub default: Option<String>,
}

fn path() -> Result<PathBuf, String> {
    #[cfg(test)]
    return Err("No profile in tests".into());
    #[cfg(not(test))]
    notes::author_file().map(|p| p.with_file_name("markdown-themes.json")).ok_or_else(|| "No user profile folder".into())
}

pub(super) fn resolve(name: &str, css: Option<String>) -> Result<String, String> {
    css.or_else(|| Library::load().themes.remove(name)).ok_or_else(|| "Unknown theme; use list_themes or supply css".into())
}

pub(super) fn validate(name: &str, css: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.len() > 80 || name.contains(char::is_control) || name.trim() != name {
        return Err("Use a theme name of 1–80 bytes without outer spaces".into());
    }
    Theme::compile(css).map(|_| ())
}

impl Library {
    fn read(path: &Path) -> Result<Self, String> {
        match path.metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.to_string()),
            Ok(info) if info.len() > 2_000_000 => return Err("Theme library is too large".into()),
            _ => {}
        }
        serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    }

    pub fn load() -> Self {
        let mut library = path().and_then(|p| Self::read(&p)).unwrap_or_default();
        for (name, css) in BUILTINS { library.themes.insert(name.into(), css.into()); }
        library
    }

    pub fn save(name: &str, css: &str, replace: bool, make_default: bool, dry_run: bool) -> Result<(), String> {
        Self::store(&path()?, name, css, replace, make_default, dry_run)
    }

    fn store(path: &Path, name: &str, css: &str, replace: bool, make_default: bool, dry_run: bool) -> Result<(), String> {
        validate(name, css)?;
        let mut library = Self::read(path)?;
        if let Some((_, original)) = BUILTINS.iter().find(|(n, _)| *n == name) {
            if !make_default || *original != css { return Err("Choose a new name to save a copy of a built-in theme".into()); }
        } else {
            if !replace && library.themes.get(name).is_some_and(|old| old != css) { return Err("Theme exists. Choose a new name or confirm replacement".into()); }
            library.themes.insert(name.into(), css.into());
        }
        if make_default { library.default = Some(name.into()); }
        let bytes = serde_json::to_vec_pretty(&library).map_err(|e| e.to_string())?;
        if bytes.len() > 2_000_000 || library.themes.len() > 64 { return Err("Theme library limit: 64 themes, 2 MB".into()); }
        if dry_run { return Ok(()); }
        let dir = path.parent().ok_or("No theme folder")?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut temp, &bytes).map_err(|e| e.to_string())?;
        temp.persist(path).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Resolve defaults only on creation. Every frame thereafter owns its exact CSS.
pub(super) fn new_frame(doc: &Doc, source: &str) -> markup_model::TextBox {
    let mut words = markup_model::TextBox::markdown(source);
    let mut inherited = None;
    let mut has_markdown = false;
    for (m, _) in doc.session.measures().iter() {
        let Some(t) = m.extras.text.as_ref().filter(|t| t.markdown) else { continue };
        has_markdown = true;
        if let Some(base) = t.markdown_theme.as_ref().and_then(|t| t.base()) {
            if validate(&base.name, &base.css).is_ok() { inherited = Some((base.name, base.css)); break; }
        }
    }
    if !has_markdown {
        let mut library = Library::load();
        if let Some(name) = library.default.take() {
            if let Some(css) = library.themes.remove(&name).filter(|css| validate(&name, css).is_ok()) { inherited = Some((name, css)); }
        }
    }
    let (name, css) = inherited.unwrap_or_else(|| (DEFAULT.into(), String::new()));
    words.markdown_theme = Some(Box::new(MarkdownTheme { name, css, document: true, inherited: None }));
    words
}

/// None means every Markdown frame; reject the entire change on a protected layer.
pub(super) fn apply(doc: &mut Doc, targets: Option<&[MarkupId]>, name: &str, css: &str, dry_run: bool) -> Result<Vec<String>, String> {
    validate(name, css)?;
    if !doc.session.can_edit() { return Err("Document edits are blocked".into()); }
    let expanded = targets.map(|selected| selected.iter().flat_map(|&id| stories::ids(doc, id)).collect::<std::collections::HashSet<_>>());
    let mut ids = Vec::new();
    let mut commands = Vec::new();
    let now = chrono::Utc::now().timestamp_millis();
    for (m, _) in doc.session.measures().iter() {
        if expanded.as_ref().is_some_and(|ids| !ids.contains(&m.id)) { continue; }
        let Some(words) = m.extras.text.as_ref().filter(|t| t.markdown) else { continue };
        if !doc.session.layers().is_editable(m) { return Err("A Markdown frame is hidden or locked. No themes changed.".into()); }
        ids.push(m.id.to_nm());
        if ids.len() > 1000 || ids.len() * css.len() > 8 * 1024 * 1024 { return Err("Theme batch is too large".into()); }
        if dry_run { continue; }
        let inherited = if targets.is_some() { words.markdown_theme.as_ref().and_then(|t| t.base()) } else { None };
        let theme = MarkdownTheme { name: name.into(), css: css.into(), document: targets.is_none(), inherited };
        if words.markdown_theme.as_deref() != Some(&theme) {
            let mut updated = m.clone();
            updated.extras.text.as_mut().unwrap().markdown_theme = Some(Box::new(theme));
            updated.meta.modified_ms = Some(now);
            commands.push(Command::ChangeMeasure(Box::new(updated)));
        }
    }
    if ids.is_empty() || expanded.is_some_and(|t| t.len() != ids.len()) { return Err("Select editable Markdown frames".into()); }
    if !commands.is_empty() { doc.session.apply(Command::Batch(commands)); }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn named_profiles_are_bounded_and_never_overwritten_implicitly() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("themes.json");
        Library::store(&file, "Office", REPORT, false, true, true).unwrap();
        assert!(!file.exists());
        Library::store(&file, "Office", REPORT, false, true, false).unwrap();
        assert!(Library::store(&file, "Office", COMPACT, false, false, false).is_err());
        assert!(Library::store(&file, "Office", "@import 'file';", true, false, false).is_err());
        let library = Library::read(&file).unwrap();
        assert_eq!(library.default.as_deref(), Some("Office"));
        assert_eq!(library.themes["Office"], REPORT);
        Library::store(&file, "Office", COMPACT, true, false, false).unwrap();
        assert_eq!(Library::read(&file).unwrap().themes["Office"], COMPACT);
    }
}
