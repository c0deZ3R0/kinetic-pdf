//! Z order in /KPDF - a markup's place in its layer, written and read back exactly.
//!
//! The model keeps a sparse integer rank (`markup_model::ZOrder`). Older files
//! hold only `/Z`, a 32-bit real; lopdf writes a whole-number real without a
//! point, so an old `/Z 3` reads back as an integer and still means the real 3.
//!
//! - `/ZOrder` holds the rank exactly: an integer while it fits 32 bits (PDFium
//!   wraps or zeroes larger integers when it rewrites a page it loaded), else
//!   decimal text.
//! - `/Z` is still written, as `companion(rank)`: the largest f32 at or below
//!   the rank under `legacy`, kept below 2^31 so lopdf and PDFium keep it as
//!   is. Older readers stack by it in the same order; for multiples of 1024 up
//!   to about 1.4e12 it maps back to the rank exactly.
//! - `legacy` maps every finite f32 exactly and monotonically onto sparse i64
//!   (sign and magnitude bits, shifted 10; both zeros map to 0). Old files,
//!   reading and `append_stacked` all use it, so an older version's edits mix
//!   with ours in one consistent order.
//! - `/ZOrder` wins while `/Z` is its companion, including a tiny real
//!   rounded to zero on rewrite. An older version keeps `/ZOrder` as an unknown key but writes
//!   its own `/Z` when it restacks; then `/Z` wins.
//!
//! PATH: crates/pdf-io/src/zorder.rs
//! CONSUMED BY: pdf-io `read` (markup extras) and `write` (/KPDF and `append_stacked`)

use markup_model::ZOrder;
use pdf_content::lopdf::{Dictionary, Document, Object};

use crate::values::{read_text, resolve, text};

/// The exact rank.
pub const KEY: &[u8] = b"ZOrder";
/// The 32-bit real older versions read and write.
pub const LEGACY_KEY: &[u8] = b"Z";
/// The largest companion magnitude: the largest f32 below 2^31, which lopdf
/// writes as an integer PDFium keeps and lopdf parses back.
const CAP_BITS: u32 = 0x4EFF_FFFF;

/// Where an old real `z` stacks as a rank. Exact and strictly monotonic over
/// finite values; 0 and -0 give 0. Non-finite values, which no file can hold,
/// give 0.
pub fn legacy(z: f32) -> i64 {
    ZOrder::from_legacy(f64::from(z)).0
}

/// The `/Z` written beside `rank`: the largest f32 `c` with
/// `legacy(c) <= rank`, held within ±(2^31 - 128). Monotonic in `rank`.
pub fn companion(rank: i64) -> f32 {
    let magnitude = rank.unsigned_abs();
    let step = ZOrder::STRIDE as u64;
    // Floor for both signs: down for positives, away from zero for negatives.
    let bits = if rank >= 0 { magnitude / step } else { magnitude.div_ceil(step) };
    let value = f32::from_bits(bits.min(u64::from(CAP_BITS)) as u32);
    if rank < 0 { -value } else { value }
}

/// `/Z` as an older version wrote it, if it is a number.
fn legacy_z(doc: &Document, kpdf: &Dictionary) -> Option<f32> {
    match resolve(doc, kpdf.get(LEGACY_KEY).ok()?)? {
        // A whole-number real, written without a point; exact as f32.
        Object::Integer(i) => Some(*i as f32),
        Object::Real(r) => Some(*r),
        _ => None,
    }
}

/// `/ZOrder`, if it holds a rank.
fn exact(doc: &Document, kpdf: &Dictionary) -> Option<i64> {
    match resolve(doc, kpdf.get(KEY).ok()?)? {
        Object::Integer(i) => Some(*i),
        Object::String(..) => read_text(doc, kpdf, KEY)?.trim().parse().ok(),
        _ => None,
    }
}

/// A /KPDF dictionary's rank: `/ZOrder` while `/Z` still agrees with it,
/// otherwise `/Z` through `legacy`, otherwise 0.
pub fn read(doc: &Document, kpdf: &Dictionary) -> ZOrder {
    let z = legacy_z(doc, kpdf);
    if let Some(rank) = exact(doc, kpdf) {
        let expected = companion(rank);
        // PDF writers may round a subnormal /Z to an explicit zero. Older
        // Kinetic versions instead remove /Z when moving to zero.
        if z.unwrap_or_default() == expected || (z == Some(0.0) && expected.is_subnormal()) {
            return ZOrder(rank);
        }
    }
    ZOrder(legacy(z.unwrap_or_default()))
}

