use clipboard_win::Getter;
use std::path::PathBuf;

pub(super) fn file_paths<Guard, Error>(
    acquire: impl FnOnce() -> Result<Guard, Error>,
    format: impl Getter<Vec<PathBuf>>,
) -> Result<Vec<String>, String> {
    // Keep the acquired RAII guard alive until the file-list read has finished.
    let _clipboard = match acquire() {
        Ok(clipboard) => clipboard,
        Err(_) => return Ok(Vec::new()),
    };
    // A text/image clipboard has no CF_HDROP; only real file lists are staged.
    let mut paths = Vec::new();
    if format.read_clipboard(&mut paths).is_err() {
        return Ok(Vec::new());
    }
    if paths.len() > 20 {
        return Err("一次最多粘贴 20 个附件".into());
    }
    paths
        .into_iter()
        .map(|path| {
            path.to_str()
                .map(str::to_owned)
                .ok_or_else(|| "剪贴板文件路径不是有效 UTF-8".to_string())
        })
        .collect()
}

fn image_formats(mime: &str, data: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    use image::{ImageFormat, ImageReader, Limits};
    let format = ImageFormat::from_mime_type(mime.trim().to_ascii_lowercase())
        .ok_or("Unsupported image format")?;
    if image::guess_format(data).ok() != Some(format) {
        return Err("Image format does not match its content".into());
    }
    let reader = || ImageReader::with_format(std::io::Cursor::new(data), format);
    let (width, height) = reader().into_dimensions().map_err(|e| e.to_string())?;
    let stride = width.checked_mul(4).ok_or("Invalid image width")?;
    let bytes = stride
        .checked_mul(height)
        .filter(|n| *n != 0 && *n <= 64 * 1024 * 1024)
        .ok_or("Clipboard image is too large")?;
    let mut decoder = reader();
    let mut limits = Limits::default();
    limits.max_alloc = Some(96 * 1024 * 1024);
    decoder.limits(limits);
    let pixels = decoder.decode().map_err(|e| e.to_string())?.into_rgba8();
    use image::ImageEncoder;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&pixels, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    let mut dib = Vec::with_capacity(40 + bytes as usize);
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&width.to_le_bytes());
    dib.extend_from_slice(&height.to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.resize(40, 0);
    for row in pixels.rows().rev() {
        for pixel in row {
            let [r, g, b, a] = pixel.0;
            dib.extend_from_slice(&[b, g, r, a]);
        }
    }
    Ok((dib, png))
}

pub(super) fn copy_image(
    owner: clipboard_win::types::HWND,
    mime: &str,
    data: &[u8],
) -> Result<(), String> {
    let (dib, png) = image_formats(mime, data)?;
    let format = clipboard_win::raw::register_format("PNG").ok_or("无法注册 PNG 剪贴板格式")?;
    let _clipboard =
        clipboard_win::Clipboard::new_attempts_for(owner, 10).map_err(|err| err.to_string())?;
    // Advertise the lossless alpha-preserving format first for format-enumerating consumers.
    clipboard_win::raw::set(format.get(), &png)
        .and_then(|()| clipboard_win::raw::set_without_clear(clipboard_win::formats::CF_DIB, &dib))
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod image_tests {
    use super::*;
    #[test]
    fn validates_and_converts_pixels_before_opening_the_clipboard() {
        use image::{ImageEncoder, codecs::png::PngEncoder};
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                &[1, 2, 3, 255, 4, 5, 6, 128],
                1,
                2,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        let (dib, encoded) = image_formats("image/png", &png).unwrap();
        assert_eq!(&dib[8..12], &2u32.to_le_bytes());
        assert_eq!(&dib[40..], &[6, 5, 4, 128, 3, 2, 1, 255]);
        assert_eq!(
            image::load_from_memory(&encoded)
                .unwrap()
                .into_rgba8()
                .as_raw(),
            &[1, 2, 3, 255, 4, 5, 6, 128]
        );
        assert!(image_formats("image/jpeg", &png).is_err());
        assert!(image_formats("image/png", &png[..8]).is_err());
    }
}
