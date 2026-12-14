//! Single-page Markdown proof and search layer for editable Markdown frames.
//!
//! PATH: crates/pdf-io/src/markdown.rs
//! CONSUMED BY: the Markdown review example and PDF round-trip tests.
//! Only pages created here can be revised; this does not replace arbitrary PDF content.

pub(crate) mod search;

use pdf_content::lopdf::{dictionary, Document, IncrementalDocument, Object, ObjectId};
use text_layout::{catalogue, markdown, Laid};
use crate::{values::reals, Error};

/// One generated page with an isolated resource dictionary. Keep the exact source
/// separate from glyphs and use the same layout for preview and writing.
pub struct Page {
    bytes: Vec<u8>,
    page: ObjectId,
    content: ObjectId,
    size: [f32; 2],
    margin: f32,
    layout: Laid,
    warnings: Vec<(std::ops::Range<usize>, &'static str)>,
}

impl Page {
    pub fn new(source: &str, size: [f32; 2], margin: f32) -> Result<Self, Error> {
        let mut update = IncrementalDocument::new();
        let doc = &mut update.new_document;
        doc.version = "1.7".into();
        let pages = doc.new_object_id();
        let content = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "MediaBox" => reals([0., 0., size[0] as f64, size[1] as f64]),
        });
        doc.set_object(pages, dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page)] });
        let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", root);
        Self::render(update, page, content, source, size, margin)
    }

    /// Replace the owned content stream, keeping the previous revision intact.
    /// Incremental updates are not redaction: the original bytes remain in the file.
    pub fn revised(&self, source: &str) -> Result<Self, Error> {
        let previous = Document::load_mem(&self.bytes)?;
        let mut update = IncrementalDocument::create_from(self.bytes.clone(), previous);
        update.opt_clone_object_to_new_document(self.page)?;
        Self::render(update, self.page, self.content, source, self.size, self.margin)
    }

    fn render(mut update: IncrementalDocument, page: ObjectId, content: ObjectId, source: &str, size: [f32; 2], margin: f32) -> Result<Self, Error> {
        let [width, height] = size.map(|v| v - 2. * margin);
        if !margin.is_finite() || margin < 0. || !size.iter().all(|v| v.is_finite()) || width < 1. || height < 1. {
            return Err(Error::Invalid("Invalid Markdown page dimensions or margins".into()));
        }
        let parsed = markdown::parse(source);
        let layout = parsed.single_frame(width, height, catalogue(), &markdown::Theme::default());
        if layout.overflows(width, height) {
            return Err(Error::Invalid("Markdown exceeds the single page; no text was clipped".into()));
        }
        if !parsed.blocks.is_empty() && layout.lines.is_empty() {
            return Err(Error::Invalid("No drawable Markdown text".into()));
        }
        let (mut stream, resources) = crate::text::page_text(&mut update, &layout, margin.into(), (size[1] - margin).into())?;
        stream.dict.set("KPDFMarkdown", dictionary! { "Version" => 1, "Source" => Object::String(source.as_bytes().to_vec(), pdf_content::lopdf::StringFormat::Hexadecimal) });
        update.new_document.set_object(content, stream);
        update.new_document.get_dictionary_mut(page)?.set("Resources", resources);
        let mut bytes = Vec::new();
        let result = if update.get_prev_documents_bytes().is_empty() { update.new_document.save_to(&mut bytes) } else { update.save_to(&mut bytes) };
        result.map_err(|e| Error::Invalid(format!("Writing Markdown page: {e}")))?;
        Ok(Self { bytes, page, content, size, margin, layout, warnings: parsed.warnings })
    }

    pub fn bytes(&self) -> &[u8] { &self.bytes }
    pub fn layout(&self) -> &Laid { &self.layout }
    pub fn warnings(&self) -> &[(std::ops::Range<usize>, &'static str)] { &self.warnings }
}
