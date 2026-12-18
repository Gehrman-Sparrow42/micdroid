// Embeds the app icon and version info into micdroid.exe so it shows up in
// Explorer, the taskbar and Task Manager's startup list.

include!("src/icon_draw.rs");

/// Build a .ico containing 32-bit BMP images of the given sizes.
fn make_ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&s| bmp_image(s)).collect();
    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    ico.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (&s, img) in sizes.iter().zip(&images) {
        let dim = if s >= 256 { 0u8 } else { s as u8 };
        ico.extend_from_slice(&[dim, dim, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes()); // planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
        ico.extend_from_slice(&(img.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        ico.extend_from_slice(&img);
    }
    ico
}

fn bmp_image(s: u32) -> Vec<u8> {
    let rgba = render_icon(s, ICON_BLUE);
    let mask_row = s.div_ceil(32) * 4;
    let mut b = Vec::new();
    // BITMAPINFOHEADER; height is doubled to cover the AND mask
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&(s as i32).to_le_bytes());
    b.extend_from_slice(&((2 * s) as i32).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&32u16.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    b.extend_from_slice(&(s * s * 4 + mask_row * s).to_le_bytes());
    b.extend_from_slice(&[0u8; 16]); // resolution + palette fields
    // pixels, bottom-up, BGRA
    for y in (0..s).rev() {
        for x in 0..s {
            let i = ((y * s + x) * 4) as usize;
            b.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    // AND mask: all zero (alpha channel is authoritative)
    b.resize(b.len() + (mask_row * s) as usize, 0);
    b
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon_draw.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico = out_dir.join("micdroid.ico");
    std::fs::write(&ico, make_ico(&[16, 20, 24, 32, 40, 48, 64, 256])).expect("write icon");

    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico.to_str().unwrap());
    res.set("FileDescription", "MicDroid");
    res.set("ProductName", "MicDroid");
    if let Err(e) = res.compile() {
        // Not fatal: the app works without an embedded icon.
        println!("cargo:warning=could not embed the exe icon: {e}");
    }
}
