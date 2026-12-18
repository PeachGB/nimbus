//! Preview reads go through the session's lock-free [`crate::session::Session::app`] handle,
//! so they never wait behind a running transfer. Decoding happens on the blocking pool, so
//! image processing cannot delay vault calls either.

use std::{io::Cursor, sync::Arc};

use gpui::{RenderImage, SharedString};
use image::{Frame, ImageFormat, ImageReader, Limits};

use super::Session;
use crate::browser::Item;
use crate::notice::Failure;

pub const PREVIEW_LIMIT: usize = 1024 * 1024;

#[derive(Clone)]
pub enum Preview {
    Text(SharedString),
    Image(Arc<RenderImage>),
}

impl Session {
    /// Reads and decodes a preview of `item`. Only a stale-registration refusal is reported as
    /// a failure for Transfers & activity; an unreadable or unsupported file just has no
    /// preview, as before.
    pub async fn preview(self, item: Item) -> Result<Option<Preview>, Failure> {
        let app = self.app();
        // A preview reads a file from the registration the item was listed against. An
        // unbound item has no listing registration to read from, so it simply has no preview.
        let Ok(binding) = super::item_binding(&item) else {
            return Ok(None);
        };
        let bytes = match app
            .read_file_at_most(binding, &item.path, PREVIEW_LIMIT)
            .await
        {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(None),
            Err(e) if nimbus_core::app::is_stale_registration(&e) => {
                return Err(Failure::stale(
                    format!("Couldn't preview “{}”", item.name),
                    &e,
                ));
            }
            Err(_) => return Ok(None),
        };
        Ok(tokio::task::spawn_blocking(move || decode(bytes))
            .await
            .ok()
            .flatten())
    }
}

fn decode(bytes: Vec<u8>) -> Option<Preview> {
    if let Ok(format) = image::guess_format(&bytes) {
        return decode_image(&bytes, format).map(Preview::Image);
    }
    let mut text = String::from_utf8(bytes).ok()?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return None;
    }

    // Limit the amount of text gpui has to shape. The full byte budget above is also
    // used by images, which need the complete encoded payload.
    const DISPLAY_BYTES: usize = 32 * 1024;
    if text.len() > DISPLAY_BYTES {
        text.truncate(text.floor_char_boundary(DISPLAY_BYTES));
        text.push_str("\n…");
    }
    Some(Preview::Text(text.into()))
}

fn decode_image(bytes: &[u8], format: ImageFormat) -> Option<Arc<RenderImage>> {
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(32 * 1024 * 1024);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut pixels = reader.decode().ok()?.into_rgba8();
    for pixel in pixels.pixels_mut() {
        // gpui uploads BGRA, while the decoders return RGBA.
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([Frame::new(pixels)])))
}

#[cfg(test)]
#[path = "../tests/preview_decode.rs"]
mod tests;
