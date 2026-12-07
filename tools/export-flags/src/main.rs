//! Converts every flag in the base game and its DLC archives to PNG and writes
//! the sorted `index.txt` the app embeds. Run from the repository root:
//!
//!     cargo run --release -p export-flags -- "<game folder>" docs/flags/vanilla

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(game), Some(out)) = (args.first(), args.get(1)) else {
        eprintln!("usage: export-flags <game folder> <output folder>");
        std::process::exit(2);
    };
    match export(Path::new(game), Path::new(out)) {
        Ok(n) => println!("exported {n} flags"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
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
