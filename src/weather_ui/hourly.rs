use super::*;
use weather::Hour;

const FIRST_X: f32 = 60.0;
const STEP: f32 = 29.1;

fn column(at: i64, start: i64) -> f32 {
    FIRST_X + (at - start) as f32 / 3600.0 * STEP
}

fn wind_arrow(degrees: u32) -> &'static str {
    // 气象风向是来向，箭头指向风吹去的一侧。
    ["↓", "↙", "←", "↖", "↑", "↗", "→", "↘"][((degrees * 2 + 45) / 90 % 8) as usize]
}

fn wind_text(hour: &Hour) -> String {
    let arrow = hour.wind_dir.map(wind_arrow).unwrap_or("");
    match hour.wind_scale {
        Some(n) => crate::tr!("{arrow} {n}级", "{arrow} {n}";).trim_start().into(),
        None if !arrow.is_empty() => arrow.into(),
        None => "—".into(),
    }
}

pub(super) fn tooltip(snapshot: &weather::Snapshot, now: i64, point: egui::Pos2) -> Option<String> {
    if !(136.0..220.0).contains(&point.y) { return None; }
    let hours = snapshot.forecast_hours(now);
    let first = hours.first()?;
    let hour = hours.iter().find(|h| (point.x - column(h.at, first.at)).abs() <= STEP / 2.0)?;
    let mut fields = vec![format!("{:02}:00", hour.hour)];
    if let Some(code) = hour.code { fields.push(weather::describe(code).into()); }
    if let Some(t) = hour.temp { fields.push(temp_text(t)); }
    if let Some(p) = hour.rain { fields.push(crate::tr!("降水 {p}%", "Precip. {p}%";)); }
    if hour.wind_dir.is_some() || hour.wind_scale.is_some() {
        fields.push(crate::tr!("风力 {}", "Wind {}"; wind_text(hour)));
    }
    Some(fields.join(" · "))
}

pub(super) fn paint(c: &Card, snapshot: &weather::Snapshot, now: i64, t: f32) {
    let title_w = c.text(26.0, 134.0, crate::tr!("未来 12 小时", "Next 12 hours"), 10.0, W::Semibold, theme::WHITE, H::Left);
    c.text(394.0, 134.0, crate::tr!("七日预报 ›", "7-day forecast ›"), 9.0, W::Regular, theme::GRAY, H::Right);
    let hours = snapshot.forecast_hours(now);
    let Some(first) = hours.first() else {
        c.text(209.5, 183.0, crate::tr!("逐小时预报待更新", "Waiting for hourly forecast"), 11.0, W::Regular, theme::GRAY, H::Center);
        return;
    };
    let last = hours.last().unwrap();
    let mut event_label_x = 26.0 + title_w + 10.0;
    for sun in snapshot.sun_times.iter().chain(&snapshot.next_sun_times) {
        for (at, name) in [(sun.sunrise, crate::tr!("日出", "Sunrise")), (sun.sunset, crate::tr!("日落", "Sunset"))] {
            if at < now || at < first.at || at > last.at { continue; }
            let x = column(at, first.at);
            let label = format!("{name} {}", sun.clock(at));
            event_label_x += c.text(event_label_x, 133.5, &label, 8.0, W::Regular, SUN, H::Left) + 6.0;
            for y in [165.0, 169.0, 173.0, 177.0, 181.0, 185.0, 189.0, 193.0] {
                c.seg((x, y), (x, y + 1.5), 0.7, paint::alpha(SUN, 0.54));
            }
        }
    }
    let (lo, hi) = hours.iter().filter_map(|h| h.temp).fold((f32::MAX, f32::MIN), |(lo, hi), temp| (lo.min(temp), hi.max(temp)));
    let y_at = |temp: f32| 192.0 - (temp - lo) / (hi - lo).max(1.0) * 12.0;
    c.seg((24.0, 198.0), (395.0, 198.0), 0.6, Color32::from_white_alpha(24));
    c.text(25.0, 208.0, crate::tr!("降水", "Rain"), 8.5, W::Regular, RAIN, H::Left);
    c.text(25.0, 219.0, crate::tr!("风力", "Wind"), 8.5, W::Regular, theme::GRAY, H::Left);

    // 每对连续整点间作平滑插值；不跨过缺失的温度或小时连接折线。
    for pair in hours.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let (Some(ta), Some(tb)) = (a.temp, b.temp) else { continue; };
        if b.at - a.at != 3600 { continue; }
        let xa = column(a.at, first.at);
        let (ya, yb) = (y_at(ta), y_at(tb));
        let curve: [_; 7] = std::array::from_fn(|i| {
            let f = i as f32 / 6.0;
            (xa + f * STEP, ya + (yb - ya) * f * f * (3.0 - 2.0 * f))
        });
        let mut shade = egui::Mesh::default();
        for (i, &(x, y)) in curve.iter().enumerate() {
            shade.colored_vertex(c.pos(x, y), paint::alpha(SUN, 0.15));
            shade.colored_vertex(c.pos(x, 197.0), Color32::TRANSPARENT);
            if i > 0 {
                let j = 2 * i as u32;
                shade.add_triangle(j-2, j-1, j);
                shade.add_triangle(j-1, j+1, j);
            }
        }
        c.painter.add(egui::Shape::mesh(shade));
        c.path(&curve, 1.35, SUN);
    }
    for h in hours {
        let x = column(h.at, first.at);
        let current = h.at <= now && now < h.at + 3600;
        let label = if current { crate::tr!("现在", "Now").into() }
            else if h.hour == 0 && h.at > first.at { crate::tr!("明0时", "00h⁺").into() }
            else { crate::tr!("{}时", "{:02}h"; h.hour) };
        c.text(x, 147.0, &label, 8.5, if current { W::Semibold } else { W::Regular }, if current { theme::WHITE } else { theme::GRAY }, H::Center);
        if let Some(code) = h.code {
            let kind = weather::kind(code, h.day);
            if kind == Kind::Shower && !h.day {
                toned(c, || {
                    cloud(c, x, 158.0 - 1.0, 6.4, STORM, STORM_SHADE);
                    drops(c, x, 161.0, 7.4, 2, 0.34, RAIN, None, false);
                });
            } else {
                icon(c, x, 158.0, 15.0, kind);
            }
        } else {
            c.text(x, 161.0, "—", 9.0, W::Regular, theme::DIM, H::Center);
        }
        if let Some(temp) = h.temp {
            let y = y_at(temp);
            paint_temp(c, x, y - 4.0, &temp_text(temp), 9.8, W::Semibold, theme::WHITE, H::Center);
            if current {
                let glow = (t * 2.5).sin() * 0.5 + 0.5;
                c.circle(x, y, 2.9 + glow * 0.85, paint::alpha(SUN_LIGHT, 0.18 + glow * 0.30));
            }
            c.circle(x, y, if current { 2.05 } else { 1.55 }, if current { theme::WHITE } else { SUN });
        } else {
            c.text(x, 183.0, "—", 9.0, W::Regular, theme::DIM, H::Center);
        }
        let rain = h.rain.map(|p| format!("{p}%")).unwrap_or_else(|| "—".into());
        let wet = h.rain.is_some_and(|p| p >= 50);
        c.text(x, 208.0, &rain, 8.8, if wet { W::Semibold } else { W::Regular }, if wet { RAIN } else { theme::GRAY }, H::Center);
        c.text(x, 219.0, &wind_text(h), 8.0, W::Regular, theme::GRAY, H::Center);
    }
}
