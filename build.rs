//! Windows only: builds the executable's resources (manifest, version
//! information, icon) as a `.res` file and hands it to the linker, which
//! takes `.res` files directly. Writing the format here avoids needing the
//! SDK's resource compiler or another crate.

#[path = "src/icon.rs"]
#[allow(dead_code)]
mod icon;

use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
const EN_US: u16 = 0x0409;
const ICON_SIZES: [u32; 6] = [16, 20, 24, 32, 48, 64];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon.rs");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os != "windows" || env != "msvc" {
        return;
    }

    let mut res = Vec::new();
    // A .res file starts with an empty entry.
    entry(&mut res, 0, 0, 0, &[]);
    entry(&mut res, RT_MANIFEST, 1, EN_US, MANIFEST.as_bytes());
    entry(&mut res, RT_VERSION, 1, EN_US, &version_info());
    let mut group = Vec::new();
    group.extend(0u16.to_le_bytes());
    group.extend(1u16.to_le_bytes());
    group.extend((ICON_SIZES.len() as u16).to_le_bytes());
    for (i, &size) in ICON_SIZES.iter().enumerate() {
        let image = icon_image(size);
        let id = i as u16 + 1;
        group.extend([size as u8, size as u8, 0, 0]);
        group.extend(1u16.to_le_bytes());
        group.extend(32u16.to_le_bytes());
        group.extend((image.len() as u32).to_le_bytes());
        group.extend(id.to_le_bytes());
        entry(&mut res, RT_ICON, id, EN_US, &image);
    }
    entry(&mut res, RT_GROUP_ICON, 1, EN_US, &group);

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("hoi4-presence.res");
    std::fs::write(&out, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", out.display());
    // The app brings its own manifest.
    println!("cargo:rustc-link-arg-bins=/MANIFEST:NO");
    // DLLs that system DLLs load on the app's behalf come from System32 only,
    // never from the folder the app sits in (often Downloads).
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
}

/// Runs as the user, never asks to elevate; crisp at any display scale;
/// current-looking message boxes; Windows 10 and 11 behaviour.
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
    </windowsSettings>
  </application>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#;

/// One resource: header (type and name as numeric ids), then the data,
/// padded to 4 bytes.
fn entry(out: &mut Vec<u8>, kind: u16, name: u16, lang: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    out.extend([0xff, 0xff]);
    out.extend(kind.to_le_bytes());
    out.extend([0xff, 0xff]);
    out.extend(name.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend((if kind == 0 { 0u16 } else { 0x1030 }).to_le_bytes());
    out.extend(lang.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(data);
    pad(out);
}

fn pad(v: &mut Vec<u8>) {
    while !v.len().is_multiple_of(4) {
        v.push(0);
    }
}

/// An icon image as Windows stores it: a bitmap header with double height,
/// the colour pixels bottom-up in BGRA, then an empty 1-bit mask.
fn icon_image(size: u32) -> Vec<u8> {
    let rgba = icon::rgba(icon::Style::Outlined, size);
    let mask_row = size.div_ceil(32) * 4;
    let mut v = Vec::new();
    v.extend(40u32.to_le_bytes());
    v.extend((size as i32).to_le_bytes());
    v.extend((size as i32 * 2).to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(32u16.to_le_bytes());
    v.extend(0u32.to_le_bytes());
    v.extend((size * size * 4 + mask_row * size).to_le_bytes());
    v.extend([0u8; 16]);
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            v.extend([rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    v.extend(std::iter::repeat_n(0u8, (mask_row * size) as usize));
    v
}

/// `VS_VERSIONINFO`. Task Manager shows its FileDescription as the app's name.
fn version_info() -> Vec<u8> {
    let part = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    let (major, minor, patch) =
        (part("CARGO_PKG_VERSION_MAJOR"), part("CARGO_PKG_VERSION_MINOR"), part("CARGO_PKG_VERSION_PATCH"));
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();

    let mut fixed = Vec::new();
    for v in [
        0xFEEF_04BD,
        0x0001_0000,
        (major << 16) | minor,
        patch << 16,
        (major << 16) | minor,
        patch << 16,
        0x3F,
        0,
        0x0004_0004, // VOS_NT_WINDOWS32
        1,           // VFT_APP
        0,
        0,
        0,
    ] {
        fixed.extend(u32::to_le_bytes(v));
    }

    let strings: Vec<u8> = [
        ("FileDescription", "HOI4 Presence"),
        ("FileVersion", version.as_str()),
        ("InternalName", "hoi4-presence"),
        ("LegalCopyright", "GPL-3.0-or-later"),
        ("OriginalFilename", "hoi4-presence.exe"),
        ("ProductName", "HOI4 Presence"),
        ("ProductVersion", version.as_str()),
    ]
    .iter()
    .flat_map(|(k, v)| block(k, Value::Text(v), &[]))
    .collect();
    let table = block("040904B0", Value::None, &strings);
    let string_info = block("StringFileInfo", Value::None, &table);
    let translation = [EN_US.to_le_bytes(), 1200u16.to_le_bytes()].concat();
    let var = block("Translation", Value::Binary(&translation), &[]);
    let var_info = block("VarFileInfo", Value::None, &var);
    block("VS_VERSION_INFO", Value::Binary(&fixed), &[string_info, var_info].concat())
}

enum Value<'a> {
    None,
    Text(&'a str),
    Binary(&'a [u8]),
}

/// A version resource node: length, value length, type, key, value, children,
/// each part aligned to 4 bytes from the node's start.
fn block(key: &str, value: Value, children: &[u8]) -> Vec<u8> {
    let utf16 = |s: &str| s.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    let (value_len, kind, bytes) = match value {
        Value::None => (0, 1u16, Vec::new()),
        Value::Text(t) => ((t.encode_utf16().count() + 1) as u16, 1, utf16(t)),
        Value::Binary(b) => (b.len() as u16, 0, b.to_vec()),
    };
    let mut v = vec![0, 0];
    v.extend(value_len.to_le_bytes());
    v.extend(kind.to_le_bytes());
    v.extend(utf16(key));
    pad(&mut v);
    v.extend(bytes);
    pad(&mut v);
    v.extend(children);
    let len = v.len() as u16;
    v[..2].copy_from_slice(&len.to_le_bytes());
    v
}
