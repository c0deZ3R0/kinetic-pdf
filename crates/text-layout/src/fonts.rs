//! The fonts installed on this machine: what families there are, each with
//! its regular, bold, italic and bold italic faces, and a face's glyphs and
//! metrics once it's wanted.
//!
//! Finding them reads only the few bytes of each file that name it -- its
//! table directory and its `name` and `OS/2` tables -- so looking
//! through a few hundred fonts takes milliseconds, not the seconds reading
//! them whole would. Collection members become standalone programs on demand.
//!
//! PATH: crates/text-layout/src/fonts.rs
//! CONSUMED BY: layout, font picker, MCP workspace and PDF text writer

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use skrifa::instance::{LocationRef, Size};
use skrifa::raw::TableProvider;
use skrifa::{FontRef, MetadataProvider};

/// One face of an installed font, as found.
#[derive(Clone, Debug, PartialEq)]
pub struct FontEntry {
    /// The family it's one of: the name a font menu lists.
    pub family: String,
    pub weight: u16,
    pub restriction: Option<&'static str>,
    pub bold: bool,
    pub italic: bool,
    /// Its PostScript name, which a PDF names it by.
    pub postscript: String,
    /// Stable face key used by the viewer and PDF font caches.
    pub path: PathBuf,
    collection: Option<(PathBuf, u32)>,
    /// Its glyphs are CFF outlines, in an OpenType file, rather than
    /// TrueType ones: a PDF embeds the two differently.
    pub cff: bool,
}

/// A face read whole: its program, and what setting text in it needs.
pub struct Face {
    pub entry: FontEntry,
    pub data: Arc<Vec<u8>>,
    /// Its design units to an em.
    pub units_per_em: f32,
    /// Above the baseline, below it (negative) and the gap between lines, as
    /// fractions of an em.
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    /// Where an underline goes below the baseline (negative), and how thick,
    /// as fractions of an em.
    pub underline_offset: f32,
    pub underline_thickness: f32,
    /// Its glyphs, by character: the glyph and its advance in ems. Glyph 0,
    /// the font's own "missing" mark, for a character it hasn't got.
    glyphs: Mutex<HashMap<char, (u16, f32)>>,
}

impl Face {
    /// `data` read as a face, if it reads as one.
    pub fn read(mut entry: FontEntry, data: Vec<u8>) -> Option<Face> {
        let font = FontRef::new(&data).ok()?;
        // Recheck the actual bytes, including faces recovered from a PDF.
        let os2 = font.os2().ok()?;
        if restriction(os2.fs_type()).is_some() { return None; }
        entry.weight = os2.us_weight_class();
        let metrics = font.metrics(Size::unscaled(), LocationRef::default());
        let em = f32::from(metrics.units_per_em.max(1));
        let underline = metrics.underline.map_or((-0.1 * em, 0.05 * em), |u| (u.offset, u.thickness));
        Some(Face {
            entry,
            units_per_em: em,
            ascent: metrics.ascent / em,
            descent: metrics.descent / em,
            line_gap: metrics.leading / em,
            underline_offset: underline.0 / em,
            underline_thickness: (underline.1 / em).max(0.02),
            data: Arc::new(data),
            glyphs: Mutex::new(HashMap::new()),
        })
    }

    /// The glyph character `ch` is drawn with, and its advance in ems.
    pub fn glyph(&self, ch: char) -> (u16, f32) {
        if let Some(&found) = self.glyphs.lock().ok().as_ref().and_then(|g| g.get(&ch)) {
            return found;
        }
        let found = FontRef::new(&self.data)
            .ok()
            .map(|font| {
                let glyph = font.charmap().map(ch).unwrap_or_default();
                let advance = font.glyph_metrics(Size::unscaled(), LocationRef::default()).advance_width(glyph).unwrap_or(0.0);
                (glyph.to_u32() as u16, advance / self.units_per_em)
            })
            .unwrap_or((0, 0.5));
        if let Ok(mut glyphs) = self.glyphs.lock() {
            glyphs.insert(ch, found);
        }
        found
    }

