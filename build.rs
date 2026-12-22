use std::env;
use std::fs::File;
use std::io::{BufWriter, Cursor, Write};
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let ico_path = out_dir.join("ha-pc-companion.ico");

    write_multi_size_ico(&ico_path).expect("failed to generate ha-pc-companion.ico");

    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_path.to_str().expect("ico path utf8"));
    res.set("ProductName", "Home Assistant Companion");
    res.set("FileDescription", "Home Assistant Companion");
    res.set("CompanyName", "Custom Rust Companion");
    res.set("OriginalFilename", "ha-pc-companion.exe");
    res.compile().expect("failed to compile Windows PE resources");
}

/// Writes a crisp multi-resolution (16, 32, 48, 64, 256 px) PNG-compressed Windows .ico file.
fn write_multi_size_ico(path: &PathBuf) -> std::io::Result<()> {
    let sizes: &[u32] = &[16, 32, 48, 64, 256];
    let mut png_blobs: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());

    for &sz in sizes {
        let rgba = render_ha_house_rgba(sz);
        let mut buf = Cursor::new(Vec::new());
        {
            let mut enc = png::Encoder::new(&mut buf, sz, sz);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("png header");
            writer.write_image_data(&rgba).expect("png data");
        }
        png_blobs.push((sz, buf.into_inner()));
    }

    let file = File::create(path)?;
    let mut w = BufWriter::new(file);

    // ICONDIR header (6 bytes): reserved=0, type=1 (ICO), count=N
    w.write_all(&0u16.to_le_bytes())?;
    w.write_all(&1u16.to_le_bytes())?;
    w.write_all(&(png_blobs.len() as u16).to_le_bytes())?;

    let mut data_offset: u32 = 6 + (16 * png_blobs.len() as u32);
    for (sz, blob) in &png_blobs {
        let dim_byte: u8 = if *sz >= 256 { 0 } else { *sz as u8 };
        w.write_all(&[dim_byte, dim_byte, 0, 0])?; // width, height, palette=0, reserved=0
        w.write_all(&1u16.to_le_bytes())?; // color planes = 1
        w.write_all(&32u16.to_le_bytes())?; // 32 bpp
        w.write_all(&(blob.len() as u32).to_le_bytes())?;
        w.write_all(&data_offset.to_le_bytes())?;
        data_offset += blob.len() as u32;
    }

    for (_, blob) in &png_blobs {
        w.write_all(blob)?;
    }

    w.flush()
}

fn render_ha_house_rgba(size: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;

    let pad = 0.06 * s;
    let radius = 0.22 * s;
    let min_c = pad + radius;
    let max_c = s - pad - radius;

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;

            // Signed distance to rounded rectangle for smooth anti-aliased edges
            let dx = if fx < min_c {
                min_c - fx
            } else if fx > max_c {
                fx - max_c
            } else {
                0.0
            };
            let dy = if fy < min_c {
                min_c - fy
            } else if fy > max_c {
                fy - max_c
            } else {
                0.0
            };
            let dist = (dx * dx + dy * dy).sqrt() - radius;

            let bg_alpha = (0.5 - dist).clamp(0.0, 1.0);
            if bg_alpha <= 0.0 {
                continue;
            }

            // Normalized coordinates [0..1]
            let nx = fx / s;
            let ny = fy / s;

            // White house silhouette (roof triangle + body + chimney, minus door cutout)
            let in_roof = ny >= 0.22 && ny <= 0.50 && (nx - 0.5).abs() <= (ny - 0.20) * 0.98;
            let in_chimney = (0.62..=0.71).contains(&nx) && (0.26..=0.44).contains(&ny);
            let in_body = (0.27..=0.73).contains(&nx) && (0.49..=0.76).contains(&ny);
            let in_door = (0.43..=0.57).contains(&nx) && (0.58..=0.77).contains(&ny);

            let is_house = (in_roof || in_chimney || in_body) && !in_door;

            let (r, g, b) = if is_house {
                (255u8, 255u8, 255u8)
            } else {
                (24u8, 188u8, 242u8) // Home Assistant cyan-blue (#18BCF2)
            };

            let idx = ((y * size + x) * 4) as usize;
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = (bg_alpha * 255.0).round() as u8;
        }
    }

    rgba
}
