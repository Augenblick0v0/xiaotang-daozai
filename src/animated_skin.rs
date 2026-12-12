use crate::model::{Dock, Skin};
use eframe::egui::{self, pos2, vec2, Color32, Pos2, Rect, Vec2};

pub(crate) const BASE: Color32 = Color32::from_rgb(16, 17, 22);
const PERIOD: f64 = 3.6;

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw(
    painter: &egui::Painter,
    rect: Rect,
    radius: f32,
    notch: Option<(Dock, f32, f32)>,
    skin: Skin,
    time: f64,
    brightness: f32,
    feather: f32,
) {
    let radius = radius.min(rect.width().min(rect.height()) * 0.5);
    match skin {
        Skin::StarRain => draw_rain(painter, rect, radius, time, brightness),
        Skin::DeepSea => {
            let phase = (time.rem_euclid(10.0) / 10.0) as f32 * std::f32::consts::TAU;
            shade_body(painter, rect, radius, notch, feather, &|x, y| {
                sea_haze(x, y, phase, brightness)
            });
            draw_bubbles(painter, rect, radius, phase, brightness);
        }
        _ => {}
    }
}

fn draw_rain(painter: &egui::Painter, rect: Rect, radius: f32, time: f64, brightness: f32) {
    draw_glow(painter, rect, radius, brightness);
    let count = (rect.width() / 5.5).round().clamp(6.0, 33.0) as u32;
    for index in 0..count {
        let (center, radius_px, opacity) = particle(rect, index, time);
        let halo = radius_px + 1.5;
        // 胶囊是刘海轮廓的内接范围，给光晕留出羽化空间。
        let opacity = opacity * brightness * halo_coverage(rect, radius, center, halo);
        if opacity < 0.018 {
            continue;
        }
        let [r, g, b] = if index % 3 == 2 {
            [248, 248, 255]
        } else {
            [116, 120, 219]
        };
        painter.circle_filled(
            center,
            halo,
            Color32::from_rgba_unmultiplied(r, g, b, (23.0 * opacity) as u8),
        );
        painter.circle_filled(
            center,
            radius_px,
            Color32::from_rgba_unmultiplied(r, g, b, (178.0 * opacity) as u8),
        );
    }
}

fn halo_coverage(rect: Rect, radius: f32, center: Pos2, halo: f32) -> f32 {
    let corner = (center - rect.center()).abs() - (rect.size() * 0.5 - Vec2::splat(radius));
    let distance = corner.max(Vec2::ZERO).length() + corner.x.max(corner.y).min(0.0) - radius;
    ((-distance - halo) * 0.7).clamp(0.0, 1.0)
}

