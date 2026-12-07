//! Converts every flag in the base game and its DLC archives to PNG and writes
//! the sorted `index.txt` the app embeds, then the ideology and ironman icons
//! shown in the corner of a flag. Run from the repository root:
//!
//!     cargo run --release -p export-flags -- "<game folder>" docs

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(game), Some(out)) = (args.first(), args.get(1)) else {
        eprintln!("usage: export-flags <game folder> <docs folder>");
        std::process::exit(2);
    };
    let (game, out) = (Path::new(game), Path::new(out));
    let result =
        export(game, &out.join("flags/vanilla")).and_then(|n| Ok((n, export_icons(game, &out.join("icons"))?)));
    match result {
        Ok((flags, icons)) => println!("exported {flags} flags and {icons} icons"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// Saved name, then the texture in the game folder. The app knows these names.
const ICONS: [(&str, &str); 6] = [
    ("fascism", "gfx/interface/ideologies/fascism_group.dds"),
    ("democratic", "gfx/interface/ideologies/democratic_group.dds"),
    ("communism", "gfx/interface/ideologies/communism_group.dds"),
    ("neutrality", "gfx/interface/ideologies/neutrality_group.dds"),
    ("anarchism", "gfx/interface/ideologies/anarchism.dds"),
    ("ironman", "gfx/interface/ironman_icon.dds"),
];

fn export_icons(game_dir: &Path, out_dir: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    for (name, file) in ICONS {
        let bytes = std::fs::read(game_dir.join(file)).map_err(|e| format!("{file}: {e}"))?;
        let img = decode_dds(&bytes).ok_or_else(|| format!("{file}: not an uncompressed 32-bit DDS"))?;
        // Discord crops the corner image to a circle, so it goes on a square canvas.
        let side = img.width().max(img.height());
        let mut square = image::RgbaImage::new(side, side);
        let (x, y) = ((side - img.width()) / 2, (side - img.height()) / 2);
        image::imageops::overlay(&mut square, &img, x.into(), y.into());
        square.save(out_dir.join(format!("{name}.png"))).map_err(|e| e.to_string())?;
    }
    Ok(ICONS.len())
}

/// The game's interface icons are plain 32-bit BGRA DDS files, top row first.
fn decode_dds(b: &[u8]) -> Option<image::RgbaImage> {
    let u32_at = |i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?));
    if b.get(..4)? != b"DDS " || u32_at(88)? != 32 || u32_at(92)? != 0x00ff_0000 || u32_at(104)? != 0xff00_0000 {
        return None;
    }
    let (h, w) = (u32_at(12)?, u32_at(16)?);
    let pixels = b.get(128..128 + (w * h * 4) as usize)?;
    let rgba = pixels.as_chunks::<4>().0.iter().flat_map(|&[b, g, r, a]| [r, g, b, a]).collect();
    image::RgbaImage::from_raw(w, h, rgba)
}

fn export(game_dir: &Path, out_dir: &Path) -> Result<usize, String> {
    use std::fs;
    use std::io::Read;

    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let mut names = Vec::new();
    let mut convert = |name: &str, bytes: &[u8]| {
        let stem = name.trim_end_matches(".tga");
        match image::load_from_memory_with_format(bytes, image::ImageFormat::Tga) {
            Ok(img) => {
                if img.save(out_dir.join(format!("{stem}.png"))).is_ok() {
                    names.push(stem.to_string());
                }
            }
            Err(e) => eprintln!("skipped {name}: {e}"),
        }
    };

    // DLC archives first, so loose files in the base game win for the same name.
    let mut zips = Vec::new();
    collect_zips(&game_dir.join("dlc"), &mut zips);
    for z in zips {
        let Ok(f) = fs::File::open(&z) else { continue };
        let Ok(mut archive) = zip::ZipArchive::new(f) else { continue };
        for i in 0..archive.len() {
            let Ok(mut entry) = archive.by_index(i) else { continue };
            let Ok(path) = entry.name().map(|n| n.to_string()) else { continue };
            let Some(name) = path.strip_prefix("gfx/flags/") else { continue };
            if name.contains('/') || !name.ends_with(".tga") {
                continue;
            }
            let mut bytes = Vec::new();
            if entry.read_to_end(&mut bytes).is_ok() {
                convert(name, &bytes);
            }
        }
    }
    for e in fs::read_dir(game_dir.join("gfx/flags")).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.ends_with(".tga")
            && let Ok(bytes) = fs::read(e.path())
        {
            convert(&name, &bytes);
        }
    }

    names.sort();
    names.dedup();
    fs::write(out_dir.join("index.txt"), names.join("\n") + "\n").map_err(|e| e.to_string())?;
    Ok(names.len())
}

fn collect_zips(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_zips(&p, out);
        } else if p.extension().is_some_and(|x| x == "zip") {
            out.push(p);
        }
    }
}
