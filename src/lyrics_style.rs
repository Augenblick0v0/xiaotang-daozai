//! Bounded, declarative lyrics styling. The pack never executes code or receives lyrics.
use crate::{lyrics::LyricsLine, paint::Card};
use eframe::egui::{self, Color32, Pos2};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StylePack {
    #[serde(default = "legacy_version")]
    pub(crate) version: u8,
    #[serde(default, deserialize_with="optional_color")]
    pub(crate) active: Option<Color32>,
    #[serde(default, deserialize_with="optional_color")]
    pub(crate) inactive: Option<Color32>,
    #[serde(default, deserialize_with="present")]
    pub(crate) island: Option<Surface>,
    #[serde(default, deserialize_with="present")]
    pub(crate) expanded: Option<Surface>,
}

fn legacy_version() -> u8 { 1 }

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all="camelCase")]
pub(crate) struct Surface {
    #[serde(default, deserialize_with="optional_color")]
    pub(crate) base: Option<Color32>,
    #[serde(default, deserialize_with="present")]
    pub(crate) highlight: Option<Highlight>,
    #[serde(default, deserialize_with="present")]
    pub(crate) opacity: Option<Track>,
    #[serde(default, deserialize_with="present")]
    pub(crate) offset_y: Option<Track>,
    #[serde(default, deserialize_with="present")]
    pub(crate) outline: Option<Outline>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Highlight {
    mode: Mode,
    #[serde(deserialize_with="stops")]
    colors: Vec<Color32>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all="camelCase")]
enum Mode { Line, Segment }

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outline {
    #[serde(deserialize_with="color")]
    color: Color32,
    width: f32,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Track {
    from: f32,
    to: f32,
    #[serde(default)]
    driver: Driver,
    #[serde(default)]
    easing: Easing,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all="camelCase")]
enum Driver { #[default] Line, Segment }

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all="camelCase")]
enum Easing { #[default] Linear, Smooth, Pulse }

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn rgb(s: &str) -> Option<Color32> {
    let s=s.strip_prefix('#')?;
    if s.len()!=6 || !s.bytes().all(|b|b.is_ascii_hexdigit()) {return None;}
    let n=u32::from_str_radix(s,16).ok()?;
    Some(Color32::from_rgb((n>>16) as u8,(n>>8) as u8,n as u8))
}

fn color<'de,D:serde::Deserializer<'de>>(d:D) -> std::result::Result<Color32,D::Error> {
    rgb(&String::deserialize(d)?).ok_or_else(||serde::de::Error::custom("expected #RRGGBB"))
}

fn present<'de,D:serde::Deserializer<'de>,T:Deserialize<'de>>(d:D) -> std::result::Result<Option<T>,D::Error> {
    T::deserialize(d).map(Some)
}

fn optional_color<'de,D:serde::Deserializer<'de>>(d:D) -> std::result::Result<Option<Color32>,D::Error> {
    color(d).map(Some)
}

fn stops<'de,D:serde::Deserializer<'de>>(d:D) -> std::result::Result<Vec<Color32>,D::Error> {
    Vec::<String>::deserialize(d)?.into_iter().map(|s|rgb(&s).ok_or_else(||serde::de::Error::custom("expected #RRGGBB"))).collect()
}

impl StylePack {
    pub(crate) fn decode(raw:&str) -> Result<Self> {
        let pack:Self=serde_json::from_str(raw)?;
        let surfaces=[pack.island.as_ref(),pack.expanded.as_ref()];
        if !matches!(pack.version,1|2)
            || pack.version==1 && surfaces.iter().any(Option::is_some)
            || pack.version==1 && pack.active.is_none() && pack.inactive.is_none()
            || pack.version==2 && surfaces.iter().all(Option::is_none) {
            return Err("invalid lyrics style version or empty style".into());
        }
        for s in surfaces.into_iter().flatten() {
            if s.base.is_none() && s.highlight.is_none() && s.opacity.is_none() && s.offset_y.is_none() && s.outline.is_none() {
                return Err("empty lyrics surface".into());
            }
            if s.highlight.as_ref().is_some_and(|h| !(1..=8).contains(&h.colors.len()))
                || s.opacity.is_some_and(|t|!t.in_range(0.25,1.0))
                || s.offset_y.is_some_and(|t|!t.in_range(-3.0,3.0))
                || s.outline.as_ref().is_some_and(|o|!(0.25..=1.5).contains(&o.width)) {
                return Err("lyrics style value out of range".into());
            }
        }
        Ok(pack)
    }
}

