//! Explicit field bindings and master identities carried with editable artwork.
//!
//! PATH: crates/markup-model/src/automation.rs
//! CONSUMED BY: document automation commands, viewer and PDF appearance writer.

use crate::{markup::RawValue, Markup, TextBox};
use std::collections::BTreeMap;

pub type Fields = BTreeMap<String, String>;
pub const FIELDS: &[u8] = b"KineticFields";
pub const MASTER: &[u8] = b"KineticMaster";

pub fn validate(values: &Fields) -> Result<(), String> {
    if values.len() > 64 {
        return Err("Use up to 64 fields".into());
    }
    for (name, value) in values {
        if name.is_empty()
            || name.len() > 64
            || matches!(name.as_str(), "page" | "pages")
            || !name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(format!(
                "Invalid field {name:?}: use letters, digits, underscores or hyphens. page and pages are automatic."
            ));
        }
        if value.len() > 512 || value.chars().any(char::is_control) {
            return Err("Use single-line field values up to 512 bytes".into());
        }
    }
    Ok(())
}

pub fn fields(m: &Markup) -> Option<Fields> {
    let RawValue::Dictionary(entries) = m.extras.raw_kpdf.get(FIELDS)? else { return None };
    if entries.len() > 64 {
        return None;
    }
    let values = entries
        .iter()
        .map(|(key, value)| {
            let RawValue::String(bytes) = value else { return None };
            if key.len() > 64 || bytes.len() > 512 {
                return None;
            }
            Some((std::str::from_utf8(key).ok()?.to_owned(), std::str::from_utf8(bytes).ok()?.to_owned()))
        })
        .collect::<Option<Fields>>()?;
    validate(&values).ok()?;
    Some(values)
}

pub fn bind(m: &mut Markup, values: &Fields) -> Result<(), String> {
    validate(values)?;
    if !m.extras.text.as_ref().is_some_and(|t| t.link.is_none()) {
        return Err("Choose a standalone text or Markdown frame".into());
    }
    let entries = values.iter().map(|(k, v)| (k.as_bytes().to_vec(), RawValue::String(v.as_bytes().to_vec()))).collect();
    m.extras.raw_kpdf.insert(FIELDS.to_vec(), RawValue::Dictionary(entries));
    Ok(())
}

/// Replace from right to left at original character offsets so formatting outside
/// tokens survives, even if a token spans runs. Values never become new fields.
pub fn resolve(m: &Markup, words: &TextBox, sheet: usize, total: usize) -> Option<TextBox> {
    if words.link.is_some() {
        return None;
    }
    let mut values = fields(m)?;
    values.insert("page".into(), (sheet + 1).to_string());
    values.insert("pages".into(), total.to_string());
    let source = words.text();
    let mut rest = source.as_str();
    let mut offset = 0;
    let mut replacements = Vec::new();
    let mut bytes = source.len();
    while let Some((before, after)) = rest.split_once("{{") {
        let Some((name, tail)) = after.split_once("}}") else { break };
        let start = offset + before.chars().count();
        offset = start + name.chars().count() + 4;
        rest = tail;
        if let Some(value) = values.get(name.trim()) {
            bytes = bytes - name.len() - 4 + value.len();
            if bytes > 100_000 || replacements.len() >= 128 {
                return None;
            }
            replacements.push((start..offset, value));
        }
    }
    if replacements.is_empty() {
        return None;
    }
    let mut result = words.clone();
    for (range, value) in replacements.into_iter().rev() {
        result = result.replaced(range.clone(), value, &words.format_at(range.start));
    }
    Some(result)
}

pub fn master(m: &Markup) -> Option<&str> {
    let RawValue::String(bytes) = m.extras.raw_kpdf.get(MASTER)? else { return None };
    std::str::from_utf8(bytes).ok().filter(|s| !s.is_empty() && s.len() <= 96)
}

pub fn set_master(m: &mut Markup, name: Option<&str>) {
    if let Some(name) = name {
        m.extras.raw_kpdf.insert(MASTER.to_vec(), RawValue::String(name.as_bytes().to_vec()));
    } else {
        m.extras.raw_kpdf.remove(MASTER);
    }
}
