//! Named drawing sources, stable local view references and Markdown embed syntax.
//!
//! PATH: crates/markup-model/src/frames.rs
//! CONSUMED BY: drawing controls, session snapshots, text layout and PDF export.

use crate::{
    markup::{ClipArt, RawValue},
    Markup, MarkupId, MarkupKind,
};
use std::collections::BTreeMap;

pub type Artwork = BTreeMap<String, ClipArt>;
const SOURCE: &[u8] = b"KineticFrame";
const VIEW: &[u8] = b"KineticView";

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 96
        && name.trim() == name
        && !name.contains(['[', ']', '#', '/', '\\'])
        && !name.chars().any(char::is_control)
}

/// No path resolution. A PDF prefix is a label only; lookup is always local.
pub fn reference(line: &str) -> Option<&str> {
    let inner = line.trim().strip_prefix("![[")?.strip_suffix("]]")?;
    let (prefix, name) = inner.split_once("#frame=")?;
    (valid_name(name) && (prefix.is_empty() || (prefix.ends_with(".pdf") && !prefix.contains(['/', '\\', ':'])))).then_some(name)
}

fn string(raw: &RawValue) -> Option<&str> {
    let RawValue::String(bytes) = raw else { return None };
    std::str::from_utf8(bytes).ok()
}

pub fn names(m: &Markup) -> impl Iterator<Item = &str> {
    let items = match m.extras.raw_kpdf.get(SOURCE) {
        Some(RawValue::Array(items)) if m.kind == MarkupKind::Box => items.as_slice(),
        _ => &[],
    };
    items.iter().take(32).filter_map(string).filter(|s| valid_name(s))
}

pub fn define(m: &mut Markup, name: &str) -> Result<(), String> {
    if m.kind != MarkupKind::Box || !valid_name(name) {
        return Err("Select a rectangle and use a frame name of 1–96 bytes".into());
    }
    let mut aliases = vec![RawValue::String(name.as_bytes().to_vec())];
    aliases.extend(names(m).filter(|n| *n != name).map(|s| RawValue::String(s.as_bytes().to_vec())));
    if aliases.len() > 32 {
        return Err("This frame has reached the alias limit".into());
    }
    m.extras.raw_kpdf.insert(SOURCE.to_vec(), RawValue::Array(aliases));
    Ok(())
}

pub fn source(m: &Markup) -> Option<MarkupId> {
    if m.kind != MarkupKind::Clip {
        return None;
    }
    MarkupId::from_nm(string(m.extras.raw_kpdf.get(VIEW)?)?)
}

pub fn link(m: &mut Markup, id: MarkupId) {
    m.extras.raw_kpdf.insert(VIEW.to_vec(), RawValue::String(id.to_nm().into_bytes()));
}

pub fn detach(m: &mut Markup) {
    m.extras.raw_kpdf.remove(VIEW);
    m.extras.raw_kpdf.remove(SOURCE);
}
