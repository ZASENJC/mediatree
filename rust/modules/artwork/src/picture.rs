use std::io::{self, Cursor};

use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{ImageDecoder as _, ImageError, ImageReader, Limits};

/// 一张图片最多这么多像素。渐进式 JPEG 每像素要 9 字节，所以峰值约 450 MB。
pub const MAX_PIXELS: u64 = 50_000_000;

/// 保存前怎样处理，数值与 Python `covers.py` 相同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recipe {
    /// 更宽的图片按比例缩到这个宽度；`None` 保持原尺寸。
    pub max_width: Option<u32>,
    pub quality: u8,
}

impl Recipe {
    pub const COVER: Self = Self {
        max_width: Some(500),
        quality: 80,
    };
    pub const STILL: Self = Self {
        max_width: Some(300),
        quality: 75,
    };
    pub const UPLOAD: Self = Self {
        max_width: None,
        quality: 80,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PictureError {
    /// 不是图片，或内容残缺。
    Unreadable(String),
    /// 是图片，但这里的解码器不支持。
    Unsupported(String),
    TooLarge {
        width: u32,
        height: u32,
    },
}

impl std::fmt::Display for PictureError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(reason) => write!(formatter, "图片无法识别：{reason}"),
            Self::Unsupported(reason) => write!(formatter, "不支持这种图片格式：{reason}"),
            Self::TooLarge { width, height } => {
                write!(formatter, "图片尺寸过大：{width}×{height}")
            }
        }
    }
}

impl std::error::Error for PictureError {}

impl From<ImageError> for PictureError {
    fn from(error: ImageError) -> Self {
        match error {
            ImageError::Unsupported(error) => Self::Unsupported(error.to_string()),
            error => Self::Unreadable(error.to_string()),
        }
    }
}

/// 只读文件头得到像素数，超过上限则拒绝。
pub fn pixels(raw: &[u8]) -> Result<u64, PictureError> {
    let (width, height) = reader(raw)?.into_decoder()?.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_PIXELS {
        return Err(PictureError::TooLarge { width, height });
    }
    Ok(pixels)
}

/// 转成 JPEG。透明部分直接去掉透明度，动图取第一帧，EXIF 方向不处理，都与 Pillow 的
/// `convert("RGB")` 加 `save("JPEG")` 相同。
pub fn to_jpeg(raw: &[u8], recipe: Recipe) -> Result<Vec<u8>, PictureError> {
    pixels(raw)?;
    let mut picture = reader(raw)?.decode()?.into_rgb8();
    let (width, height) = picture.dimensions();
    if let Some(limit) = recipe.max_width.filter(|limit| width > *limit) {
        // 先算比例再乘，舍入结果才与 Python 一致。
        let ratio = f64::from(limit) / f64::from(width);
        let height = ((f64::from(height) * ratio) as u32).max(1);
        picture = imageops::resize(&picture, limit, height, FilterType::Lanczos3);
    }
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, recipe.quality).encode_image(&picture)?;
    Ok(jpeg)
}

/// Pillow 能读、`image` 不能读的格式对应的 ffmpeg 解封装器：AVIF 与索引色 TIFF。
///
/// 解封装器必须指定，让 ffmpeg 自己猜的话，上传的播放列表会使它去读别的文件。
#[must_use]
pub fn ffmpeg_demuxer(raw: &[u8]) -> Option<&'static str> {
    match raw {
        [_, _, _, _, b'f', b't', b'y', b'p', b'a', b'v', b'i', b'f' | b's', ..] => Some("mov"),
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => Some("tiff_pipe"),
        _ => None,
    }
}

/// 图像数据之后有没有结束标记。解码器会把残缺的 JPEG 补成灰色，Pillow 则报错。
fn is_complete_jpeg(raw: &[u8]) -> bool {
    let mut at = 2;
    while let Some(&[0xFF, marker, high, low]) = raw.get(at..at + 4) {
        // 0xDA 之后是图像数据；之前的 EXIF 缩略图自带结束标记，不能算数。
        if marker == 0xDA {
            return raw[at..].windows(2).any(|bytes| bytes == [0xFF, 0xD9]);
        }
        at += 2 + usize::from(u16::from_be_bytes([high, low]));
    }
    // 标记段的写法少见，交给解码器判断。
    at < raw.len()
}