    /// How wide `text` is at `size` points, in points.
    pub fn width(&self, text: &str, size: f32) -> f32 {
        text.chars().map(|ch| self.glyph(ch).1).sum::<f32>() * size
    }
}

/// Every font found, the faces read so far, and faces not installed here
/// taken out of the files that embed them.
pub struct Catalogue {
    installed: Vec<FontEntry>,
    /// Indices into installed, at most one usable face per bold/italic pair.
    families: HashMap<String, Vec<usize>>,
    read: Vec<OnceLock<Option<Arc<Face>>>>,
    embedded: Mutex<Vec<Arc<Face>>>,
}

/// The fonts installed here, found the first time they're asked for.
pub fn catalogue() -> &'static Catalogue {
    static CATALOGUE: OnceLock<Catalogue> = OnceLock::new();
    CATALOGUE.get_or_init(|| Catalogue::scan(&font_folders()))
}

/// Where fonts are installed: for everyone, and for this user alone.
fn font_folders() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if let Some(windows) = std::env::var_os("WINDIR") {
        folders.push(Path::new(&windows).join("Fonts"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        folders.push(Path::new(&local).join("Microsoft").join("Windows").join("Fonts"));
    }
    folders
}

impl Catalogue {
    /// Index installed faces, keeping restricted ones out of selection.
    pub fn scan(folders: &[PathBuf]) -> Catalogue {
        let mut entries = Vec::new();
        for folder in folders {
            let Ok(files) = std::fs::read_dir(folder) else { continue };
            for file in files.flatten() {
                let path = file.path();
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
                if matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc") {
                    entries.extend(describe(&path));
                }
            }
        }
        entries.sort_by_cached_key(|e| (e.family.to_lowercase(), e.bold, e.italic, e.weight.abs_diff(if e.bold { 700 } else { 400 }), e.path.clone()));
        let mut families = HashMap::<String, Vec<usize>>::new();
        for (i, entry) in entries.iter().enumerate().filter(|(_, e)| e.restriction.is_none()) {
            let indices = families.entry(entry.family.to_ascii_lowercase()).or_default();
            if !indices.iter().any(|&j| entries[j].bold == entry.bold && entries[j].italic == entry.italic) {
                indices.push(i);
            }
        }
        let read = (0..entries.len()).map(|_| OnceLock::new()).collect();
        Catalogue { installed: entries, families, read, embedded: Mutex::new(Vec::new()) }
    }

    /// Includes faces excluded from the editable family picker.
    pub fn installed(&self) -> &[FontEntry] { &self.installed }

    pub fn selectable(&self, entry: &FontEntry) -> bool {
        self.indices(&entry.family).iter().any(|&i| self.installed[i].path == entry.path)
    }

    fn indices(&self, family: &str) -> &[usize] {
        self.families.get(&family.to_ascii_lowercase()).map_or(&[], Vec::as_slice)
    }

    /// Why a requested style was excluded from editable output, if known.
    pub fn restriction_for(&self, family: &str, bold: bool, italic: bool) -> Option<&'static str> {
        self.installed.iter().find(|e| e.family.eq_ignore_ascii_case(family) && e.bold == bold && e.italic == italic)?.restriction
    }

    /// Every family there is, installed or taken from a file, in order.
    pub fn families(&self) -> Vec<String> {
        let mut families: Vec<String> = self.families.values().map(|indices| self.installed[indices[0]].family.clone())
            .chain(self.embedded().iter().map(|f| f.entry.family.clone())).collect();
        families.sort_by_cached_key(|f| f.to_lowercase());
        families.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        families
    }

    /// Whether `family` is installed here.
    pub fn has(&self, family: &str) -> bool {
        !self.indices(family).is_empty()
    }

    /// Whether `family` isn't installed here but came in a file.
    pub fn only_embedded(&self, family: &str) -> bool {
        !self.has(family) && self.embedded().iter().any(|f| f.entry.family.eq_ignore_ascii_case(family))
    }

    /// Whether text in `family`, `bold` and `italic` has that very face to
    /// be set in, installed or taken from a file.
    pub fn knows(&self, family: &str, bold: bool, italic: bool) -> bool {
        let is = |e: &FontEntry| e.family.eq_ignore_ascii_case(family) && e.bold == bold && e.italic == italic;
        self.indices(family).iter().any(|&i| is(&self.installed[i])) || self.embedded().iter().any(|f| is(&f.entry))
    }

    /// Takes in a face a file embeds, `data` its whole program, to set text
    /// in when this machine hasn't got it. One it has already, installed or
    /// taken from a file, is left: the installed one is used. Whether it was
    /// taken in.
    pub fn take_in(&self, family: &str, bold: bool, italic: bool, postscript: &str, data: Vec<u8>) -> bool {
        if family.trim().is_empty() || self.knows(family, bold, italic) {
            return false;
        }
        let cff = data.starts_with(b"OTTO");
        // Named apart from every installed file, and from each other.
        let path = PathBuf::from(format!("embedded:{postscript}:{}", data.len()));
        let entry = FontEntry { family: family.to_owned(), weight: 0, restriction: None, collection: None, bold, italic, postscript: postscript.to_owned(), path, cff };
        let Some(face) = Face::read(entry, data) else { return false };
        let Ok(mut embedded) = self.embedded.lock() else { return false };
        embedded.push(Arc::new(face));
        true
    }

    fn embedded(&self) -> Vec<Arc<Face>> {
        self.embedded.lock().map(|e| e.clone()).unwrap_or_default()
    }

    /// The face of `family` nearest to `bold` and `italic`: the one asked
    /// for, else the family's regular, else any of it -- at each step one
    /// installed here first, then one taken from a file. A family neither
    /// installed nor taken in gives Arial's, or failing that the first font
    /// there is, so text always has something to be set in.
    pub fn face(&self, family: &str, bold: bool, italic: bool) -> Option<Arc<Face>> {
        let indices = self.indices(family);
        let steps: [&dyn Fn(&FontEntry) -> bool; 4] = [&|e| e.bold == bold && e.italic == italic, &|e| e.bold == bold, &|e| !e.bold && !e.italic, &|_| true];
        let named = |e: &FontEntry, family: &str| e.family.eq_ignore_ascii_case(family);
        let matching = |ids: &[usize], step: &dyn Fn(&FontEntry) -> bool| {
            ids.iter().copied().filter(|&i| step(&self.installed[i])).find_map(|i| self.read(i))
        };
        for step in steps {
            if let Some(face) = matching(indices, step) { return Some(face); }
            if let Ok(embedded) = self.embedded.lock() {
                if let Some(face) = embedded.iter().find(|f| named(&f.entry, family) && step(&f.entry)) {
                    return Some(Arc::clone(face));
                }
            }
        }
        let arial = self.indices("Arial");
        steps.iter().find_map(|step| matching(arial, *step))
            .or_else(|| self.installed.iter().enumerate().filter(|(_, e)| self.selectable(e)).find_map(|(i, _)| self.read(i)))
            .or_else(|| self.embedded.lock().ok()?.first().cloned())
    }

    /// Load once per face without holding a catalogue-wide lock during I/O.
    fn read(&self, index: usize) -> Option<Arc<Face>> {
        self.read[index].get_or_init(|| {
            let entry = &self.installed[index];
            Face::read(entry.clone(), program(entry)?).map(Arc::new)
        }).clone()
    }
}

