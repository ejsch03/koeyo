use std::{env, fs, path::PathBuf};

// The logo, as the app draws it.
#[allow(dead_code)]
mod logo {
    include!("src/logo.rs");
}

/// How large Windows may show the program's icon.
const SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

/// How large Linux' menus may show it: the sizes that its themes of icons have.
const LINUX_SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];

/// How large phones may show the page's: on Apple's home screens, and among Android's apps.
const PAGE_SIZES: [u32; 3] = [180, 192, 512];

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    // (Everywhere but in a browser, there's an icon beside the clock, too.)
    let in_browser = env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32");
    let design = if in_browser {
        "ui/app.slint"
    } else {
        "ui/desktop.slint"
    };
    slint_build::compile_with_config(design, config).expect("the window's design compiles");

    // The icon, for Windows to show the program with, and for its installer.
    println!("cargo::rerun-if-changed=src/logo.rs");
    // Which build it is, for updates: the website's are numbered.
    println!("cargo::rerun-if-env-changed=KOEYO_BUILD");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo says where"));
    let icon = out.join("koeyo.ico");
    fs::write(&icon, ico()).expect("the icon is written");
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => {
            let script = out.join("koeyo.rc");
            let path = icon.display().to_string().replace('\\', "\\\\");
            fs::write(&script, format!("1 ICON \"{path}\"\n"))
                .expect("the resource script is written");
            embed_resource::compile(&script, embed_resource::NONE)
                .manifest_optional()
                .expect("the icon goes into the program");
        }
        // For the AppImage and the Flatpak (`website/publish-linux.sh`).
        Ok("linux") => {
            for size in LINUX_SIZES {
                fs::write(out.join(format!("koeyo-{size}.png")), png(size, logo::draw))
                    .expect("the icon is written");
            }
        }
        // For what phones show among their apps (`website/app.sh`).
        _ if in_browser => {
            for size in PAGE_SIZES {
                fs::write(out.join(format!("icon-{size}.png")), png(size, logo::draw))
                    .expect("the icon is written");
            }
            let full = png(512, logo::draw_full);
            fs::write(out.join("icon-full.png"), full).expect("the icon is written");
        }
        _ => {}
    }
}

/// The logo as a PNG, whichever way it's drawn.
fn png(size: u32, draw: fn(u32) -> Vec<[u8; 4]>) -> Vec<u8> {
    let pixels: Vec<u8> = draw(size).into_iter().flatten().collect();
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::High);
    let mut writer = encoder.write_header().expect("a PNG's header is written");
    writer
        .write_image_data(&pixels)
        .expect("a PNG's pixels are written");
    writer.finish().expect("a PNG is written");
    png
}

/// An icon file with the logo at each size: as bitmaps with alpha, which every Windows reads.
fn ico() -> Vec<u8> {
    let images: Vec<Vec<u8>> = SIZES.iter().map(|&size| bitmap(size)).collect();
    let mut ico = Vec::new();
    // Reserved, then 1 for an icon, then how many images.
    for v in [0u16, 1, SIZES.len() as u16] {
        ico.extend(v.to_le_bytes());
    }
    let mut offset = 6 + 16 * SIZES.len() as u32;
    for (size, image) in SIZES.iter().zip(&images) {
        // 256 is written as 0.
        let side = (*size % 256) as u8;
        ico.extend([side, side, 0, 0]);
        ico.extend(1u16.to_le_bytes());
        ico.extend(32u16.to_le_bytes());
        ico.extend((image.len() as u32).to_le_bytes());
        ico.extend(offset.to_le_bytes());
        offset += image.len() as u32;
    }
    ico.extend(images.into_iter().flatten());
    ico
}

/// The logo as a bitmap, as icons have them: upside down, blue first, then a mask that hides
/// nothing (the alpha does).
fn bitmap(size: u32) -> Vec<u8> {
    let pixels = logo::draw(size);
    let mut out = Vec::new();
    // The header: twice as high, for the mask under the colors.
    for v in [40u32, size, size * 2] {
        out.extend(v.to_le_bytes());
    }
    out.extend(1u16.to_le_bytes());
    out.extend(32u16.to_le_bytes());
    for v in [0u32, 0, 0, 0, 0, 0] {
        out.extend(v.to_le_bytes());
    }
    for row in pixels.chunks(size as usize).rev() {
        for [r, g, b, a] in row {
            out.extend([*b, *g, *r, *a]);
        }
    }
    let mask_row = (size as usize).div_ceil(32) * 4;
    out.extend(std::iter::repeat_n(0u8, mask_row * size as usize));
    out
}
