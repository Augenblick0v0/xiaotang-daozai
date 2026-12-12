//! Presentation and navigation data. Never forward a transcript path to the OS.
use crate::task_scan::{Source, TaskItem};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskMeta {
    pub turn_id: String,
    pub originator: String,
    pub progress_source: String,
    pub progress_at_ms: i64,
    pub action: String,
    pub cached_input: Option<u64>,
    pub input_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub speed_samples: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskTarget {
    pub source: Source,
    pub id: String,
    pub originator: String,
    pub turn: String,
}

impl From<&TaskItem> for TaskTarget {
    fn from(item: &TaskItem) -> Self {
        Self {
            id: item.id.clone(),
            source: item.source,
            originator: item.meta.originator.clone(),
            turn: if item.meta.turn_id.is_empty() {
                item.started_ms.to_string()
            } else {
                item.meta.turn_id.clone()
            },
        }
    }
}

pub fn display_title(item: &TaskItem, hide_title: bool, hide_project: bool) -> String {
    if hide_title
        || item.title.trim().is_empty()
        || (hide_project
            && !item.project.is_empty()
            && item
                .title
                .to_lowercase()
                .contains(&item.project.to_lowercase()))
    {
        let tag = item
            .id
            .bytes()
            .fold(0u32, |n, b| n.wrapping_mul(31).wrapping_add(b as u32));
        format!("{} 任务 {:03}", item.source.short(), tag % 1000)
    } else {
        item.title.clone()
    }
}