// Kinetic embeds the whole program in editable annotations, never a subset.
fn restriction(flags: u16) -> Option<&'static str> {
    if flags & 0x0200 != 0 { Some("bitmap only") }
    else if flags & 2 != 0 { Some("restricted licence") }
    else if flags & 4 != 0 && flags & 8 == 0 { Some("preview and print only") }
    else { None }
}

fn program(entry: &FontEntry) -> Option<Vec<u8>> {
    let Some((file, index)) = &entry.collection else { return std::fs::read(&entry.path).ok() };
    let bytes = std::fs::read(file).ok()?;
    let face = FontRef::from_index(&bytes, *index).ok()?;
    if restriction(face.os2().ok()?.fs_type()).is_some() { return None; }
    // Copy whole tables, not a subset. Rebuild offsets and checksums for one face.
    let mut builder = write_fonts::FontBuilder::new();
    builder.copy_missing_tables(face);
    Some(builder.build())
}

fn describe(path: &Path) -> Vec<FontEntry> {
    let Ok(mut file) = std::fs::File::open(path) else { return vec![] };
    let mut header = [0; 12];
    if file.read_exact(&mut header).is_err() { return vec![]; }
    if &header[..4] != b"ttcf" { return member(path, &mut file, 0).into_iter().collect(); }
    let count = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    if count > 1024 { return vec![]; }
    let mut offsets = vec![0; count as usize * 4];
    if file.read_exact(&mut offsets).is_err() { return vec![]; }
    offsets.as_chunks::<4>().0.iter().enumerate().filter_map(|(index, &offset)| {
        let mut entry = member(path, &mut file, u32::from_be_bytes(offset))?;
        entry.collection = Some((path.to_owned(), index as u32));
        entry.path.push(format!("face-{index}"));
        Some(entry)
    }).collect()
}

