//! 从已安装包的 JSON 生成插件声明的只读设置区。
use super::{fail, present_value, Manifest, Package, Result};
use crate::extras::settings_hint;
use eframe::egui;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Section {
    title: String,
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    description: Option<String>,
    #[serde(default = "default_collapsed")]
    collapsed: bool,
    source: Source,
    label_field: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    value_fields: Vec<String>,
    #[serde(default = "default_separator")]
    separator: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Source {
    file: String,
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    rows: Option<String>,
}

pub(super) type Rows = Vec<(String, String)>;

fn default_collapsed() -> bool {
    true
}

fn default_separator() -> String {
    " ".into()
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.is_empty()
        && value == value.trim()
        && value.chars().count() <= limit
        && !value.chars().any(char::is_control)
}

pub(super) fn validate(manifest: &Manifest) -> Result<()> {
    let Some(sections) = &manifest.settings_info else {
        return Ok(());
    };
    if manifest.api < 2 || !(1..=4).contains(&sections.len()) {
        return Err(fail("settingsInfo 需要插件 API v2，须声明 1 至 4 个只读区"));
    }
    let mut titles = BTreeSet::new();
    for section in sections {
        let source = &section.source;
        let allowed_source = if manifest.is_wireless() {
            source.file == manifest.entry
        } else {
            manifest.runtime == "js" && manifest.data.contains(&source.file)
        };
        if !allowed_source {
            return Err(fail(
                "settingsInfo 须引用脚本插件已声明的 data 文件或无线兼容包入口",
            ));
        }
        let fields = &section.value_fields;
        if !valid_text(&section.title, 80)
            || !titles.insert(&section.title)
            || !section
                .description
                .as_deref()
                .is_none_or(|text| valid_text(text, 240))
            || !source
                .rows
                .as_deref()
                .is_none_or(|field| valid_text(field, 64))
            || !valid_text(&section.label_field, 64)
            || fields.len() > 3
            || fields.iter().collect::<BTreeSet<_>>().len() != fields.len()
            || fields.iter().any(|field| !valid_text(field, 64))
            || section.separator.chars().count() > 8
            || section.separator.chars().any(char::is_control)
        {
            return Err(fail("settingsInfo 的标题、说明、数据字段或分隔符无效"));
        }
    }
    Ok(())
}

pub(super) fn resolve(package: &Package, sections: &[Section]) -> Result<Vec<Rows>> {
    sections
        .iter()
        .map(|section| {
            let file = &section.source.file;
            let text = if package.manifest.is_wireless() {
                package.source.as_str()
            } else {
                package
                    .data
                    .get(file)
                    .map(String::as_str)
                    .ok_or_else(|| fail(&format!("只读设置区缺少数据文件 {file}")))?
            };
            let data: Value = serde_json::from_str(text)?;
            let data = match &section.source.rows {
                Some(key) => &data[key],
                None => &data,
            };
            let rows = data
                .as_array()
                .filter(|rows| rows.len() <= 256)
                .ok_or_else(|| {
                    fail(&format!(
                        "只读设置区「{}」需要至多 256 行的数组",
                        section.title
                    ))
                })?;
            rows.iter()
                .enumerate()
                .map(|(index, row)| {
                    resolve_row(section, row).ok_or_else(|| {
                        fail(&format!(
                            "只读设置区「{}」第 {} 行的数据字段无效",
                            section.title,
                            index + 1
                        ))
                    })
                })
                .collect()
        })
        .collect()
}

fn resolve_row(section: &Section, row: &Value) -> Option<(String, String)> {
    let row = row.as_object()?;
    let label = row
        .get(&section.label_field)?
        .as_str()
        .filter(|text| valid_text(text, 120))?;
    let values: Option<Vec<_>> = section
        .value_fields
        .iter()
        .map(|key| match row.get(key)? {
            Value::String(text) if valid_text(text, 120) => Some(text.clone()),
            value @ (Value::Number(_) | Value::Bool(_)) => Some(value.to_string()),
            _ => None,
        })
        .collect();
    Some((label.into(), values?.join(&section.separator)))
}

pub(super) fn show(ui: &mut egui::Ui, package: &Package) {
    let Some(sections) = &package.manifest.settings_info else {
        return;
    };
    let Ok(rows) = package.settings_info_rows() else {
        return;
    };
    for (section, rows) in sections.iter().zip(rows) {
        folding_section(ui, &section.title, section.collapsed, |ui| {
            if let Some(description) = &section.description {
                settings_hint(ui, description);
            }
            if rows.is_empty() {
                settings_hint(ui, "暂无条目");
                return;
            }
            settings_hint(ui, &format!("共 {} 项", rows.len()));
            draw_rows(
                ui,
                !section.value_fields.is_empty(),
                rows.iter()
                    .map(|(label, value)| (label.as_str(), value.as_str())),
            );
        });
    }
}

pub(super) fn folding_section(
    ui: &mut egui::Ui,
    title: &str,
    collapsed: bool,
    body: impl FnOnce(&mut egui::Ui),
) {
    egui::CollapsingHeader::new(egui::RichText::new(title).size(12.5))
        .id_salt(("settings-info", title))
        .default_open(!collapsed)
        .show(ui, body);
}

pub(super) fn draw_rows<'a, T: AsRef<str>>(
    ui: &mut egui::Ui,
    has_values: bool,
    rows: impl IntoIterator<Item = (&'a str, T)>,
) {
    let columns = if has_values { 2 } else { 1 };
    egui::Grid::new("settings-info-rows")
        .num_columns(columns)
        .min_row_height(18.0)
        .max_col_width(((ui.available_width() - 16.0) / columns as f32).max(1.0))
        .spacing([16.0, 6.0])
        .show(ui, |ui| {
            for (label, value) in rows {
                ui.add(egui::Label::new(egui::RichText::new(label).size(12.5)).wrap());
                if has_values {
                    settings_hint(ui, value.as_ref());
                }
                ui.end_row();
            }
        });
}
