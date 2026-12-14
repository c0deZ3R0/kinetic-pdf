//! Searchable page text for editable Markdown FreeText annotations.
//!
//! PATH: crates/pdf-io/src/markdown/search.rs
//! CONSUMED BY: the incremental annotation writer. Only our exact invocations may be detached.

use std::collections::HashSet;
use pdf_content::lopdf::{dictionary, Dictionary, Document, IncrementalDocument, Object, ObjectId, Stream};
use crate::{values::{get, read_text, text}, Error};

fn resources(doc: &Document, page: ObjectId) -> Result<Dictionary, Error> {
    let mut node = doc.get_dictionary(page)?;
    for _ in 0..128 {
        if node.has(b"Resources") {
            return get(doc, node, b"Resources").and_then(|o| o.as_dict().ok()).cloned()
                .ok_or_else(|| Error::Invalid("Invalid page resources".into()));
        }
        if !node.has(b"Parent") { return Ok(Dictionary::new()); }
        node = doc.get_dictionary(node.get(b"Parent")?.as_reference()?)?;
    }
    Err(Error::Invalid("Cyclic or excessive page tree".into()))
}

fn invocation(key: &str) -> Vec<u8> { format!("\nq /{key} Do Q\n").into_bytes() }

pub(crate) fn apply(update: &mut IncrementalDocument, page: ObjectId, removed: &HashSet<&str>, added: Vec<(String, ObjectId)>) -> Result<(), Error> {
    let doc = update.get_prev_documents();
    let previous = doc.get_dictionary(page)?;
    if added.is_empty() && (removed.is_empty() || !previous.has(b"KPDFSearch")) { return Ok(()); }
    let mut contents = match previous.get(b"Contents") {
        Ok(obj) => match doc.dereference(obj)?.1 {
            Object::Array(entries) => entries.clone(),
            Object::Stream(_) => vec![obj.clone()],
            Object::Null => Vec::new(),
            _ => return Err(Error::Invalid("Invalid page contents".into())),
        },
        Err(_) => Vec::new(),
    };
    // Copy inherited and shared dictionaries locally. Never mutate a sibling page.
    let mut resources = resources(doc, page)?;
    let mut forms = if resources.has(b"XObject") {
        doc.dereference(resources.get(b"XObject")?)?.1.as_dict()?.clone()
    } else { Dictionary::new() };
    let mut drop_ids = HashSet::new();
    for entry in &contents {
        let Ok(id) = entry.as_reference() else { continue };
        let Ok(stream) = doc.get_object(id).and_then(Object::as_stream) else { continue };
        let Some(owner) = read_text(doc, &stream.dict, b"KPDFSearchOwner") else { continue };
        if !removed.contains(owner.as_str()) { continue; }
        let key = read_text(doc, &stream.dict, b"KPDFSearchKey").unwrap_or_default();
        let form = get(doc, &forms, key.as_bytes()).and_then(|o| o.as_stream().ok());
        if !key.starts_with("KMD") || stream.get_plain_content()? != invocation(&key)
            || form.and_then(|f| read_text(doc, &f.dict, b"KPDFSearchOwner")).as_ref() != Some(&owner) {
            return Err(Error::Invalid("Markdown search content changed externally; refusing to replace it".into()));
        }
        forms.remove(key.as_bytes());
        drop_ids.insert(id);
    }
    if added.is_empty() && drop_ids.is_empty() { return Ok(()); }
    contents.retain(|o| !o.as_reference().is_ok_and(|id| drop_ids.contains(&id)));
    for (owner, form) in added {
        let mut key = format!("KMD{}", form.0);
        while forms.has(key.as_bytes()) { key.push('_'); }
        forms.set(key.as_bytes().to_vec(), form);
        let stream = Stream::new(dictionary! { "KPDFSearchOwner" => text(&owner), "KPDFSearchKey" => text(&key) }, invocation(&key));
        contents.push(Object::Reference(update.new_document.add_object(stream)));
    }
    resources.set("XObject", forms);
    let page = update.new_document.get_dictionary_mut(page)?;
    page.set("KPDFSearch", 1);
    page.set("Resources", resources);
    page.set("Contents", contents);
    Ok(())
}
