use super::*;
use image::{DynamicImage, Rgba, RgbaImage};

#[test]
fn text_preview_accepts_utf8_and_skips_binary_data() {
    let Some(Preview::Text(text)) = decode("café\n".as_bytes().to_vec()) else {
        panic!("expected text preview");
    };
    assert_eq!(text.as_str(), "café\n");
    assert!(decode(vec![1, 0, 3]).is_none());
}

#[test]
fn the_image_preview_rejects_wide_images_and_uses_bgra() {
    let png = |width| {
        let mut encoded = Cursor::new(Vec::new());
        let image = RgbaImage::from_pixel(width, 1, Rgba([255, 0, 0, 255]));
        DynamicImage::ImageRgba8(image)
            .write_to(&mut encoded, ImageFormat::Png)
            .unwrap();
        encoded.into_inner()
    };
    assert!(decode(png(2049)).is_none());
    let Some(Preview::Image(image)) = decode(png(1)) else {
        panic!("expected image preview");
    };
    assert_eq!(image.as_bytes(0), Some([0, 0, 255, 255].as_slice()));
}
