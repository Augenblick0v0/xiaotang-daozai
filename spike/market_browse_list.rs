//! 插件集市的列表行。
use super::*;

const ROW_CONTENT_HEIGHT: f32 = 72.0;

impl LocalPlugins {
    pub(super) fn market_list_row(
        &mut self,
        ui: &mut egui::Ui,
        catalog: &Arc<market::Catalog>,
        entry: &market::Entry,
        downloads: Option<u64>,
        read_only: bool,
    ) -> bool {
        let official = catalog.is_official();
        market_frame(ui)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                let width = ui.available_width();
                let size = egui::vec2(width, ROW_CONTENT_HEIGHT);
                ui.allocate_ui_with_layout(
                    size,
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_size(size);
                        let gap = 10.0;
                        ui.spacing_mut().item_spacing.x = gap;
                        let cover_width = (width * 0.18).clamp(52.0, 122.0);
                        let action_width = (width * 0.30).clamp(82.0, 110.0);
                        let text_width = (width - cover_width - action_width - gap * 2.0).max(0.0);

                        let cover = ui.allocate_ui_with_layout(
                            egui::vec2(cover_width, cover_width * 9.0 / 16.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| self.market_cover(ui, catalog, entry, egui::CornerRadius::same(6)),
                        );
                        if ui
                            .interact(
                                cover.response.rect,
                                ui.id().with("详情封面"),
                                egui::Sense::click(),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            select_detail(ui, &entry.id);
                        }

                        ui.allocate_ui_with_layout(
                            egui::vec2(text_width, 54.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.horizontal(|ui| {
                                    let badge_width = if official
                                        && entry
                                            .presentation
                                            .as_ref()
                                            .is_some_and(|info| info.official || info.sample)
                                    {
                                        64.0
                                    } else {
                                        0.0
                                    };
                                    ui.scope(|ui| {
                                        ui.set_max_width((text_width - badge_width).max(28.0));
                                        let title =
                                            egui::RichText::new(&entry.name).size(14.5).strong();
                                        if ui
                                            .add(egui::Button::new(title).frame(false).truncate())
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .on_hover_text(&entry.name)
                                            .clicked()
                                        {
                                            select_detail(ui, &entry.id);
                                        }
                                    });
                                    entry_badge(ui, catalog, entry);
                                });
                                let author = format!(
                                    "{} · v{}",
                                    entry_author(catalog, entry),
                                    entry.version
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&author)
                                            .size(11.0)
                                            .color(muted_color(ui)),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(author);
                                clamped_text(
                                    ui,
                                    entry_description(entry),
                                    12.0,
                                    1,
                                    muted_color(ui),
                                );
                            },
                        );

                        let action_height = if official && !read_only { 54.0 } else { 28.0 };
                        ui.allocate_ui_with_layout(
                            egui::vec2(action_width, action_height),
                            egui::Layout::top_down(egui::Align::Max),
                            |ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                if official {
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(action_width, 24.0),
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if !read_only {
                                                self.market_favorite_button(ui, entry);
                                            }
                                            download_count(ui, &compact(downloads)).on_hover_text(
                                                downloads.map_or_else(
                                                    || crate::tr!("暂无统计数据", "No statistics").to_owned(),
                                                    |count| crate::tr!("{} 次下载", "{} downloads"; count),
                                                ),
                                            );
                                        },
                                    );
                                }
                                !read_only
                                    && self.market_action_button(ui, catalog, entry, cover.inner)
                            },
                        )
                        .inner
                    },
                )
                .inner
            })
            .inner
    }
}
