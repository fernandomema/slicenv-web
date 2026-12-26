//! Filament -> AMS slot matching for "Send to printer": by real colour (CIELAB distance) and material,
//! as one global assignment (each slot used once while there are free ones).

pub type Rgb = [u8; 3];

#[derive(Clone, Debug, PartialEq)]
pub struct Want {
    pub kind: String,
    pub rgb: Option<Rgb>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Have {
    /// Empty material = empty tray.
    pub kind: String,
    pub rgb: Option<Rgb>,
    /// Percent left, when the printer reports it.
    pub remain: Option<u8>,
    pub external: bool,
}

/// How well a slot suits a filament (what the dialog shows next to each row).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    Good,
    /// Same material, noticeably different colour (the distance).
    Colour(f32),
    /// Different material (e.g. PLA project on an ABS spool).
    Material,
    /// Empty tray.
    Empty,
}

/// Above this CIE76 distance two colours look clearly different.
pub const NOTICEABLE: f32 = 15.0;

fn lab(c: Rgb) -> [f32; 3] {
    let lin = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (lin(c[0]), lin(c[1]), lin(c[2]));
    let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
    let f = |t: f32| if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// CIE76 colour difference (Euclidean distance in CIELAB).
pub fn delta_e(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (lab(a), lab(b));
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn same_kind(a: &str, b: &str) -> bool {
    a.is_empty() || b.is_empty() || a.eq_ignore_ascii_case(b)
}

pub fn fit(want: &Want, have: &Have) -> Fit {
    if have.kind.is_empty() && !have.external {
        return Fit::Empty;
    }
    if !same_kind(&want.kind, &have.kind) {
        return Fit::Material;
    }
    match (want.rgb, have.rgb) {
        (Some(a), Some(b)) => {
            let d = delta_e(a, b);
            if d > NOTICEABLE { Fit::Colour(d) } else { Fit::Good }
        }
        _ => Fit::Good,
    }
}

/// Plain colour name (English key) for messages like "the slot is brown, the filament grey".
pub fn colour_name(c: Rgb) -> &'static str {
    let (r, g, b) = (f32::from(c[0]) / 255.0, f32::from(c[1]) / 255.0, f32::from(c[2]) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (v, d) = (max, max - min);
    let sat = if max == 0.0 { 0.0 } else { d / max };
    if v < 0.18 {
        return "black";
    }
    if sat < 0.14 {
        return if v > 0.88 { "white" } else { "grey" };
    }
    let h = if max == r { ((g - b) / d).rem_euclid(6.0) } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 } * 60.0;
    match h {
        h if !(15.0..345.0).contains(&h) => if v < 0.6 { "brown" } else { "red" },
        h if h < 40.0 => if v < 0.7 { "brown" } else { "orange" },
        h if h < 70.0 => if v < 0.55 { "brown" } else { "yellow" },
        h if h < 165.0 => "green",
        h if h < 200.0 => "cyan",
        h if h < 260.0 => "blue",
        h if h < 300.0 => "purple",
        _ => "pink",
    }
}

const FORBIDDEN: i64 = 1_000_000;
const REPEAT: i64 = 50_000;

/// Cost in hundredths of a CIELAB unit.
fn cost(want: &Want, have: &Have) -> i64 {
    if have.kind.is_empty() && !have.external {
        return FORBIDDEN;
    }
    let mut c = match (want.rgb, have.rgb) {
        (Some(a), Some(b)) => (delta_e(a, b) * 100.0) as i64,
        _ => 2500,
    };
    if !same_kind(&want.kind, &have.kind) {
        c += 20_000;
    }
    // The external spool only when nothing else fits; with equal colours, more material wins.
    if have.external {
        c += 8_000;
    }
    c - i64::from(have.remain.unwrap_or(0)) / 10
}

/// For each wanted filament the index of the slot to use (`None` only when there is no usable slot).
/// `fixed[i] = Some(slot)` keeps a choice the person made by hand; the others are matched around it.
pub fn assign(wants: &[Want], haves: &[Have], fixed: &[Option<usize>]) -> Vec<Option<usize>> {
    let n = wants.len();
    let mut out: Vec<Option<usize>> = (0..n).map(|i| fixed.get(i).copied().flatten().filter(|s| *s < haves.len())).collect();
    let taken: Vec<usize> = out.iter().flatten().copied().collect();
    let free: Vec<usize> = (0..n).filter(|i| out[*i].is_none()).collect();
    if free.is_empty() || haves.is_empty() {
        return out;
    }
    // Columns: every slot, repeated enough times to give each free filament one; reuse is penalised.
    let copies = free.len().div_ceil(haves.len()).max(1);
    let cols: Vec<(usize, i64)> = (0..copies)
        .flat_map(|k| (0..haves.len()).map(move |s| (s, if k == 0 { 0 } else { REPEAT * k as i64 })))
        .map(|(s, extra)| (s, extra + if taken.contains(&s) { REPEAT } else { 0 }))
        .collect();
    let matrix: Vec<Vec<i64>> = free.iter().map(|&i| cols.iter().map(|&(s, extra)| cost(&wants[i], &haves[s]) + extra).collect()).collect();
    for (row, col) in hungarian(&matrix).into_iter().enumerate() {
        let slot = cols[col].0;
        out[free[row]] = (cost(&wants[free[row]], &haves[slot]) < FORBIDDEN).then_some(slot);
    }
    out
}

/// Minimum-cost assignment of every row to a distinct column (rows <= columns).
fn hungarian(a: &[Vec<i64>]) -> Vec<usize> {
    let (n, m) = (a.len(), a[0].len());
    let inf = i64::MAX / 4;
    let (mut u, mut v) = (vec![0i64; n + 1], vec![0i64; m + 1]);
    let (mut p, mut way) = (vec![0usize; m + 1], vec![0usize; m + 1]);
    for i in 1..=n {
        p[0] = i;
        let mut j0 = 0;
        let mut minv = vec![inf; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[j0] = true;
            let (i0, mut delta, mut j1) = (p[j0], inf, 0);
            for j in 1..=m {
                if !used[j] {
                    let cur = a[i0 - 1][j - 1] - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            for j in 0..=m {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }
    let mut res = vec![0; n];
    for j in 1..=m {
        if p[j] != 0 {
            res[p[j] - 1] = j - 1;
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(kind: &str, c: Rgb) -> Want {
        Want { kind: kind.into(), rgb: Some(c) }
    }
    fn have(kind: &str, c: Rgb, remain: Option<u8>) -> Have {
        Have { kind: kind.into(), rgb: (!kind.is_empty()).then_some(c), remain, external: false }
    }
    const GREY: Rgb = [0x8E, 0x90, 0x89];
    const BROWN: Rgb = [0x6F, 0x50, 0x34];

    fn captured_ams() -> Vec<Have> {
        vec![
            have("PLA", [0x6E, 0x4F, 0x33], Some(80)),
            have("PLA", [0x8D, 0x8F, 0x88], Some(60)),
            have("PLA", [0xF4, 0xC4, 0x30], Some(90)),
            have("PLA", [0, 0, 0], Some(50)),
            Have { kind: String::new(), rgb: None, remain: None, external: true },
        ]
    }

    #[test]
    fn the_reported_case_matches_by_colour() {
        let r = assign(&[want("PLA", GREY), want("PLA", BROWN)], &captured_ams(), &[]);
        assert_eq!(r, [Some(1), Some(0)]);
    }

    #[test]
    fn material_must_match_when_possible() {
        let haves = vec![have("ABS", GREY, None), have("PLA", [0x20, 0x20, 0x20], None)];
        assert_eq!(assign(&[want("PLA", GREY)], &haves, &[]), [Some(1)]);
        // Nothing of that material: the closest colour is still offered, flagged as a material mismatch.
        let only_abs = vec![have("ABS", GREY, None)];
        let r = assign(&[want("PLA", GREY)], &only_abs, &[]);
        assert_eq!(r, [Some(0)]);
        assert_eq!(fit(&want("PLA", GREY), &only_abs[0]), Fit::Material);
    }

    #[test]
    fn more_filaments_than_slots_reuse_the_best_slot() {
        let haves = vec![have("PLA", GREY, None), have("PLA", BROWN, None)];
        let r = assign(&[want("PLA", GREY), want("PLA", BROWN), want("PLA", [0x90, 0x90, 0x90])], &haves, &[]);
        assert_eq!((r[0], r[1]), (Some(0), Some(1)));
        assert_eq!(r[2], Some(0));
    }

    #[test]
    fn empty_trays_are_never_picked_and_external_is_the_last_resort() {
        let haves = vec![have("", GREY, None), Have { kind: "PLA".into(), rgb: Some([0, 0, 0]), remain: None, external: true }];
        assert_eq!(assign(&[want("PLA", GREY)], &haves, &[]), [Some(1)]);
        let only_empty = vec![have("", GREY, None)];
        assert_eq!(assign(&[want("PLA", GREY)], &only_empty, &[]), [None]);
        assert_eq!(fit(&want("PLA", GREY), &only_empty[0]), Fit::Empty);
        // An AMS slot with a near colour beats the external spool with the exact one.
        let mix = vec![have("PLA", [0x90, 0x90, 0x8A], None), Have { kind: "PLA".into(), rgb: Some(GREY), remain: None, external: true }];
        assert_eq!(assign(&[want("PLA", GREY)], &mix, &[]), [Some(0)]);
    }

    #[test]
    fn same_colour_in_two_slots_takes_the_fuller_spool() {
        let haves = vec![have("PLA", GREY, Some(10)), have("PLA", GREY, Some(95))];
        assert_eq!(assign(&[want("PLA", GREY)], &haves, &[]), [Some(1)]);
    }

    #[test]
    fn manual_choices_are_kept_and_others_matched_around_them() {
        let r = assign(&[want("PLA", GREY), want("PLA", BROWN)], &captured_ams(), &[Some(0), None]);
        assert_eq!(r[0], Some(0));
        assert_ne!(r[1], Some(0));
    }

    #[test]
    fn colour_names() {
        assert_eq!(colour_name(GREY), "grey");
        assert_eq!(colour_name(BROWN), "brown");
        assert_eq!(colour_name([0, 0, 0]), "black");
        assert_eq!(colour_name([255, 255, 255]), "white");
        assert_eq!(colour_name([0xF4, 0xC4, 0x30]), "yellow");
        assert_eq!(colour_name([255, 0, 0]), "red");
        assert_eq!(colour_name([0, 0, 255]), "blue");
    }

    #[test]
    fn fit_levels() {
        assert_eq!(fit(&want("PLA", GREY), &have("PLA", [0x8D, 0x8F, 0x88], None)), Fit::Good);
        assert!(matches!(fit(&want("PLA", GREY), &have("PLA", BROWN, None)), Fit::Colour(d) if d > NOTICEABLE));
        assert!(delta_e(GREY, BROWN) > 25.0);
    }
}
