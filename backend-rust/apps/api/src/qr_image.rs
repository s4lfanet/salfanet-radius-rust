//! A QR code as a PNG data URL, sized like the legacy `qrcode` library draws it: 320 pixels square, a margin of
//! one module, error correction M.

use base64::{Engine, engine::general_purpose::STANDARD};
use qrcode::{Color, EcLevel, QrCode};

const WIDTH: usize = 320;
const MARGIN: usize = 1;

/// Grey pixels, row by row. `None` when the text does not fit in a QR code.
fn pixels(text: &str) -> Option<Vec<u8>> {
    let code = QrCode::with_error_correction_level(text, EcLevel::M).ok()?;
    let size = code.width();
    let modules = code.to_colors();
    let all = size + 2 * MARGIN;
    // Module under a pixel, `None` in the margin. A module is `WIDTH / all` pixels, not a whole number.
    let module = |pixel: usize| {
        (pixel * all / WIDTH)
            .checked_sub(MARGIN)
            .filter(|m| *m < size)
    };
    Some(
        (0..WIDTH)
            .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
            .map(|(x, y)| match (module(x), module(y)) {
                (Some(column), Some(row))
                    if modules.get(row * size + column) == Some(&Color::Dark) =>
                {
                    0
                }
                _ => 255,
            })
            .collect(),
    )
}

pub fn data_url(text: &str) -> Option<String> {
    let pixels = pixels(text)?;
    let mut bytes = Vec::new();
    let side = u32::try_from(WIDTH).ok()?;
    let mut encoder = png::Encoder::new(&mut bytes, side, side);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&pixels).ok()?;
    writer.finish().ok()?;
    Some(format!("data:image/png;base64,{}", STANDARD.encode(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drawn_code_reads_back() {
        let text = "00020101021226180204ID125802ID5904Toko6007Bandung5406150001630442AB";
        let drawn = pixels(text).unwrap_or_default();
        assert_eq!(drawn.len(), WIDTH * WIDTH);
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(WIDTH, WIDTH, |x, y| {
            drawn.get(y * WIDTH + x).copied().unwrap_or(255)
        });
        let grids = image.detect_grids();
        let read = grids.first().and_then(|grid| grid.decode().ok());
        assert_eq!(read.map(|(_, content)| content).as_deref(), Some(text));
        assert!(data_url(text).is_some_and(|url| url.starts_with("data:image/png;base64,iVBOR")));
    }
}
