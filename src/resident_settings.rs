use crate::{bar_layout::*,paint::{self,Card,H},resident_date::ResidentDay,theme::{self,W}};
use eframe::egui::{self,Color32,RichText,Rect,Pos2,Vec2};

impl crate::app::App {
    pub(crate) fn resident_order_settings(&mut self,ui:&mut egui::Ui){
        let defaults=if self.side() {[CLOCK,WEATHER,BLUETOOTH,BATTERY,PERFORMANCE,MUSIC,FOCUS,QUOTA,PET]}
            else if self.settings.show_battery {DEFAULT_ORDER}
            else {[QUOTA,PET,CLOCK,WEATHER,BATTERY,MUSIC,FOCUS,PERFORMANCE,BLUETOOTH]};
        let default: Vec<_> = defaults.into_iter().map(ResidentItem::Builtin).collect();
        #[cfg(feature="sdk-js")]
        let plugins: Vec<_> = self.plugins.pinned_items().map(|(id, name)| {
            (ResidentItem::Plugin(id.to_owned()), name.to_owned(), self.plugins.pinned_preview(id, ui))
        }).collect();
        #[cfg(feature="sdk-js")]
        let default: Vec<_> = default.into_iter().chain(plugins.iter().map(|(item, _, _)| item.clone())).collect();
        let mut order=self.settings.resident_order.clone();
        for item in &default {
            if !order.contains(item) { order.push(item.clone()); }
        }
        ui.horizontal(|ui|{
            ui.label(RichText::new(crate::tr!("常驻顺序", "Status item order")).color(ui.visuals().text_color()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                if ui.small_button(crate::tr!("恢复默认", "Reset")).clicked(){
                    self.settings.resident_order.clear();
                    order=default;
                    ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                }
            });
        });
        ui.add_space(12.0);
        let indices=self.quota_bar_indices();let count=indices.len();
        let weather_snapshot=self.weather_pill().cloned();
        let performance_width=self.settings.performance_bar.width(self.settings.performance_visible_metrics(),&self.settings.performance_metric_order);
        let performance_enabled=self.module_on(crate::app::PERFORMANCE_PAGE) && performance_width>0.0;
        let performance_width=if performance_enabled {performance_width}else{20.0};
        let mut layout=Layout::new(true,count.max(1),true,true,false,true,true);
        layout.add_performance(performance_width);
        let wireless_width=self.wireless_bar_width();
        layout.append_bluetooth(if wireless_width>0.0 {wireless_width}else{24.0});
        #[cfg(feature="sdk-js")]
        layout.append_pinned(
            &plugins.iter().map(|(_, _, display)| display.as_ref().map_or(84.0, |display| display.width(156.0))).collect::<Vec<_>>(),
            f32::INFINITY,
        );
        let entries: Vec<_> = order.iter().enumerate().filter_map(|(index, item)| {
            let slot = match item {
                ResidentItem::Builtin(slot) => *slot,
                #[cfg(feature="sdk-js")]
                ResidentItem::Plugin(_) => layout.pinned_slots().zip(&plugins)
                    .find_map(|(slot, (key, _, _))| (key == item).then_some(slot))?,
                #[cfg(not(feature="sdk-js"))]
                ResidentItem::Plugin(_) => return None,
            };
            Some((index, slot))
        }).collect();
        layout.reorder(&entries.iter().map(|&(_,slot)| slot).collect::<Vec<_>>());
        for (position,extra) in self.quota_balance_layout(ui.ctx()){layout.balance_tail(position,extra);}
        let now=chrono::Local::now();
        let clock_text=self.settings.clock_text(&now.format("%H:%M:%S").to_string());
        let clock=self.settings.show_clock.then_some(clock_text.as_str());
        let day=ResidentDay::new(self.settings.resident_date,now.date_naive());
        if let Some(day)=&day {
            layout.set_clock_width(day.group_width(ui.ctx(),clock));
        }else{
            if self.settings.clock_period!=0 { layout.widen_clock(40.0); }
            if self.settings.clock_seconds { layout.widen_clock(24.0); }
        }
        if let Some(extra)=self.weather_pill_extra(ui.ctx()){layout.widen(WEATHER,extra);}
        let strip_id=ui.id();
        let available=ui.available_width();
        let strip_width=available.max(layout.width*0.75+28.0);
        let scroll=strip_width>available+0.5;
        let draw_strip=|ui:&mut egui::Ui| {
            let (stage,_)=ui.allocate_exact_size(Vec2::new(strip_width,100.0),egui::Sense::hover());
            let visible=stage.intersect(ui.clip_rect());
            ui.painter().rect_filled(stage,10.0,Color32::from_rgb(19,25,36));
            let scale=((stage.width()-28.0)/layout.width).min(1.0);
            let origin=Pos2::new(stage.center().x-layout.width*scale/2.0,stage.top());
            // 预览跟随当前的皮肤与形状。
            let pill=self.settings.island_shape==crate::model::IslandShape::Pill;
            let origin=if pill{origin+Vec2::new(0.0,4.0)}else{origin};
            let body=Rect::from_min_size(origin,Vec2::new(layout.width*scale,30.0*scale));
            let fill=self.preview_fill();
            if pill {ui.painter().rect_filled(body,15.0*scale,fill);}
            else {crate::shape::fill(ui.painter(),body,8.0*scale,10.0*scale,12.0*scale,fill,1.0/ui.ctx().pixels_per_point());}
            if self.effective_skin().is_glass() {
                let rim=egui::Stroke::new(1.0_f32,Color32::from_white_alpha(60));
                if pill {ui.painter().rect_stroke(body,15.0*scale,rim,egui::StrokeKind::Inside);}
                else {
                    let edge=Rect::from_min_max(body.min+Vec2::new(0.5,0.0),body.max-Vec2::new(0.5,0.5));
                    ui.painter().add(egui::Shape::line(crate::shape::outline(edge,8.0*scale,10.0*scale,12.0*scale-0.5),rim));
                }
            }
            let content_from=crate::skin_paint::shape_count(ui.ctx(),ui.layer_id());
            let mut card=Card::new(ui,origin,stage);card.s=scale;
            let cx=layout.width/2.0;
            let pointer=ui.ctx().pointer_interact_pos();
            let dragged=egui::DragAndDrop::payload::<ResidentItem>(ui.ctx());
            let from=order.iter().position(|item|Some(item)==dragged.as_deref());
            let mut movement=None;
            if scroll && from.is_some() {
                if let Some(point)=pointer.filter(|point|visible.contains(*point)) {
                    let delta=if point.x<visible.left()+20.0 && stage.left()<visible.left() {8.0}
                        else if point.x>visible.right()-20.0 && stage.right()>visible.right() {-8.0}
                        else {0.0};
                    if delta!=0.0 {
                        ui.scroll_with_delta_animation(Vec2::new(delta,0.0),egui::style::ScrollAnimation::none());
                        ui.ctx().request_repaint();
                    }
                }
            }
            let label=|slot|match slot{
                CLOCK if day.is_some()=>if clock.is_some(){crate::tr!("时间和日期", "Time and date")}else{crate::tr!("日期", "Date")},
                CLOCK=>crate::tr!("时间", "Time"),BATTERY=>crate::tr!("电脑电量", "Computer Battery"),WEATHER=>crate::tr!("天气", "Weather"),QUOTA=>crate::tr!("AI 额度", "AI usage"),MUSIC=>crate::tr!("音乐", "Music"),FOCUS=>crate::tr!("专注", "Focus"),PERFORMANCE=>crate::tr!("系统性能", "System performance"),BLUETOOTH=>crate::tr!("无线设备电量", "Wireless Battery Levels"),_=>crate::tr!("吉祥物", "Mascot")};
            for (index,slot) in entries {
                let item=&order[index];
                #[cfg(feature="sdk-js")]
                let plugin=layout.pinned_slots().zip(&plugins).find_map(|(pin,plugin)|(pin==slot).then_some(plugin));
                let x=cx+layout.x[slot].unwrap();
                let width=match slot{QUOTA=>{
                    let left=layout.quota_slots().filter_map(|i|layout.x[i].map(|x|x-layout.widths[i]/2.0)).fold(f32::INFINITY,f32::min);
                    let right=layout.quota_slots().filter_map(|i|layout.x[i].map(|x|x+layout.widths[i]/2.0)).fold(f32::NEG_INFINITY,f32::max);
                    right-left
                },_=>layout.widths[slot]};
                let left=if slot==QUOTA{cx+layout.quota_slots().filter_map(|i|layout.x[i].map(|x|x-layout.widths[i]/2.0)).fold(f32::INFINITY,f32::min)}else{x-width/2.0};
                let rect=card.rect(left-5.0,1.0,width+10.0,28.0);
                let id=match item {
                    ResidentItem::Builtin(slot)=>strip_id.with(("resident-icon",slot)),
                    ResidentItem::Plugin(id)=>strip_id.with(("resident-plugin",id)),
                };
                let response=ui.interact(rect,id,egui::Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Grab);
                if response.drag_started() {response.dnd_set_drag_payload(item.clone());}
                if let (Some(from),Some(point))=(from,pointer){
                    // 跨过相邻组件的中心再换位，组件宽度不同也不会在指针停住时反复交换。
                    let crossed=if from<index {point.x>=rect.center().x}else{point.x<=rect.center().x};
                    if from!=index && crossed && rect.intersect(visible).contains(point) && ui.input(|i|i.pointer.primary_down()){
                        movement=Some((from,index));
                    }
                }
                let is_dragged=dragged.as_deref()==Some(item);
                let dx=if is_dragged{pointer.map(|p|((p.x-origin.x)/scale-(left+width/2.0)).clamp(-left,layout.width-left-width)).unwrap_or(0.0)}else{0.0};
                if is_dragged {ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);}
                else if response.hovered(){ui.painter().rect_filled(rect,6.0,Color32::from_white_alpha(18));}
                let active=match slot{CLOCK=>clock.is_some()||day.is_some(),BATTERY=>self.settings.show_battery&&self.resident_power.0.is_some(),WEATHER=>weather_snapshot.is_some(),PET=>self.pet_enabled()&&!self.side(),QUOTA=>count>0,MUSIC=>self.media.is_music(),FOCUS=>self.pomo.running,PERFORMANCE=>self.performance_on_bar(),BLUETOOTH=>wireless_width>0.0,
                    #[cfg(feature="sdk-js")]
                    _=>plugin.is_some_and(|(_,_,display)|display.is_some()),
                    #[cfg(not(feature="sdk-js"))]
                    _=>false};
                let c=card.shifted(dx,0.0).faded(if active||is_dragged{1.0}else{0.38}).ghost();
                match slot{
                    PERFORMANCE if performance_enabled=>self.paint_performance_bar(&c,x),
                    PERFORMANCE=>{c.arc(x,15.0,7.0,2.25,7.18,2.0,theme::GRAY);c.seg((x,15.0),(x+3.0,11.5),1.8,theme::WHITE);},
                    BATTERY=>paint::battery(&c,x,15.0,self.resident_power.0,self.resident_power.1,1.0),
                    CLOCK=>{
                        if let Some(day)=&day {
                            day.draw_group(&c,x,clock);
                        }else{
                            paint::clock(&c,x-paint::clock_width(&c,&clock_text,theme::size::PILL_CLOCK)/2.0,21.0,&clock_text,theme::size::PILL_CLOCK);
                        }
                    },
                    WEATHER=>if let Some(snapshot)=weather_snapshot.as_ref(){self.paint_pill_weather(&c,x,&layout,snapshot);}else{crate::weather_ui::icon(&c,x,15.0,16.0,crate::weather::Kind::Partly);},
                    PET=>self.pet.draw(&c,x,self.t,self.skin_palette()),
                    MUSIC=>paint::playback_bars(&c,x,15.0,self.t,self.media.playing,theme::WHITE),
                    FOCUS=>crate::focus_bar::draw(&c,x,15.0,self.t,&self.pomo,self.phase_secs(self.pomo.phase),false),
                    BLUETOOTH if wireless_width>0.0=>self.draw_wireless_bar(&c,cx,&layout),
                    BLUETOOTH=>{
                        c.ring(x,15.0,9.0,2.0,theme::GRAY);
                        paint::page_shortcut_icon(&c,crate::app::BLUETOOTH_PAGE,x,15.0,theme::WHITE);
                    },
                    QUOTA if count>0=>self.draw_quota_bar(&c,cx,&layout),
                    QUOTA=>{c.ring(x,15.0,10.0,2.0,theme::GRAY);c.text(x,18.0,"AI",7.0,W::Bold,theme::WHITE,H::Center);},
                    #[cfg(feature="sdk-js")]
                    _=>if let Some((_,name,display))=plugin {
                        if let Some(display)=display {
                            display.draw(&c,x,15.0,width,false,self.pinned_canvas_theme());
                        }else{
                            let name=c.fit(name,11.0,W::Semibold,width-6.0);
                            c.centered_text(x,15.0,&name,11.0,W::Semibold,theme::WHITE,H::Center);
                        }
                    },
                    #[cfg(not(feature="sdk-js"))]
                    _=>{},
                }
                if is_dragged {ui.painter().line_segment([Pos2::new(rect.center().x,body.bottom()+6.0),Pos2::new(rect.center().x,body.bottom()+12.0)],egui::Stroke::new(2.0,theme::BLUE));}
                #[cfg(feature="sdk-js")]
                let name=if let Some((_,name,_))=plugin {name.as_str()}else{label(slot)};
                #[cfg(not(feature="sdk-js"))]
                let name=label(slot);
                response.on_hover_text(name);
            }
            if let Some(palette)=self.skin_palette() {
                let end=crate::skin_paint::shape_count(ui.ctx(),ui.layer_id());
                crate::skin_paint::recolor_layer(ui.ctx(),ui.layer_id(),&[(content_from,end)],&palette);
            }
            if let Some((from,index))=movement{
                let item=order.remove(from);
                order.insert(index,item);
                self.settings.resident_order=order;
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
            }
            ui.painter().text(Pos2::new(visible.center().x,stage.bottom()-22.0),egui::Align2::CENTER_CENTER,crate::tr!("按住组件左右拖动", "Drag items left or right"),theme::font(11.0,W::Regular),Color32::from_gray(160));
        };
        if scroll {
            egui::ScrollArea::horizontal().id_salt("resident-strip").drag_to_scroll(false).show(ui,draw_strip);
        }else{
            draw_strip(ui);
        }
        ui.add_space(8.0);
        ui.label(RichText::new(crate::tr!("灰色图标为暂未显示的组件；位置会保留。", "Hidden items appear gray and retain their position.")).size(11.0).color(ui.visuals().weak_text_color()));
    }
}
