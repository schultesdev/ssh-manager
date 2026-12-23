//! Writes the icons for the packages from the icon drawn in `sc_app::icon`:
//! `cargo run -p sc-app --example icons`.

use std::error::Error;
use std::io::Cursor;
use std::path::Path;

use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::{ExtendedColorType, ImageFormat, RgbaImage};

fn png(size: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let pixels = RgbaImage::from_raw(size, size, sc_app::icon::rgba(size)).ok_or("bad size")?;
    let mut out = Cursor::new(Vec::new());
    pixels.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

fn main() -> Result<(), Box<dyn Error>> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/icons");
    for size in [64, 128, 256] {
        std::fs::write(dir.join(format!("ssh-connect-{size}.png")), png(size)?)?;
    }
    let mut frames = Vec::new();
    for size in [16, 24, 32, 48, 64, 128, 256] {
        let rgba = ExtendedColorType::Rgba8;
        frames.push(IcoFrame::as_png(
            &sc_app::icon::rgba(size),
            size,
            size,
            rgba,
        )?);
    }
    let mut ico = Vec::new();
    IcoEncoder::new(&mut ico).encode_images(&frames)?;
    std::fs::write(dir.join("ssh-connect.ico"), ico)?;

    // ICNS: a list of tagged PNGs.
    let mut body = Vec::new();
    for (tag, size) in [
        (b"ic11", 32),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic09", 512),
    ] {
        let data = png(size)?;
        body.extend_from_slice(tag);
        body.extend_from_slice(&u32::try_from(data.len() + 8)?.to_be_bytes());
        body.extend_from_slice(&data);
    }
    let mut icns = b"icns".to_vec();
    icns.extend_from_slice(&u32::try_from(body.len() + 8)?.to_be_bytes());
    icns.extend_from_slice(&body);
    std::fs::write(dir.join("SSH-Connect.icns"), icns)?;
    Ok(())
}