impl Track {
    fn in_range(self,lo:f32,hi:f32)->bool { (lo..=hi).contains(&self.from) && (lo..=hi).contains(&self.to) }
    fn sample(self,line:f32,segment:Option<f32>,animate:bool)->f32 {
        if !animate {return self.from;}
        let p=match self.driver { Driver::Line=>line, Driver::Segment=>segment.unwrap_or(0.0) };
        let p=match self.easing {
            Easing::Linear=>p,
            Easing::Smooth=>p*p*(3.0-2.0*p),
            Easing::Pulse=>(p*std::f32::consts::PI).sin().clamp(0.0,1.0),
        };
        self.from+(self.to-self.from)*p
    }
}

fn blend(a:Color32,b:Color32,p:f32)->Color32 {
    let x=a.to_array(); let y=b.to_array();
    let channel=|i:usize|(f32::from(x[i])+(f32::from(y[i])-f32::from(x[i]))*p).round() as u8;
    Color32::from_rgb(channel(0),channel(1),channel(2))
}
fn gradient(stops:&[Color32],p:f32)->Color32 {
    let cursor=p.clamp(0.0,1.0)*(stops.len()-1) as f32;
    let i=cursor.floor() as usize;
    blend(stops[i],stops[(i+1).min(stops.len()-1)],cursor-i as f32)
}

fn ratio(now:f32,from:f32,to:f32)->f32 {
    if now.is_finite() && to>from {((now-from)/(to-from)).clamp(0.0,1.0)} else {0.0}
}

type GlyphTiming = (f32, f32, f32);

fn segment_positions(line:&LyricsLine, now:f32) -> Vec<Option<GlyphTiming>> {
    if line.spans.is_empty() {return Vec::new();}
    let mut result=vec![None;line.text.len()];
    for span in &line.spans {
        let Some(text)=line.text.get(span.from..span.to) else {continue;};
        let progress=ratio(now*1000.0,span.start_ms as f32,span.end_ms as f32);
        let count=text.chars().count() as f32;
        for (index,(byte,_)) in text.char_indices().enumerate() {
            let i=index as f32;
            result[span.from+byte]=Some(((progress*count-i).clamp(0.0,1.0),i/count,(i+1.0)/count));
        }
    }
    result
}

fn segment_position(positions:&[Option<GlyphTiming>], byte:usize, rtl:bool) -> Option<GlyphTiming> {
    let (p,left,right)=positions.get(byte).copied().flatten()?;
    Some(if rtl {(p,right,left)}else{(p,left,right)})
}

pub(crate) const STYLED_TEXT_LIMIT: usize = 1024;

/// A display section stores the source offset even across bidirectional reordering or wrapping.
pub(crate) fn job(text:&str,font:egui::FontId,ink:Color32,max:f32,width:impl Fn(&str)->f32)
    -> (egui::text::LayoutJob,Vec<(usize,bool)>) {
    let mut job=egui::text::LayoutJob::default();
    job.wrap.max_width=max;
    let format=egui::TextFormat::simple(font,ink);
    let mut mapping=Vec::new();
    for (c,offset,rtl) in crate::rtl_text::display_wrapped_mapped(text,max,width) {
        job.append(c.encode_utf8(&mut [0;4]),0.0,format.clone());
        mapping.push((offset,rtl));
    }
    (job,mapping)
}