fn shade_body(
    painter: &egui::Painter,
    rect: Rect,
    radius: f32,
    notch: Option<(Dock, f32, f32)>,
    feather: f32,
    light: &dyn Fn(f32, f32) -> Color32,
) {
    let (dock, flare, flare_h) = notch.unwrap_or((Dock::Top, 0.0, 0.5));
    let (map, frame) = crate::shape::EdgeMap::of(rect, dock);
    let mut rows = crate::shape::sections(frame, flare, flare_h, radius);
    if notch.is_none() {
        let mid = frame.center().y;
        rows.retain(|row| row.0 > mid && row.0 >= frame.bottom() - radius);
        let top = rows
            .iter()
            .rev()
            .map(|&(y, left, right)| (2.0 * mid - y, left, right))
            .collect::<Vec<_>>();
        rows.splice(..0, top);
    }
    let mut mesh = crate::shape::shade_mesh(frame, rows, feather, &|x, y| {
        let point = map.apply(pos2(x, y)) - rect.min;
        light(point.x / rect.width(), point.y / rect.height())
    });
    if dock != Dock::Top {
        for vertex in &mut mesh.vertices {
            vertex.pos = map.apply(vertex.pos);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn sea_haze(x: f32, y: f32, phase: f32, brightness: f32) -> Color32 {
    let mist = |cx: f32, cy: f32, width: f32, height: f32| {
        (1.0 - ((x - cx) / width).powi(2) - ((y - cy) / height).powi(2))
            .max(0.0)
            .powi(2)
    };
    let blue = 0.64 * mist(0.64, 0.95, 0.65, 0.73);
    let purple = 0.61 * mist(0.48 + 0.13 * (phase - 0.58).sin(), 1.10, 0.47, 0.84);
    let lilac = 0.27 * mist(0.39 + 0.10 * phase.sin(), 0.92, 0.35, 0.56);
    let channel = |base: u8, a: f32, b: f32, c: f32| {
        (f32::from(base) + brightness * (blue * a + purple * b + lilac * c)).clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(
        channel(16, 24.0, 75.0, 93.0),
        channel(17, 53.0, 37.0, 69.0),
        channel(22, 140.0, 143.0, 166.0),
    )
}

fn draw_bubbles(painter: &egui::Painter, rect: Rect, radius: f32, phase: f32, brightness: f32) {
    let swell = |angle: f32, sharpness: i32| (0.5 + 0.5 * (phase - angle).cos()).powi(sharpness);
    let surge = swell(2.58, 12) + 0.78 * swell(5.11, 18);
    let near = 0.13 + 0.87 * swell(-0.14, 5);
    let amount = (rect.width() / 3.6).round().clamp(12.0, 60.0) as u32;
    for i in 0..amount {
        let seed = i * 7;
        let offset = noise(seed) * std::f32::consts::TAU;
        let (sin, cos) = (offset + phase).sin_cos();
        let depth = 0.5 + 0.5 * sin;
        let x = 0.08 + 0.84 * noise(seed + 1) + (0.025 + 0.065 * noise(seed + 2)) * sin;
        let y =
            0.25 + 0.74 * noise(seed + 3) + (0.06 + 0.19 * noise(seed + 4)) * cos - 0.11 * surge;
        let center = rect.min + vec2(x * rect.width(), y * rect.height());
        let front = i % 6 == 0;
        let size = (0.39 + 0.75 * noise(seed + 5)) * (0.60 + 0.56 * depth);
        let size = if front { size * 2.2 } else { size };
        let halo = size + if front { 2.5 } else { 1.0 };
        let light = if front {
            near * 0.66
        } else {
            0.16 + 0.20 * near + 0.65 * surge
        };
        let opacity = brightness
            * light
            * (0.45 + 0.55 * noise(seed + 6))
            * halo_coverage(rect, radius, center, halo)
            * ((y - 0.18) * 4.0).clamp(0.0, 1.0);
        if opacity < 0.018 {
            continue;
        }
        painter.circle_filled(
            center,
            halo,
            Color32::from_rgba_unmultiplied(116, 88, 216, (80.0 * opacity) as u8),
        );
        painter.circle_filled(
            center,
            size,
            Color32::from_rgba_unmultiplied(207, 189, 255, (210.0 * opacity) as u8),
        );
    }
}

fn draw_glow(painter: &egui::Painter, rect: Rect, radius: f32, brightness: f32) {
    let center =
        rect.center_bottom() - vec2(0.0, (radius * 0.37).min(rect.height() * 0.23).max(1.5));
    let radii = vec2(rect.width() * 0.37, (rect.height() * 0.25).min(26.0));
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(
        center,
        Color32::from_rgba_unmultiplied(69, 71, 130, (108.0 * brightness) as u8),
    );
    for step in 0..=24 {
        let angle = std::f32::consts::TAU * step as f32 / 24.0;
        let (sin, cos) = angle.sin_cos();
        let vertical = if sin < 0.0 {
            radii.y
        } else {
            rect.bottom() - center.y
        };
        mesh.colored_vertex(
            center + vec2(radii.x * cos, vertical * sin),
            Color32::TRANSPARENT,
        );
        if step > 0 {
            mesh.add_triangle(0, step, step + 1);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn particle(rect: Rect, index: u32, time: f64) -> (Pos2, f32, f32) {
    let seed = index * 5;
    let phase = (time / PERIOD + f64::from(noise(seed))).rem_euclid(1.0) as f32;
    let height = rect.height() * (0.32 + 0.68 * noise(seed + 1));
    let x = rect.left() + rect.width() * (0.08 + 0.84 * noise(seed + 2));
    let drift = (noise(seed + 3) - 0.5) * (rect.width() * 0.07).min(10.0);
    let y = rect.top() + height * phase * (0.72 + 0.28 * phase);
    let radius = (0.37 + 0.68 * noise(seed + 4)) * (0.68 + 0.40 * phase);
    let opacity = (phase / 0.16).min(1.0) * (1.0 - phase).sqrt();
    (pos2(x + drift * phase, y), radius, opacity)
}

fn noise(seed: u32) -> f32 {
    let bits = seed.wrapping_add(1).wrapping_mul(0x9E37_79B9);
    let bits = (bits ^ (bits >> 16)).wrapping_mul(0x85EB_CA6B);
    (bits >> 8) as f32 / 16_777_216.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sea_light_keeps_its_color_as_it_moves() {
        let sea = sea_haze(0.6, 0.88, 0.0, 1.0);
        assert!(sea.b() > sea.r() && sea.b() > sea.g());
        assert_ne!(sea, sea_haze(0.6, 0.88, 3.0, 1.0));
        assert_eq!(sea_haze(0.5, 0.03, 0.0, 1.0), BASE);
    }

    #[test]
    fn motes_fall_in_screen_coordinates_and_fade_before_wrapping() {
        for size in [vec2(164.0, 28.0), vec2(28.0, 164.0), vec2(430.0, 184.0)] {
            let rect = Rect::from_min_size(pos2(20.0, 30.0), size);
            for index in 0..33 {
                let start = -PERIOD * f64::from(noise(index * 5));
                let (first, _, _) = particle(rect, index, start + 0.2 * PERIOD);
                let (later, _, _) = particle(rect, index, start + 0.7 * PERIOD);
                let (_, _, ending) = particle(rect, index, start + 0.9999 * PERIOD);
                let (_, _, restart) = particle(rect, index, start + PERIOD);
                assert!(later.y > first.y && rect.contains(first) && rect.contains(later));
                assert!(ending < 0.02 && restart < 0.02);
            }
        }
    }
}