fn member(path: &Path, file: &mut std::fs::File, offset: u32) -> Option<FontEntry> {
    file.seek(SeekFrom::Start(offset.into())).ok()?;
    let mut header = [0u8; 12];
    file.read_exact(&mut header).ok()?;
    let version = u32::from_be_bytes(header[0..4].try_into().ok()?);
    let cff = version == u32::from_be_bytes(*b"OTTO");
    if version != 0x0001_0000 && !cff && version != u32::from_be_bytes(*b"true") {
        return None;
    }
    let count = usize::from(u16::from_be_bytes([header[4], header[5]]));
    let mut directory = vec![0u8; count * 16];
    file.read_exact(&mut directory).ok()?;
    let mut table = |tag: &[u8; 4]| -> Option<Vec<u8>> {
        let record = directory.as_chunks::<16>().0.iter().find(|r| &r[0..4] == tag)?;
        let offset = u32::from_be_bytes(record[8..12].try_into().ok()?);
        let length = u32::from_be_bytes(record[12..16].try_into().ok()?).min(1 << 20);
        file.seek(SeekFrom::Start(u64::from(offset))).ok()?;
        let mut bytes = vec![0u8; length as usize];
        file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    };
    let os2 = table(b"OS/2")?;
    let names = table(b"name")?;
    let u16_at = |bytes: &[u8], at: usize| bytes.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let embedding = u16_at(&os2, 8)?;
    let selection = u16_at(&os2, 62).unwrap_or(0);
    let name = |id: u16| name_record(&names, id);
    Some(FontEntry {
        family: name(1)?,
        weight: u16_at(&os2, 4)?,
        restriction: restriction(embedding),
        bold: selection & 0x20 != 0,
        italic: selection & 0x01 != 0,
        postscript: name(6).unwrap_or_else(|| name(1).unwrap_or_default().replace(' ', "")),
        path: path.to_path_buf(),
        collection: None,
        cff,
    })
}

