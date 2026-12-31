//! What a MeshPart's or union's stored collision data (`CSGPHS`, laid out in
//! rustudio-physics/src/csgphs.rs) says about its fidelity.
//!
//! CollisionFidelity and CollisionPrecision are in no file, and Studio 0.751
//! ignores a CollisionFidelity in one: both are read from this data.

use rbx_dom_weak::types::Variant;
use rbx_dom_weak::Instance;

use crate::doc::Document;

const DEFAULT: u32 = 0;
const HULL: u32 = 1;
const BOX: u32 = 2;

/// The geometry type of `Enum.CollisionFidelity.Tunable`.
pub const TUNABLE_TYPE: u8 = 7;

/// Enum.CollisionFidelity by geometry type, which says how the hulls were made.
pub fn fidelity_of(geometry_type: u8) -> Option<u32> {
    Some(match geometry_type {
        0 => BOX,
        1 => HULL,
        // 5: unions made by a running game. 6: a newer way to split a mesh.
        2 | 5 | 6 => DEFAULT,
        // 4: unions made by a running game.
        3 | 4 => 3,
        TUNABLE_TYPE => 4,
        _ => return None,
    })
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..)?.get(..4)?.try_into().ok()?))
}

/// Whether `hulls` (data before version 7) is one hull and nothing else.
fn is_one_hull(hulls: &[u8]) -> bool {
    let end = (|| {
        let bytes = |numbers: u32| (numbers as usize).checked_mul(4);
        let faces = bytes(u32_at(hulls, 40)?)?.checked_add(48)?;
        bytes(u32_at(hulls, faces)?)?.checked_add(faces)?.checked_add(4)
    })();
    end == Some(hulls.len())
}

/// Enum.CollisionFidelity and CollisionPrecision (0 but for Tunable) of `blob`.
fn read(blob: &[u8]) -> Option<(u32, f32)> {
    let rest = blob.strip_prefix(b"CSGPHS")?;
    let (version, rest) = (u32_at(rest, 0)?, &rest[4..]);
    // Before version 7 the hull count told a Hull from a decomposition.
    let by_count = |hulls: &[u8]| if is_one_hull(hulls) { HULL } else { DEFAULT };
    Some(match version {
        0 => (BOX, 0.0),
        3..=5 => (by_count(rest), 0.0),
        6 => (by_count(rest.get(40..)?), 0.0),
        7 => (fidelity_of(*rest.first()?)?, 0.0),
        8 => {
            let geometry_type = *rest.first()?;
            let precision = if geometry_type == TUNABLE_TYPE { *rest.get(1)? } else { 0 };
            (fidelity_of(geometry_type)?, f32::from(precision) / 255.0)
        }
        _ => return None,
    })
}

/// The CollisionFidelity and CollisionPrecision `inst`'s data was made for.
/// Without any data it is a box; None when the data is stored empty.
pub fn stored_fidelity(doc: &Document, inst: &Instance) -> Option<(u32, f32)> {
    let config = match inst.properties.get(&crate::ukey!("PhysicalConfigData")) {
        Some(Variant::SharedString(s)) => Some(s.data()),
        _ => None,
    };
    // Older files: PhysicsData, itself or a key.
    let old = || match inst.properties.get(&crate::ukey!("PhysicsData")) {
        Some(Variant::BinaryString(b)) => Some(b.as_ref()).filter(|b: &&[u8]| !b.is_empty()),
        _ => None,
    };
    let said = match config.filter(|data| !data.is_empty()).or_else(old) {
        Some(key) if key.starts_with(b"CSGK") => crate::mesh::csg_dictionary_blob(doc, key).and_then(|data| read(&data)),
        Some(data) => read(data),
        None if config.is_some() => return None,
        None => None,
    };
    // (Data that can't be read is a box too.)
    Some(said.unwrap_or((BOX, 0.0)))
}
