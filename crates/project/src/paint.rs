//! Multi-colour painting of a 3MF (`paint_color` / `mmu_segmentation` per triangle) for the viewer.
//!
//! Bambu/Prusa store, for every painted triangle, the serialized `TriangleSelector` tree as hex: nibbles are
//! read from the END of the string, low bit first. A nibble is `split_sides | (special_side or state) << 2`;
//! `split_sides == 0` is a leaf whose state is `nibble >> 2` (3 means "state = next nibble + 3"), otherwise the
//! triangle splits into `split_sides + 1` children, stored depth first. State 0 is "not painted" and state `n`
//! is filament `n`. The renderer draws one mesh per state, each with its filament colour.
//!
//! shortcut: the child layout for 1 and 2 split sides follows PrusaSlicer's `perform_split` from memory (the
//! 4-way split, which is what this format uses at the root, is exact); a wrong guess only misplaces the colours
//! of the few tiny triangles at those nodes. Upgrade by checking against a Bambu Studio render.
use glam::DVec3;
use crate::IndexedMesh;
use std::collections::BTreeMap;

const KEYS: [&str; 2] = ["paint_color", "mmu_segmentation"];

fn paint_of(attrs: &crate::Config) -> Option<&str> {
    attrs.iter().find(|(k, _)| KEYS.iter().any(|name| k.ends_with(name))).map(|(_, v)| v.as_str())
}

pub fn has_paint(mesh: &IndexedMesh) -> bool {
    mesh.triangle_attributes.values().any(|a| paint_of(a).is_some())
}

type Tri = [DVec3; 3];

fn mid(a: DVec3, b: DVec3) -> DVec3 {
    (a + b) * 0.5
}

/// Children of `t` for `sides` split sides, with `special` the rotation start.
fn children(t: Tri, sides: u32, special: usize) -> Vec<Tri> {
    let r = [t[special % 3], t[(special + 1) % 3], t[(special + 2) % 3]];
    match sides {
        1 => {
            let n = mid(r[0], r[1]);
            vec![[r[0], n, r[2]], [n, r[1], r[2]]]
        }
        2 => {
            // The two split sides are the rotated sides 2 and 0 (see the shortcut note).
            let r = [r[2], r[0], r[1]];
            let (a, b) = (mid(r[0], r[1]), mid(r[1], r[2]));
            vec![[r[0], a, r[2]], [a, r[1], b], [a, b, r[2]]]
        }
        _ => {
            let (a, b, c) = (mid(r[0], r[1]), mid(r[1], r[2]), mid(r[2], r[0]));
            vec![[r[0], a, c], [a, r[1], b], [b, r[2], c], [a, b, c]]
        }
    }
}

struct Bits<'a> {
    hex: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn nibble(&mut self) -> Option<u32> {
        let c = *self.hex.get(self.hex.len().checked_sub(self.pos + 1)?)?;
        self.pos += 1;
        (c as char).to_digit(16)
    }
}

fn walk(bits: &mut Bits, tri: Tri, depth: u32, out: &mut Vec<(u32, Tri)>) -> Option<()> {
    let code = bits.nibble()?;
    let sides = code & 3;
    if sides == 0 {
        let mut state = code >> 2;
        if state == 3 {
            state = bits.nibble()? + 3;
        }
        out.push((state, tri));
        return Some(());
    }
    // A corrupt string must not recurse forever.
    if depth > 16 {
        return None;
    }
    for child in children(tri, sides, (code >> 2) as usize) {
        walk(bits, child, depth + 1, out)?;
    }
    Some(())
}

/// One mesh per paint state (0 = unpainted). `None` when nothing is painted.
pub fn split_by_state(mesh: &IndexedMesh) -> Option<BTreeMap<u32, IndexedMesh>> {
    if !has_paint(mesh) {
        return None;
    }
    let mut parts: BTreeMap<u32, IndexedMesh> = BTreeMap::new();
    let mut push = |state: u32, t: Tri| {
        let part = parts.entry(state).or_default();
        let base = part.positions.len() as u32;
        part.positions.extend(t.iter().map(|p| p.to_array()));
        part.triangles.push([base, base + 1, base + 2]);
    };
    for (i, tri) in mesh.triangles.iter().enumerate() {
        let t: Tri = tri.map(|v| mesh.positions.get(v as usize).map_or(DVec3::ZERO, |p| DVec3::from_array(*p)));
        let leaves = mesh.triangle_attributes.get(&i).and_then(paint_of).and_then(|hex| {
            let mut leaves = Vec::new();
            walk(&mut Bits { hex: hex.as_bytes(), pos: 0 }, t, 0, &mut leaves).map(|_| leaves)
        });
        match leaves {
            Some(leaves) => leaves.into_iter().for_each(|(s, t)| push(s, t)),
            None => push(0, t),
        }
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(m: &IndexedMesh) -> f64 {
        m.triangles
            .iter()
            .map(|t| {
                let p = |i: usize| DVec3::from_array(m.positions[t[i] as usize]);
                (p(1) - p(0)).cross(p(2) - p(0)).length() / 2.0
            })
            .sum()
    }

    fn mesh(attr: Option<&str>) -> IndexedMesh {
        let mut m = IndexedMesh { positions: vec![[0., 0., 0.], [4., 0., 0.], [0., 4., 0.]], triangles: vec![[0, 1, 2]], ..Default::default() };
        if let Some(a) = attr {
            m.triangle_attributes.insert(0, crate::Config::from([("paint_color".into(), a.into())]));
        }
        m
    }

    #[test]
    fn leaves_use_the_nibble_state() {
        // "8" = leaf state 2; "2C" = extended leaf, state 5 (read from the end: C, then 2).
        assert_eq!(split_by_state(&mesh(Some("8"))).unwrap().keys().copied().collect::<Vec<_>>(), [2]);
        assert_eq!(split_by_state(&mesh(Some("2C"))).unwrap().keys().copied().collect::<Vec<_>>(), [5]);
        assert!(split_by_state(&mesh(None)).is_none());
    }

    #[test]
    fn splits_tile_the_triangle() {
        // 4-way split (nibble 3) with leaves 8, 8, 4 (state 1), 0 (unpainted); children are read last-nibble first.
        let parts = split_by_state(&mesh(Some("04883"))).unwrap();
        assert_eq!(parts.keys().copied().collect::<Vec<_>>(), [0, 1, 2]);
        assert!((parts.values().map(area).sum::<f64>() - 8.0).abs() < 1e-9);
        assert!((area(&parts[&2]) - 4.0).abs() < 1e-9);
        // 1- and 2-sided splits (nibbles 5 and 6) also tile it.
        for code in ["445", "4446", "0446"] {
            let parts = split_by_state(&mesh(Some(code))).unwrap();
            assert!((parts.values().map(area).sum::<f64>() - 8.0).abs() < 1e-9, "{code}");
        }
    }

    #[test]
    fn corrupt_strings_do_not_panic() {
        assert!(split_by_state(&mesh(Some("xyz"))).is_some());
        assert!(split_by_state(&mesh(Some("33333333333333333333"))).is_some());
    }
}