/// Name `id` from a `name` table: the Windows English one, else any Windows
/// one, else a Mac Roman one.
fn name_record(table: &[u8], id: u16) -> Option<String> {
    let u16_at = |at: usize| table.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let (count, strings) = (usize::from(u16_at(2)?), usize::from(u16_at(4)?));
    let mut best: Option<(u8, String)> = None;
    for record in 0..count {
        let at = 6 + record * 12;
        let (platform, encoding, language, name_id) = (u16_at(at)?, u16_at(at + 2)?, u16_at(at + 4)?, u16_at(at + 6)?);
        if name_id != id {
            continue;
        }
        let (length, offset) = (usize::from(u16_at(at + 8)?), usize::from(u16_at(at + 10)?));
        let Some(bytes) = table.get(strings + offset..strings + offset + length) else { continue };
        let (rank, text) = match (platform, encoding) {
            (3, 0 | 1) => {
                let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().copied().map(u16::from_be_bytes).collect();
                (if language == 0x0409 { 0 } else { 1 }, String::from_utf16_lossy(&units))
            }
            (1, 0) => (2, bytes.iter().map(|&b| b as char).collect()),
            _ => continue,
        };
        if best.as_ref().is_none_or(|(have, _)| rank < *have) {
            best = Some((rank, text));
        }
    }
    best.map(|(_, text)| text).filter(|text| !text.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_members_are_portable_independent_programs() {
        let fonts = catalogue();
        let Some((index, first)) = fonts.installed().iter().enumerate().find(|(_, e)| e.collection.is_some() && e.restriction.is_none()) else { return };
        let face = fonts.read(index).unwrap();
        assert_ne!(&face.data[..4], b"ttcf");
        let standalone = FontRef::new(&face.data).unwrap();
        let (path, index) = first.collection.as_ref().unwrap();
        let bytes = std::fs::read(path).unwrap();
        let original = FontRef::from_index(&bytes, *index).unwrap();
        assert_eq!(standalone.maxp().unwrap().num_glyphs(), original.maxp().unwrap().num_glyphs());
        assert_eq!(standalone.head().unwrap().units_per_em(), original.head().unwrap().units_per_em());
    }

    #[test]
    fn editable_permissions_allow_whole_fonts_but_not_print_only() {
        for flags in [0, 8, 0x108] { assert_eq!(restriction(flags), None); }
        for flags in [2, 4, 0x200, 0x208] { assert!(restriction(flags).is_some()); }
    }

    #[test]
    fn the_machine_s_fonts_are_found_with_their_styles() {
        let fonts = catalogue();
        // Every Windows machine has Arial, in all four styles.
        if !fonts.has("Arial") {
            return;
        }
        let regular = fonts.face("Arial", false, false).expect("Arial reads");
        let bold = fonts.face("Arial", true, false).expect("so does its bold");
        assert!(!regular.entry.bold && bold.entry.bold);
        assert_eq!(regular.entry.postscript, "ArialMT");
        assert!(regular.ascent > 0.5 && regular.descent < 0.0);
        let (glyph, advance) = regular.glyph('M');
        assert!(glyph != 0 && advance > 0.5 && advance < 1.0, "{glyph} {advance}");
        assert!(bold.width("Mm", 10.0) > regular.width("Mm", 10.0), "bold is wider");
        assert_eq!(fonts.face("No Such Font", false, false).map(|f| f.entry.family.clone()), Some("Arial".to_owned()), "a missing family falls back");
    }

    #[test]
    fn a_face_not_installed_is_set_in_the_copy_a_file_carried() {
        let Some(windows) = std::env::var_os("WINDIR") else { return };
        let Ok(data) = std::fs::read(Path::new(&windows).join("Fonts").join("arialbd.ttf")) else { return };
        // A machine with nothing installed: only what files bring.
        let fonts = Catalogue::scan(&[]);
        assert!(fonts.face("Site Hand", true, false).is_none(), "nothing to set anything in");
        assert!(fonts.take_in("Site Hand", true, false, "SiteHand-Bold", data.clone()));
        assert!(!fonts.take_in("Site Hand", true, false, "SiteHand-Bold", data), "taken in once");
        let bold = fonts.face("Site Hand", true, false).expect("the file's copy");
        assert_eq!((bold.entry.family.as_str(), bold.entry.bold), ("Site Hand", true));
        assert!(bold.glyph('M').0 != 0, "and it sets text");
        assert!(Arc::ptr_eq(&bold, &fonts.face("Site Hand", false, false).unwrap()), "the nearest face it has for its regular");
        assert!(fonts.only_embedded("Site Hand") && fonts.families() == vec!["Site Hand".to_owned()]);

        // Installed, a face is used as it is, and a file's copy isn't wanted.
        let installed = catalogue();
        if installed.has("Arial") {
            assert!(!installed.take_in("Arial", false, false, "ArialMT", Vec::new()));
        }
    }
}
