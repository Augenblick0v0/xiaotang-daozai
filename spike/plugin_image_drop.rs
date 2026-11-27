//! 插件按每张图片的尺寸选择处理参数，宿主负责受限解码、缩放和编码。

use super::{source_read, PendingFile, Target};
use image::{
    codecs::{jpeg, png, webp},
    imageops::FilterType,
    metadata::Orientation,
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageResult, Limits, Rgb,
    RgbImage,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Cursor, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

const FILE_BYTES_MAX: usize = 8 * 1024 * 1024;
const BATCH_BYTES_MAX: usize = 24 * 1024 * 1024;
const SIDE_MAX: u32 = 8192;
const PIXELS_MAX: u64 = 16_777_216;
pub(super) const LIMITS_TEXT: &str =
    "每次最多 8 张静态图片，每张 8 MiB、1600 万像素，合计 24 MiB。";

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Png,
    Jpeg,
    Webp,
}

impl Format {
    fn from_extension(extension: &str) -> Option<Self> {
        match extension.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    fn decoder(self, bytes: &[u8]) -> ImageResult<Box<dyn ImageDecoder + '_>> {
        let reader = Cursor::new(bytes);
        let mut limits = Limits::default();
        limits.max_image_width = Some(SIDE_MAX);
        limits.max_image_height = Some(SIDE_MAX);
        limits.max_alloc = Some(128 * 1024 * 1024);
        let mut decoder: Box<dyn ImageDecoder> = match self {
            Self::Png => {
                let decoder = png::PngDecoder::with_limits(reader, limits.clone())?;
                if decoder.is_apng()? {
                    return Err(io::Error::other("不支持动态 PNG").into());
                }
                Box::new(decoder)
            }
            Self::Jpeg => Box::new(jpeg::JpegDecoder::new(reader)?),
            Self::Webp => {
                let decoder = webp::WebPDecoder::new(reader)?;
                if decoder.has_animation() {
                    return Err(io::Error::other("不支持动态 WebP").into());
                }
                Box::new(decoder)
            }
        };
        decoder.set_limits(limits)?;
        let (width, height) = decoder.dimensions();
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > PIXELS_MAX {
            return Err(io::Error::other("图片像素超限").into());
        }
        Ok(decoder)
    }
}

pub(super) fn supports(extension: &str) -> bool {
    Format::from_extension(extension).is_some()
}

#[derive(Serialize)]
struct ImageInfo {
    name: String,
    width: u32,
    height: u32,
    format: Format,
}

struct DroppedImage {
    info: ImageInfo,
    bytes: Vec<u8>,
    orientation: Orientation,
}

impl DroppedImage {
    fn read(path: &Path, limit: usize, cancelled: &AtomicBool) -> Result<Self, String> {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap();
        let invalid = || format!("无法读入 {name}，请检查图片格式和大小");
        let format = path
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(Format::from_extension)
            .ok_or_else(invalid)?;
        let bytes =
            source_read::read_local_bytes(path, cancelled, limit as u64).map_err(|_| invalid())?;
        let (mut width, mut height, orientation) = {
            let mut decoder = format.decoder(&bytes).map_err(|_| invalid())?;
            let (width, height) = decoder.dimensions();
            (width, height, decoder.orientation().map_err(|_| invalid())?)
        };
        if matches!(
            orientation,
            Orientation::Rotate90
                | Orientation::Rotate270
                | Orientation::Rotate90FlipH
                | Orientation::Rotate270FlipH
        ) {
            std::mem::swap(&mut width, &mut height);
        }
        Ok(Self {
            info: ImageInfo {
                name: name.into(),
                width,
                height,
                format,
            },
            bytes,
            orientation,
        })
    }