/// Writes `z` into /KPDF, replacing what was there. A rank of 0 writes
/// neither key, as before.
pub fn write(kpdf: &mut Dictionary, z: &ZOrder) {
    kpdf.remove(KEY);
    kpdf.remove(LEGACY_KEY);
    let rank = z.0;
    if rank == 0 {
        return;
    }
    let old = companion(rank);
    if old != 0.0 {
        kpdf.set(LEGACY_KEY, Object::Real(old));
    }
    let exact = match i32::try_from(rank) {
        Ok(small) => Object::Integer(i64::from(small)),
        Err(_) => text(&rank.to_string()),
    };
    kpdf.set(KEY, exact);
}

/// Whether `key` is one `write` owns, so a kept unknown entry never restores it.
pub fn owns(key: &[u8]) -> bool {
    key == KEY || key == LEGACY_KEY
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(rank: i64) -> ZOrder {
        let mut kpdf = Dictionary::new();
        write(&mut kpdf, &ZOrder(rank));
        let mut doc = Document::with_version("1.7");
        let id = doc.add_object(kpdf);
        let mut bytes = Vec::new();
        doc.trailer.set("Root", id);
        doc.save_to(&mut bytes).unwrap();
        let doc = Document::load_mem(&bytes).unwrap();
        read(&doc, doc.get_dictionary(id).unwrap())
    }

    #[test]
    fn legacy_reals_map_exactly_and_in_order() {
        assert_eq!(legacy(0.0), 0);
        assert_eq!(legacy(-0.0), 0);
        let mut values = vec![f32::MIN, -1e30, -3.5, -1.0, -f32::MIN_POSITIVE, -1e-45, 0.0, 1e-45, f32::MIN_POSITIVE, 0.1, 0.5, 1.0, 1.5, 3.0, 1e9, 3e9, f32::MAX];
        values.sort_by(f32::total_cmp);
        let ranks: Vec<i64> = values.iter().map(|&v| legacy(v)).collect();
        assert!(ranks.windows(2).all(|w| w[0] < w[1]), "{ranks:?}");
        assert!(ranks.iter().all(|r| r % 1024 == 0));
        // Neighbouring reals stay apart.
        assert_eq!(legacy(f32::from_bits(1.0f32.to_bits() + 1)) - legacy(1.0), 1024);
    }

    #[test]
    fn companions_are_monotonic_and_exact_on_the_stride() {
        for rank in [-5 * 1024, -1024, 0, 1024, 2048, 1 << 30, (1 << 31) - 1024] {
            assert_eq!(legacy(companion(rank)), rank, "{rank}");
        }
        let ranks = [i64::MIN, -(1 << 53) - 1, -2049, -2048, -1, 0, 1, 1023, 1024, 1536, 1 << 31, (1 << 53) + 1, i64::MAX];
        let companions: Vec<f32> = ranks.iter().map(|&r| companion(r)).collect();
        assert!(companions.windows(2).all(|w| w[0] <= w[1]), "{companions:?}");
        for &r in &ranks {
            let cap = legacy(f32::from_bits(CAP_BITS));
            let floor = legacy(companion(r));
            assert!((0..ZOrder::STRIDE).contains(&(r.clamp(-cap, cap) - floor)), "clamped floor of {r}");
            assert!(companion(r).abs() < 2_147_483_648.0);
        }
    }

    #[test]
    fn ranks_survive_lopdf_exactly() {
        for rank in [0, 1, -1, 1023, 1024, 1536, -1536, 5 * 1024, i32::MAX.into(), i64::from(i32::MAX) + 1, i32::MIN.into(), (1 << 53) + 1, -(1 << 53) - 1, i64::MAX, i64::MIN] {
            assert_eq!(parsed(rank), ZOrder(rank), "{rank}");
        }
    }

    #[test]
    fn an_older_writers_z_wins_over_a_stale_rank() {
        let doc = Document::with_version("1.7");
        let mut kpdf = Dictionary::new();
        write(&mut kpdf, &ZOrder(1536));
        assert_eq!(read(&doc, &kpdf), ZOrder(1536));
        // Brought to the front by a version that knew only /Z.
        kpdf.set(LEGACY_KEY, Object::Real(1.0));
        assert_eq!(read(&doc, &kpdf), ZOrder(legacy(1.0)));
        // Sent back to 0, which it writes by leaving /Z out.
        write(&mut kpdf, &ZOrder(5 * 1024));
        kpdf.remove(LEGACY_KEY);
        assert_eq!(read(&doc, &kpdf), ZOrder(0));
        // And an integer /Z is the whole-number real it was written from.
        let mut old = Dictionary::new();
        old.set(LEGACY_KEY, Object::Integer(3));
        assert_eq!(read(&doc, &old), ZOrder(legacy(3.0)));
    }
}
