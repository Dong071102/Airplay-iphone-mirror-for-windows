use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=vendor/playfair");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");

    cc::Build::new()
        .file("vendor/playfair/hand_garble.c")
        .file("vendor/playfair/modified_md5.c")
        .file("vendor/playfair/omg_hax.c")
        .file("vendor/playfair/playfair.c")
        .file("vendor/playfair/sap_hash.c")
        .include("vendor/playfair")
        .warnings(false)
        .compile("playfair");

    // Generate high-DPI multi-size Windows .ico & embed Win32 VERSIONINFO + ICON resource
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets_dir = manifest_dir.join("assets");
    let _ = fs::create_dir_all(&assets_dir);
    let ico_path = assets_dir.join("app.ico");
    write_multi_size_ico(&ico_path, &[256, 64, 32, 16]).expect("Failed to generate app.ico");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("app.rc");
    let res_path = out_dir.join("app.res");
    let ico_escaped = ico_path.to_string_lossy().replace('\\', "\\\\");
    let ver = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.0.0".to_string());
    let maj = env::var("CARGO_PKG_VERSION_MAJOR").unwrap_or_else(|_| "1".to_string());
    let min = env::var("CARGO_PKG_VERSION_MINOR").unwrap_or_else(|_| "0".to_string());
    let pat = env::var("CARGO_PKG_VERSION_PATCH").unwrap_or_else(|_| "0".to_string());

    let rc_content = format!(
        r#"1 ICON "{ico_escaped}"

1 VERSIONINFO
FILEVERSION {maj},{min},{pat},0
PRODUCTVERSION {maj},{min},{pat},0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904E4"
        BEGIN
            VALUE "CompanyName", "AirPlay Mirroring"
            VALUE "FileDescription", "AirPlay Screen Mirroring & Remote Control (NVDEC)"
            VALUE "FileVersion", "{ver}.0"
            VALUE "InternalName", "airplay-win"
            VALUE "OriginalFilename", "airplay-win-{ver}.exe"
            VALUE "ProductName", "AirPlay Mirroring"
            VALUE "ProductVersion", "{ver}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1252
    END
END
"#
    );
    fs::write(&rc_path, rc_content).expect("Failed to write app.rc");

    if let Some(rc_exe) = find_windows_sdk_rc() {
        let status = Command::new(rc_exe)
            .args(["/nologo", "/fo"])
            .arg(&res_path)
            .arg(&rc_path)
            .status();
        if let Ok(s) = status {
            if s.success() && res_path.exists() {
                println!("cargo:rustc-link-arg-bins={}", res_path.display());
            }
        }
    }
}

fn find_windows_sdk_rc() -> Option<PathBuf> {
    if let Ok(p) = Command::new("where.exe").arg("rc.exe").output() {
        if p.status.success() {
            if let Some(line) = String::from_utf8_lossy(&p.stdout).lines().next() {
                let candidate = PathBuf::from(line.trim());
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = fs::read_dir(kits_bin) {
        let mut versions: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("x64").join("rc.exe").exists())
            .collect();
        versions.sort();
        if let Some(latest) = versions.pop() {
            return Some(latest.join("x64").join("rc.exe"));
        }
    }
    None
}

fn write_multi_size_ico(path: &Path, sizes: &[u32]) -> std::io::Result<()> {
    let mut images: Vec<(u32, Vec<u8>)> = Vec::new();
    for &sz in sizes {
        images.push((sz, build_dib_bgra_frame(sz)));
    }

    let count = images.len() as u16;
    let mut out = Vec::new();
    // ICONDIR header (6 bytes)
    out.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // Type = 1 (ICO)
    out.extend_from_slice(&count.to_le_bytes());

    let mut offset = 6u32 + (images.len() as u32) * 16;
    for (sz, data) in &images {
        let dim_byte = if *sz >= 256 { 0u8 } else { *sz as u8 };
        out.push(dim_byte); // bWidth
        out.push(dim_byte); // bHeight
        out.push(0); // bColorCount
        out.push(0); // bReserved
        out.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        out.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // dwBytesInRes
        out.extend_from_slice(&offset.to_le_bytes()); // dwImageOffset
        offset += data.len() as u32;
    }

    for (_, data) in images {
        out.extend_from_slice(&data);
    }

    fs::write(path, out)
}

fn build_dib_bgra_frame(size: u32) -> Vec<u8> {
    let and_row_bytes = ((size + 31) / 32) * 4;
    let xor_bytes = size * size * 4;
    let and_bytes = and_row_bytes * size;

    let mut dib = Vec::with_capacity((40 + xor_bytes + and_bytes) as usize);
    // BITMAPINFOHEADER (40 bytes, biHeight = size * 2 for XOR + AND masks, bottom-up!)
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(size as i32).to_le_bytes());
    dib.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    dib.extend_from_slice(&(xor_bytes + and_bytes).to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());

    let s = size as f32;
    // Bottom-up rows (`y` from `size - 1` down to `0` in screen coordinates)
    for row in 0..size {
        let fy = ((size - 1 - row) as f32 + 0.5) * (64.0 / s);
        for col in 0..size {
            let fx = (col as f32 + 0.5) * (64.0 / s);

            let qx = (fx - 32.0).abs() - 15.0;
            let qy = (fy - 32.0).abs() - 15.0;
            let dist = (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - 14.0;
            let aa = (64.0 / s).max(0.6);
            if dist > aa {
                dib.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let alpha = ((aa - dist) / (2.0 * aa)).clamp(0.0, 1.0);

            // Obsidian-titanium squircle base + subtle rim highlight
            let t = fy / 64.0;
            let mut r = 24.0 * (1.0 - t) + 12.0 * t;
            let mut g = 30.0 * (1.0 - t) + 15.0 * t;
            let mut b = 44.0 * (1.0 - t) + 23.0 * t;
            if dist > -1.2 {
                r += 38.0;
                g += 44.0;
                b += 56.0;
            }

            // Crisp white screen outline with bottom AirPlay opening
            let in_outer_box = (12.5..=51.5).contains(&fx) && (14.5..=41.5).contains(&fy);
            let in_inner_box = (16.2..=47.8).contains(&fx) && (18.2..=37.8).contains(&fy);
            let in_bottom_gap = fy > 36.0 && (21.5..=42.5).contains(&fx);
            if in_outer_box && !in_inner_box && !in_bottom_gap {
                r = 242.0;
                g = 246.0;
                b = 252.0;
            }

            // Electric-blue AirPlay broadcast triangle
            if (30.5..=49.5).contains(&fy) {
                let tri_half_w = ((fy - 30.5) / 19.0) * 11.4;
                if (fx - 32.0).abs() <= tri_half_w {
                    r = 59.0;
                    g = 130.0;
                    b = 246.0;
                }
            }

            dib.push(b.clamp(0.0, 255.0) as u8);
            dib.push(g.clamp(0.0, 255.0) as u8);
            dib.push(r.clamp(0.0, 255.0) as u8);
            dib.push((alpha * 255.0) as u8);
        }
    }

    // 1-bit AND mask (all 0s; 32-bit BGRA alpha channel controls per-pixel opacity)
    dib.resize(dib.len() + (and_bytes as usize), 0u8);
    dib
}