fn reader(raw: &[u8]) -> Result<ImageReader<Cursor<&[u8]>>, PictureError> {
    if raw.starts_with(&[0xFF, 0xD8]) && !is_complete_jpeg(raw) {
        return Err(PictureError::Unreadable("文件不完整".to_owned()));
    }
    let mut reader = ImageReader::new(Cursor::new(raw))
        .with_guessed_format()
        .map_err(|error: io::Error| PictureError::Unreadable(error.to_string()))?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 8);
    reader.limits(limits);
    Ok(reader)
}

#[cfg(test)]
mod tests {
    use image::{ImageFormat, Rgb, RgbImage};

    use super::*;

    fn jpeg() -> Vec<u8> {
        let picture = RgbImage::from_fn(64, 64, |x, y| Rgb([x as u8 * 4, y as u8 * 4, 90]));
        let mut raw = Cursor::new(Vec::new());
        picture.write_to(&mut raw, ImageFormat::Jpeg).unwrap();
        raw.into_inner()
    }

    #[test]
    fn a_jpeg_without_its_end_is_refused_even_when_a_thumbnail_has_one() {
        let whole = jpeg();
        assert!(to_jpeg(&whole, Recipe::COVER).is_ok());
        let cut = &whole[..whole.len() - 2];
        assert!(to_jpeg(cut, Recipe::COVER).is_err());

        let mut with_thumbnail = vec![0xFF, 0xD8, 0xFF, 0xE1, 0, 6, 0xFF, 0xD9, 0, 0];
        with_thumbnail.extend(&cut[2..]);
        assert!(to_jpeg(&with_thumbnail, Recipe::COVER).is_err());
        with_thumbnail.extend([0xFF, 0xD9]);
        assert!(to_jpeg(&with_thumbnail, Recipe::COVER).is_ok());
    }

    #[test]
    fn damaged_input_is_an_error_not_a_panic() {
        let whole = jpeg();
        for end in 0..whole.len().min(700) {
            assert!(to_jpeg(&whole[..end], Recipe::COVER).is_err(), "{end}");
        }
        for at in (2..whole.len()).step_by(3) {
            let mut damaged = whole.clone();
            damaged[at] ^= 0x5A;
            let _ = to_jpeg(&damaged, Recipe::COVER);
        }
        for raw in [
            &b""[..],
            b"GIF89a",
            b"<html></html>",
            b"RIFF\0\0\0\0WEBPVP8 ",
        ] {
            assert!(to_jpeg(raw, Recipe::COVER).is_err());
        }
    }

    #[test]
    fn a_picture_with_too_many_pixels_is_refused_from_its_header() {
        let mut raw = Cursor::new(Vec::new());
        RgbImage::new(1, 1)
            .write_to(&mut raw, ImageFormat::Bmp)
            .unwrap();
        let mut raw = raw.into_inner();
        raw[18..22].copy_from_slice(&60_000_u32.to_le_bytes());
        raw[22..26].copy_from_slice(&60_000_u32.to_le_bytes());
        let refused = PictureError::TooLarge {
            width: 60_000,
            height: 60_000,
        };
        assert_eq!(to_jpeg(&raw, Recipe::COVER), Err(refused));
    }

    #[test]
    fn a_very_flat_picture_keeps_at_least_one_row() {
        let mut raw = Cursor::new(Vec::new());
        RgbImage::new(4000, 2)
            .write_to(&mut raw, ImageFormat::Png)
            .unwrap();
        let saved = to_jpeg(&raw.into_inner(), Recipe::COVER).unwrap();
        let saved = image::load_from_memory(&saved).unwrap();
        assert_eq!((saved.width(), saved.height()), (500, 1));
    }
}