    fn convert(&self, options: ImageResultSpec, output: &mut Output<'_>) -> ImageResult<()> {
        source_read::check_cancelled(output.cancelled)?;
        let mut image = DynamicImage::from_decoder(self.info.format.decoder(&self.bytes)?)?;
        image.apply_orientation(self.orientation);
        if let Some(side) = options
            .max_side
            .filter(|side| image.width().max(image.height()) > *side)
        {
            image = image.resize(side, side, FilterType::Triangle);
        }
        source_read::check_cancelled(output.cancelled)?;
        match options.format {
            Format::Png => encode_alpha(png::PngEncoder::new(output), image),
            Format::Webp => encode_alpha(webp::WebPEncoder::new_lossless(output), image),
            Format::Jpeg => {
                let rgb = flatten_for_jpeg(image);
                jpeg::JpegEncoder::new_with_quality(output, options.quality.unwrap_or(82))
                    .write_image(&rgb, rgb.width(), rgb.height(), ExtendedColorType::Rgb8)
            }
        }
    }
}

fn encode_alpha(encoder: impl ImageEncoder, image: DynamicImage) -> ImageResult<()> {
    if image.color().has_alpha() {
        let rgba = image.into_rgba8();
        encoder.write_image(&rgba, rgba.width(), rgba.height(), ExtendedColorType::Rgba8)
    } else {
        let rgb = image.into_rgb8();
        encoder.write_image(&rgb, rgb.width(), rgb.height(), ExtendedColorType::Rgb8)
    }
}

fn flatten_for_jpeg(image: DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.into_rgb8();
    }
    let rgba = image.into_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0.map(u16::from);
        Rgb([r, g, b].map(|channel| ((channel * a + 255 * (255 - a) + 127) / 255) as u8))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ImageResultSpec {
    source: usize,
    format: Format,
    max_side: Option<u32>,
    quality: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageResults {
    files: Vec<ImageResultSpec>,
}

struct Output<'a> {
    bytes: Vec<u8>,
    limit: usize,
    cancelled: &'a AtomicBool,
}

impl Write for Output<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        source_read::check_cancelled(self.cancelled)
            .map_err(|_| io::Error::other("图片处理已取消"))?;
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("输出图片超限"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn process(
    target: &Target,
    paths: &[PathBuf],
    cancelled: &AtomicBool,
) -> Result<Vec<PendingFile>, String> {
    let mut remaining = BATCH_BYTES_MAX;
    let mut images = Vec::with_capacity(paths.len());
    for path in paths {
        let image = DroppedImage::read(path, FILE_BYTES_MAX.min(remaining), cancelled)?;
        remaining -= image.bytes.len();
        images.push(image);
    }

    let info: Vec<_> = images.iter().map(|image| &image.info).collect();
    let raw = target.run(info, cancelled)?;
    let invalid = || "插件返回的图片处理参数无效".to_owned();
    if raw.len() > 2048 {
        return Err(invalid());
    }
    let ImageResults { files } = serde_json::from_str(&raw).map_err(|_| invalid())?;
    let mut used = [false; super::FILES_MAX];
    for spec in &files {
        if spec.source >= paths.len()
            || std::mem::replace(&mut used[spec.source], true)
            || spec
                .max_side
                .is_some_and(|side| !(1..=SIDE_MAX).contains(&side))
            || spec
                .quality
                .is_some_and(|quality| spec.format != Format::Jpeg || !(1..=100).contains(&quality))
        {
            return Err(invalid());
        }
    }

    let mut remaining = BATCH_BYTES_MAX;
    let mut pending = Vec::with_capacity(files.len());
    for spec in files {
        let image = &images[spec.source];
        let source = paths[spec.source].clone();
        let extension = spec.format.extension().into();
        let mut output = Output {
            bytes: Vec::new(),
            limit: FILE_BYTES_MAX.min(remaining),
            cancelled,
        };
        image.convert(spec, &mut output).map_err(|_| {
            format!(
                "无法生成 {} 的结果，图片可能已损坏或输出过大",
                image.info.name
            )
        })?;
        remaining -= output.bytes.len();
        pending.push(PendingFile {
            source,
            extension,
            bytes: output.bytes.into(),
        });
    }
    Ok(pending)
}
