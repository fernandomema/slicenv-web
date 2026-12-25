//! Plate thumbnails for sliced packages. The headless engine CLI writes the references to
//! `Metadata/plate_N.png` & co. but no pictures, and the printer / Bambu Handy show the job without a
//! cover. Drawn here with a tiny CPU rasteriser (no GPU needed on the server) from the input 3MF/STL.
use std::io::{Cursor, Read, Write};

use anyhow::{Context, Result};

type V = [f32; 3];

fn sub(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: V, b: V) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V, b: V) -> V {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn norm(a: V) -> V {
    let l = dot(a, a).sqrt().max(1e-9);
    [a[0] / l, a[1] / l, a[2] / l]
}

/// Orthographic view of `positions` (3 vertices per triangle), `top` = straight down.
/// Returns a transparent-background RGBA PNG of `size`x`size`, model framed tightly.
pub fn render(positions: &[[f32; 3]], color: [u8; 3], size: u32, top: bool) -> Option<Vec<u8>> {
    if positions.len() < 3 {
        return None;
    }
    // Camera basis: forward looks at the model, up is +Z (or +Y from the top).
    let (fwd, up) = if top { ([0.0, 0.0, -1.0], [0.0, 1.0, 0.0]) } else { (norm([-1.0, 1.0, -0.9]), [0.0, 0.0, 1.0]) };
    let right = norm(cross(fwd, up));
    let up = cross(right, fwd);
    let proj = |p: V| [dot(p, right), dot(p, up), dot(p, fwd)];
    let pts: Vec<V> = positions.iter().map(|&p| proj(p)).collect();
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for p in &pts {
        for i in 0..2 {
            lo[i] = lo[i].min(p[i]);
            hi[i] = hi[i].max(p[i]);
        }
    }
    let ss = 2u32; // supersampling for smooth edges
    let n = (size * ss) as usize;
    let margin = 0.06;
    let span = (hi[0] - lo[0]).max(hi[1] - lo[1]).max(1e-3) / (1.0 - 2.0 * margin);
    let (cx, cy) = ((lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0);
    let to_px = |p: V| [(p[0] - cx) / span * n as f32 + n as f32 / 2.0, n as f32 / 2.0 - (p[1] - cy) / span * n as f32, p[2]];
    let light = norm([-fwd[0] * 0.8 + right[0] * 0.3 + up[0] * 0.4, -fwd[1] * 0.8 + right[1] * 0.3 + up[1] * 0.4, -fwd[2] * 0.8 + right[2] * 0.3 + up[2] * 0.4]);
    let mut depth = vec![f32::MAX; n * n];
    let mut rgba = vec![[0u8; 4]; n * n];
    for (tri, world) in pts.chunks_exact(3).zip(positions.chunks_exact(3)) {
        let normal = norm(cross(sub(world[1], world[0]), sub(world[2], world[0])));
        // Facing the camera or not, shade by |n.l| so open meshes still look solid.
        let shade = 0.35 + 0.65 * dot(normal, light).abs();
        let c = [(color[0] as f32 * shade) as u8, (color[1] as f32 * shade) as u8, (color[2] as f32 * shade) as u8, 255];
        let [a, b, d] = [to_px(tri[0]), to_px(tri[1]), to_px(tri[2])];
        let area = (b[0] - a[0]) * (d[1] - a[1]) - (b[1] - a[1]) * (d[0] - a[0]);
        if area.abs() < 1e-6 {
            continue;
        }
        let (x0, x1) = (a[0].min(b[0]).min(d[0]).floor().max(0.0) as usize, (a[0].max(b[0]).max(d[0]).ceil() as usize).min(n - 1));
        let (y0, y1) = (a[1].min(b[1]).min(d[1]).floor().max(0.0) as usize, (a[1].max(b[1]).max(d[1]).ceil() as usize).min(n - 1));
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((b[0] - px) * (d[1] - py) - (b[1] - py) * (d[0] - px)) / area;
                let w1 = ((d[0] - px) * (a[1] - py) - (d[1] - py) * (a[0] - px)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let z = w0 * a[2] + w1 * b[2] + w2 * d[2];
                if z < depth[y * n + x] {
                    depth[y * n + x] = z;
                    rgba[y * n + x] = c;
                }
            }
        }
    }
    // Box-filter down (premultiplied by coverage so edges stay clean on the transparent background).
    let s = size as usize;
    let mut out = image::RgbaImage::new(size, size);
    for y in 0..s {
        for x in 0..s {
            let (mut acc, mut cov) = ([0u32; 3], 0u32);
            for j in 0..ss as usize {
                for i in 0..ss as usize {
                    let p = rgba[(y * ss as usize + j) * n + x * ss as usize + i];
                    if p[3] > 0 {
                        cov += 1;
                        for k in 0..3 {
                            acc[k] += p[k] as u32;
                        }
                    }
                }
            }
            if cov > 0 {
                out.put_pixel(x as u32, y as u32, image::Rgba([(acc[0] / cov) as u8, (acc[1] / cov) as u8, (acc[2] / cov) as u8, (cov * 255 / (ss * ss)) as u8]));
            }
        }
    }
    let mut png = Vec::new();
    out.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(png)
}

fn parse_color(hex: &str) -> [u8; 3] {
    let h = hex.trim().trim_start_matches('#');
    u32::from_str_radix(h.get(..6).unwrap_or("00AE42"), 16).map_or([0x00, 0xAE, 0x42], |v| [(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// Adds the five PNGs and their `model_settings.config` references to an engine-made `.gcode.3mf`.
/// `input` is the job's input 3MF; failures leave the package as it is (caller logs).
pub fn add_thumbnails(gcode_3mf: &[u8], input: &[u8], plate: u32, colour: &str) -> Result<Vec<u8>> {
    let plates = viewer::load_model_bytes("input.3mf", input)?;
    let mesh = &plates.iter().find(|p| p.number == plate).or(plates.first()).context("no plates")?.mesh;
    let color = parse_color(colour);
    let iso = render(&mesh.positions, color, 512, false).context("empty model")?;
    let small = render(&mesh.positions, color, 128, false).context("empty model")?;
    let top = render(&mesh.positions, color, 512, true).context("empty model")?;
    let files = [
        (format!("Metadata/plate_{plate}.png"), &iso),
        (format!("Metadata/plate_no_light_{plate}.png"), &iso),
        (format!("Metadata/plate_{plate}_small.png"), &small),
        (format!("Metadata/top_{plate}.png"), &top),
        (format!("Metadata/pick_{plate}.png"), &top),
    ];
    let mut src = zip::ZipArchive::new(Cursor::new(gcode_3mf))?;
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for i in 0..src.len() {
        let entry = src.by_index_raw(i)?;
        let name = entry.name()?.into_owned();
        if files.iter().any(|(n, _)| *n == name) {
            continue;
        }
        if name == "Metadata/model_settings.config" {
            drop(entry);
            let mut text = String::new();
            src.by_name(&name)?.read_to_string(&mut text)?;
            out.start_file(&name, opts)?;
            out.write_all(patch_model_settings(&text, plate).as_bytes())?;
        } else {
            out.raw_copy_file(entry)?;
        }
    }
    for (name, bytes) in &files {
        out.start_file(name.as_str(), opts)?;
        out.write_all(bytes)?;
    }
    Ok(out.finish()?.into_inner())
}

/// Inserts the thumbnail keys after `gcode_file` (once).
fn patch_model_settings(text: &str, plate: u32) -> String {
    if text.contains("key=\"thumbnail_file\"") {
        return text.to_owned();
    }
    let anchor = format!("<metadata key=\"gcode_file\" value=\"Metadata/plate_{plate}.gcode\"/>");
    let extra = format!(
        "\n    <metadata key=\"thumbnail_file\" value=\"Metadata/plate_{plate}.png\"/>\n    <metadata key=\"thumbnail_no_light_file\" value=\"Metadata/plate_no_light_{plate}.png\"/>\n    <metadata key=\"top_file\" value=\"Metadata/top_{plate}.png\"/>\n    <metadata key=\"pick_file\" value=\"Metadata/pick_{plate}.png\"/>"
    );
    text.replacen(&anchor, &format!("{anchor}{extra}"), 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cube_draws_something_and_settings_get_patched() {
        // two triangles of a unit square facing up
        let tri = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0], [0.0, 0.0, 0.0], [10.0, 10.0, 0.0], [0.0, 10.0, 0.0]];
        let png = render(&tri, [0, 174, 66], 64, true).unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        assert!(img.pixels().any(|p| p[3] == 255) && img.pixels().any(|p| p[3] == 0));
        let s = "<metadata key=\"gcode_file\" value=\"Metadata/plate_1.gcode\"/>";
        let patched = patch_model_settings(s, 1);
        assert!(patched.contains("pick_file") && patch_model_settings(&patched, 1) == patched);
    }
}

/// Adds thumbnails to the `out.gcode.3mf` of a `serve_job` result zip; any failure returns it unchanged.
pub fn post_process(result: Vec<u8>, job: &[u8]) -> Vec<u8> {
    let run = || -> Result<Vec<u8>> {
        let read = |zip: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str| -> Result<Vec<u8>> {
            let mut v = Vec::new();
            zip.by_name(name)?.read_to_end(&mut v)?;
            Ok(v)
        };
        let mut jz = zip::ZipArchive::new(Cursor::new(job))?;
        let meta: serde_json::Value = serde_json::from_slice(&read(&mut jz, "job.json")?)?;
        let input = read(&mut jz, "input.3mf")?;
        let colour = meta["filament_colours"][0].as_str().unwrap_or("#00AE42");
        let mut rz = zip::ZipArchive::new(Cursor::new(result.as_slice()))?;
        let package = add_thumbnails(&read(&mut rz, "out.gcode.3mf")?, &input, meta["plate"].as_u64().unwrap_or(1) as u32, colour)?;
        let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for i in 0..rz.len() {
            let entry = rz.by_index_raw(i)?;
            if entry.name()? == "out.gcode.3mf" {
                out.start_file("out.gcode.3mf", opts)?;
                out.write_all(&package)?;
            } else {
                out.raw_copy_file(entry)?;
            }
        }
        Ok(out.finish()?.into_inner())
    };
    run().unwrap_or_else(|e| {
        eprintln!("thumbnails not added: {e:#}");
        result
    })
}
