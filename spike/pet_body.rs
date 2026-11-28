//! 整身吉祥物的素材校验和图集播放。
use super::{fail, Result};
use crate::pet::PetState;
use eframe::egui::{self, Color32, Rect, TextureHandle};
use image::{codecs::png::PngDecoder, ImageDecoder};
use serde::Deserialize;
use std::{collections::{BTreeMap, BTreeSet}, io::Cursor, sync::Arc, time::Duration};

pub(super) const SOURCE_LIMIT: u64 = 8 * 1024;
const IMAGE_LIMIT: u64 = 512 * 1024;
const SIDE_LIMIT: u32 = 2048;

const fn state_name(state: PetState) -> &'static str {
    match state {
        PetState::Awake => "idle",
        PetState::Curious => "hover",
        PetState::Waking => "wake",
        PetState::Happy => "happy",
        PetState::Satisfied => "satisfied",
        PetState::Music => "music",
        PetState::Worried => "warning",
        PetState::Focused => "focus",
        PetState::Dozing => "doze",
        PetState::Sleeping => "sleep",
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: u32,
    states: BTreeMap<String, Clip>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clip {
    image: String,
    animation: Option<Animation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Animation {
    frame_width: u32,
    frame_height: u32,
    columns: u32,
    frame_count: u32,
    fps: u32,
    #[serde(rename = "loop")]
    looping: bool,
}

struct Sheet {
    bytes: Arc<[u8]>,
    size: (u32, u32),
}

pub(crate) struct Body {
    states: BTreeMap<String, Clip>,
    images: BTreeMap<String, Sheet>,
}

impl Body {
    pub(super) fn read(source: &str, mut load: impl FnMut(&str, u64) -> Result<Vec<u8>>) -> Result<Self> {
        if source.len() as u64 > SOURCE_LIMIT {
            return Err(fail("吉祥物角色清单超过 8 KiB"));
        }
        let Entry { version, states } = serde_json::from_str(source)?;
        if version != 1 || !states.contains_key("idle") {
            return Err(fail("吉祥物角色清单需要 version: 1 和 idle 状态"));
        }
        let known = [
            PetState::Awake, PetState::Curious, PetState::Waking, PetState::Happy,
            PetState::Satisfied, PetState::Music, PetState::Worried, PetState::Focused,
            PetState::Dozing, PetState::Sleeping,
        ].map(state_name);
        for state in states.keys() {
            if !known.contains(&state.as_str()) {
                return Err(fail(&format!("未知的吉祥物状态：{state}")));
            }
        }
        let names: BTreeSet<_> = states.values().map(|clip| clip.image.as_str()).collect();
        let mut remaining = IMAGE_LIMIT;
        let mut images = BTreeMap::new();
        for name in names {
            if name == super::COVER_FILE || !name.strip_suffix(".png").is_some_and(|stem| {
                !stem.is_empty() && stem.len() <= 64
                    && stem.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
            }) {
                return Err(fail(&format!("吉祥物图片须引用包根目录的 PNG：{name}")));
            }
            let bytes = load(name, remaining)?;
            if bytes.len() as u64 > remaining {
                return Err(fail("吉祥物图片合计超过 512 KiB"));
            }
            remaining -= bytes.len() as u64;
            let decoder = png(&bytes).map_err(|error| fail(&format!("吉祥物图片 {name} 无效：{error}")))?;
            let size = decoder.dimensions();
            image::DynamicImage::from_decoder(decoder)
                .map_err(|error| fail(&format!("吉祥物图片 {name} 无效：{error}")))?;
            images.insert(name.to_owned(), Sheet { bytes: bytes.into(), size });
        }
        for (state, clip) in &states {
            if let Some(animation) = &clip.animation {
                let (width, height) = images[&clip.image].size;
                if !(1..=60).contains(&animation.fps)
                    || !(1..=240).contains(&animation.frame_count)
                    || animation.columns == 0
                    || animation.frame_width == 0
                    || animation.frame_height == 0
                    || animation.frame_width.checked_mul(animation.columns) != Some(width)
                    || height % animation.frame_height != 0
                    || animation.frame_count.div_ceil(animation.columns) != height / animation.frame_height
                {
                    return Err(fail(&format!("吉祥物状态 {state} 的帧参数与图集尺寸不符")));
                }
            }
        }
        Ok(Self { states, images })
    }

    pub(super) fn files(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.images.iter().map(|(name, sheet)| (name.as_str(), sheet.bytes.as_ref()))
    }

    fn clip(&self, state: PetState) -> &Clip {
        self.states.get(state_name(state)).unwrap_or(&self.states["idle"])
    }

    pub(crate) fn frame_delay(&self, state: PetState, age: f32) -> Option<Duration> {
        let anim = self.clip(state).animation.as_ref()?;
        let elapsed = age * anim.fps as f32;
        (anim.frame_count > 1 && (anim.looping || elapsed < (anim.frame_count - 1) as f32))
            .then(|| Duration::from_secs_f64(1.0 / anim.fps as f64))
    }

    fn frame(&self, state: PetState, age: f32) -> (&Sheet, egui::Vec2, Rect) {
        let clip = self.clip(state);
        let sheet = &self.images[&clip.image];
        let (width, height) = sheet.size;
        let Some(anim) = &clip.animation else {
            return (sheet, egui::vec2(width as f32, height as f32),
                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)));
        };
        let elapsed_frames = (age * anim.fps as f32) as u32;
        let index = if anim.looping { elapsed_frames % anim.frame_count }
            else { elapsed_frames.min(anim.frame_count - 1) };
        let x = (index % anim.columns * anim.frame_width) as f32;
        let y = (index / anim.columns * anim.frame_height) as f32;
        let frame = egui::vec2(anim.frame_width as f32, anim.frame_height as f32);
        // 采样范围收进半个像素，避免线性插值混入相邻帧。
        let uv = Rect::from_min_max(
            egui::pos2((x + 0.5) / width as f32, (y + 0.5) / height as f32),
            egui::pos2((x + frame.x - 0.5) / width as f32, (y + frame.y - 0.5) / height as f32),
        );
        (sheet, frame, uv)
    }
}

