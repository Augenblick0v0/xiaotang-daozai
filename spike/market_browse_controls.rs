use super::*;

pub(super) const TOOL_HEIGHT: f32 = 32.0;

pub(super) fn search_field(
    ui: &mut egui::Ui,
    id: egui::Id,
    query: &mut String,
    width: f32,
    hint: &str,
) -> egui::Response {
    let background = ui.painter().add(egui::Shape::Noop);
    let size = egui::vec2(width, TOOL_HEIGHT);
    let margin = egui::Margin {
        left: 32,
        right: 9,
        top: 0,
        bottom: 0,
    };
    let muted = muted_color(ui);
    let mut response = ui.add_sized(
        size,
        egui::TextEdit::singleline(query)
            .id(id)
            .frame(false)
            .margin(margin)
            .min_size(size)
            .font(egui::FontId::proportional(12.0))
            .vertical_align(egui::Align::Center)
            .hint_text(egui::RichText::new(hint).color(muted)),
    );
    response.rect = response.rect + margin;

    let fill = color(
        ui.ctx(),
        Color32::from_rgb(26, 26, 31),
        Color32::from_rgb(249, 250, 252),
    );
    let outline = color(
        ui.ctx(),
        Color32::from_rgb(75, 75, 85),
        Color32::from_rgb(200, 204, 216),
    );
    let accent = plugin_accent(ui);
    let border = if response.has_focus() {
        accent
    } else if response.hovered() {
        paint::mix(outline, accent, 0.35)
    } else {
        outline
    };
    let painter = ui.painter();
    painter.set(
        background,
        egui::epaint::RectShape::new(
            response.rect,
            8.0,
            fill,
            egui::Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        ),
    );
    let lens = egui::pos2(response.rect.left() + 15.0, response.rect.center().y - 1.0);
    let icon_stroke = egui::Stroke::new(1.4, muted);
    painter.circle_stroke(lens, 4.5, icon_stroke);
    painter.line_segment(
        [lens + egui::vec2(3.3, 3.3), lens + egui::vec2(7.0, 7.0)],
        icon_stroke,
    );
    response
}

pub(super) fn view_choices(ui: &mut egui::Ui, list: &mut bool, paged: &mut bool, english: bool) {
    let layouts = if english {
        ["Cards", "List"]
    } else {
        ["卡片", "列表"]
    };
    let modes = if english {
        ["Continuous", "Pages"]
    } else {
        ["连续滚动", "分页"]
    };
    let mut choices = [
        ("plugin-market-layout", list, layouts),
        ("plugin-market-browsing-mode", paged, modes),
    ];
    if ui.layout().prefer_right_to_left() {
        choices.reverse();
    }
    for (id, active, labels) in choices {
        if let Some(index) = segmented(
            ui,
            id,
            &labels.map(str::to_owned),
            *active as usize,
            &[],
            11.5,
        ) {
            *active = index == 1;
        }
    }
}