/// Reuse the native text layout and replace only glyph color/position. Font UVs and clipping
/// stay in the ordinary Galley path. No repaint is requested unless a visible track is moving.
pub(crate) fn draw(card:&Card,position:Pos2,galley:Arc<egui::Galley>,map:&[(usize,bool)],
    line:&LyricsLine,now:f32,end:f32,surface:&Surface,fallback:Color32,
    playing:bool,allow_motion:bool) {
    let p=ratio(now,line.t,end);
    let dynamic=allow_motion && ((now>=line.t && now<end &&
        [surface.opacity,surface.offset_y].into_iter().flatten().any(|t|matches!(t.driver,Driver::Line)))
        || line.spans.iter().any(|s| now*1000.0>=s.start_ms as f32 && now*1000.0<s.end_ms as f32)
        && (surface.highlight.as_ref().is_some_and(|h|matches!(h.mode,Mode::Segment))
            || surface.opacity.is_some() || surface.offset_y.is_some()));
    if playing && dynamic { card.ui.ctx().request_repaint_after(std::time::Duration::from_millis(33)); }
    let base=surface.base.unwrap_or(fallback);
    let timings=if allow_motion {segment_positions(line,now)}else{Vec::new()};
    let mut styled=(*galley).clone();
    for row in &mut styled.rows {
        let mut vertex=row.visuals.glyph_vertex_range.start;
        for glyph in &row.glyphs {
            if glyph.uv_rect.is_nothing() {continue;}
            let (byte,rtl)=map.get(glyph.section_index as usize).copied().unwrap_or((usize::MAX,false));
            let seg=segment_position(&timings,byte,rtl);
            let opacity=surface.opacity.map_or(1.0,|t|t.sample(p,seg.map(|s|s.0),allow_motion));
            let dy=surface.offset_y.map_or(0.0,|t|t.sample(p,seg.map(|s|s.0),allow_motion))*card.s;
            let glyph_left=glyph.pos.x;
            let glyph_width=glyph.advance_width.max(0.01);
            let Some(quad)=row.visuals.mesh.vertices.get_mut(vertex..vertex+4) else {break;};
            for v in quad {
                let x=((v.pos.x-glyph_left)/glyph_width).clamp(0.0,1.0);
                let color=match surface.highlight.as_ref() {
                    Some(h) if matches!(h.mode,Mode::Line) => gradient(&h.colors,(v.pos.x/galley.size().x.max(1.0)).clamp(0.0,1.0)),
                    Some(h) if allow_motion && seg.is_some() => {
                        let (done,l,r)=seg.unwrap();
                        let sample=if rtl {1.0-x}else{x};
                        let reveal=if done>=1.0 {1.0} else if done<=0.0 {0.0}
                            else { (done+(0.5-sample)*2.0*done.min(1.0-done)).clamp(0.0,1.0) };
                        blend(base,gradient(&h.colors,l+(r-l)*x),reveal)
                    }
                    _ =>base,
                };
                v.color=color.gamma_multiply(opacity);
                v.pos.y+=dy;
            }
            vertex+=4;
        }
        row.visuals.mesh_bounds=row.visuals.mesh.calc_bounds();
    }
    let styled=Arc::new(styled);
    if let Some(outline)=&surface.outline {
        let d=outline.width*card.s;
        for delta in [egui::vec2(-d,0.0),egui::vec2(d,0.0),egui::vec2(0.0,-d),egui::vec2(0.0,d)] {
            card.painter.galley_with_override_text_color(position+delta,styled.clone(),outline.color);
        }
    }
    card.painter.galley(position,styled,base);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lyrics_style_accepts_independent_combinations_and_legacy() {
        assert!(StylePack::decode(r##"{"active":"#AA00BB"}"##).is_ok());
        assert!(StylePack::decode(include_str!("../docs/plugins/examples/lyrics-style-high-contrast.json")).is_ok());
        let pack=StylePack::decode(r##"{"version":2,"island":{"base":"#DDDDDD","highlight":{"mode":"segment","colors":["#112233","#FF9900"]},"offsetY":{"from":0,"to":-2,"driver":"segment","easing":"pulse"}},"expanded":{"highlight":{"mode":"line","colors":["#FFFFFF"]},"outline":{"color":"#000000","width":1}}}"##).unwrap();
        assert!(matches!(pack.island.unwrap().highlight.unwrap().mode,Mode::Segment));
        assert!(matches!(pack.expanded.unwrap().highlight.unwrap().mode,Mode::Line));
        for invalid in [r#"{"version":3,"island":{}}"#,r#"{"version":2,"expanded":{}}"#,
            r#"{"version":2,"island":{"highlight":{"mode":"line","colors":[]}}}"#,
            r#"{"version":2,"island":{"offsetY":{"from":0,"to":50}}}"#,
            r#"{"active":null}"#] { assert!(StylePack::decode(invalid).is_err(),"{invalid}"); }
    }

    #[test]
    fn lyrics_style_uses_measured_spans_instead_of_guessing() {
        let mut line=LyricsLine{t:1.0,text:"你 know".into(),spans:vec![
            crate::lyrics::TimedSpan{from:0,to:3,start_ms:1000,end_ms:1100},
            crate::lyrics::TimedSpan{from:4,to:8,start_ms:1500,end_ms:2500},
        ]};
        assert_eq!(segment_position(&segment_positions(&line,1.5),0,false).unwrap().0,1.0);
        assert_eq!(segment_position(&segment_positions(&line,1.2),4,false).unwrap().0,0.0);
        assert_eq!(segment_position(&segment_positions(&line,2.0),6,false).unwrap().0,0.0);
        assert_eq!(segment_position(&segment_positions(&line,2.0),4,false).unwrap().0,1.0);
        assert_eq!(segment_position(&segment_positions(&line,2.0),4,true).unwrap(),(1.0,0.25,0.0));
        assert_eq!(segment_position(&segment_positions(&line,2.0),3,false),None);
        line.spans.clear();
        assert_eq!(segment_position(&segment_positions(&line,2.0),0,false),None);
    }
}