fn png(bytes: &[u8]) -> Result<PngDecoder<Cursor<&[u8]>>> {
    if !bytes.ends_with(b"\0\0\0\0IEND\xaeB`\x82") {
        return Err(fail("需要完整的静态 PNG"));
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(SIDE_LIMIT);
    limits.max_image_height = Some(SIDE_LIMIT);
    limits.max_alloc = Some(32 * 1024 * 1024);
    let decoder = PngDecoder::with_limits(Cursor::new(bytes), limits)?;
    if decoder.is_apng()? {
        return Err(fail("请用静态 PNG 排列动画帧"));
    }
    Ok(decoder)
}

#[derive(Clone, Default)]
pub(crate) struct Player {
    texture: Option<(Arc<[u8]>, TextureHandle)>,
}

impl Player {
    pub(crate) fn draw(&mut self, body: &Body, painter: &egui::Painter, bounds: Rect, state: PetState, age: f32) -> bool {
        let (sheet, frame, uv) = body.frame(state, age);
        if self.texture.as_ref().is_none_or(|(bytes, _)| !Arc::ptr_eq(bytes, &sheet.bytes)) {
            let Ok(decoded) = png(&sheet.bytes).and_then(|decoder| Ok(image::DynamicImage::from_decoder(decoder)?)) else {
                return false;
            };
            let rgba = decoded.into_rgba8();
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [rgba.width() as usize, rgba.height() as usize], rgba.as_raw(),
            );
            let texture = painter.ctx().load_texture("daozai-pet-body", image, egui::TextureOptions::LINEAR);
            crate::skin_paint::mark_colored(texture.id());
            self.texture = Some((sheet.bytes.clone(), texture));
        }
        let scale = (bounds.size() / frame).min_elem();
        let rect = Rect::from_center_size(bounds.center(), frame * scale);
        painter.image(self.texture.as_ref().unwrap().1.id(), rect, uv, Color32::WHITE);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, ImageFormat, RgbaImage};
    use serde_json::json;

    #[test]
    fn pet_body_validates_atlases_and_samples_frames() -> Result<()> {
        let mut png_bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(RgbaImage::new(24, 16)).write_to(&mut png_bytes, ImageFormat::Png)?;
        let mut entry = json!({
            "version": 1,
            "states": {
                "idle": {"image": "cat.png"},
                "hover": {"image": "cat.png", "animation": {
                    "frameWidth": 12, "frameHeight": 8, "columns": 2, "frameCount": 3, "fps": 10, "loop": false
                }}
            }
        });
        let mut reads = 0;
        let body = Body::read(&entry.to_string(), |name, _| {
            assert_eq!(name, "cat.png");
            reads += 1;
            Ok(png_bytes.get_ref().clone())
        })?;
        assert_eq!(reads, 1);
        let (_, size, full) = body.frame(PetState::Sleeping, 8.0);
        assert_eq!(size, egui::vec2(24.0, 16.0));
        assert_eq!(full.max, egui::pos2(1.0, 1.0));
        let (_, size, second) = body.frame(PetState::Curious, 0.11);
        assert_eq!(size, egui::vec2(12.0, 8.0));
        assert!(second.min.x > 0.5 && second.min.y < 0.5);
        let (_, _, last) = body.frame(PetState::Curious, 8.0);
        assert!(last.min.x < 0.5 && last.min.y > 0.5);
        assert_eq!(body.frame_delay(PetState::Curious, 0.0), Some(Duration::from_millis(100)));
        assert_eq!(body.frame_delay(PetState::Curious, 8.0), None);

        entry["states"]["hover"]["animation"]["loop"] = json!(true);
        let read = |_: &str, _: u64| Ok(png_bytes.get_ref().clone());
        let looped = Body::read(&entry.to_string(), read)?;
        assert_eq!(looped.frame(PetState::Curious, 0.31).2, looped.frame(PetState::Curious, 0.0).2);

        let animation = &mut entry["states"]["hover"]["animation"];
        animation["frameCount"] = json!(5);
        assert!(Body::read(&entry.to_string(), read).is_err());
        assert!(Body::read(r#"{"version":1,"states":{"hover":{"image":"cat.png"}}}"#, read).is_err());
        assert!(Body::read(r#"{"version":1,"states":{"idle":{"image":"../cat.png"}}}"#, read).is_err());
        assert!(Body::read(r#"{"version":1,"states":{"idle":{"image":"cat.png"}}}"#, |_, _| Ok(vec![1, 2])).is_err());
        Ok(())
    }
}
