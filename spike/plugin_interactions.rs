//! 脚本按钮、专注事件和提醒共用插件的串行执行队列。

use super::*;
use crate::{
    paint::Card,
    plugin_canvas::{live::Hit, Kind, Node},
    plugin_canvas_ui::{LiveOptions, LiveResult},
    plugin_status::{valid_text, StatusState},
    plugin_status_ui::{self, ClickTarget, Interaction, InteractionResponse},
};
use eframe::egui;
use std::collections::{BTreeSet, VecDeque};
use url::{Host, Url};

const MAX_QUEUED_STATUS_ACTIONS: usize = 12;

// 表单仍以普通对象的方式传给脚本。只记录本次读取的字段，用来区分保存与无关操作。
pub(super) const ACTION_WITH_FORM_READS: &str = r#"(() => {
    const read = new Set();
    const own = Object.prototype.hasOwnProperty;
    __input.action.form = new Proxy(__input.action.form, {
        get(form, key, receiver) {
            if (own.call(form, key)) read.add(key);
            return Reflect.get(form, key, receiver);
        }
    });
    const output = JSON.stringify(action(__input));
    return JSON.stringify([output, Array.from(read)]);
})()"#;

// This surface is constrained by the painted island (including bottom/side placement),
// never by the transparent native viewport.
fn draw_island_prompt<R>(card: &Card, id: &str, contents: impl FnOnce(&mut egui::Ui, f32) -> R) -> Option<R> {
    let clip = card.painter.clip_rect();
    if clip.width() < 170.0 || clip.height() < 126.0 {
        return None;
    }
    let min = card.to_local(clip.min);
    let max = card.to_local(clip.max);
    card.fill(min.x, min.y, max.x - min.x, max.y - min.y, 12.0, egui::Color32::from_black_alpha(180));
    let size = egui::vec2((clip.width() - 20.0).min(310.0), (clip.height() - 16.0).min(189.0));
    let bounds = egui::Rect::from_center_size(clip.center(), size);
    Some(egui::Area::new(egui::Id::new(id))
        .order(egui::Order::Foreground)
        .fixed_pos(bounds.min)
        .constrain_to(bounds)
        .show(card.ui.ctx(), |ui| {
            ui.set_clip_rect(bounds);
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width(bounds.width() - 22.0);
                contents(ui, bounds.height())
            }).inner
        }).inner)
}

fn apply_multiline_draft(status: &mut PluginStatus, form: &Values) {
    for field in status.fields.iter_mut().filter(|field| field.multiline) {
        if let Some(value) = form.get(&field.key) {
            field.value = Some(value.clone());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) enum EventName {
    #[serde(rename = "focus.finished")]
    FocusFinished,
    #[serde(rename = "device.use")]
    DeviceUse,
    #[serde(rename = "keyboard.key")]
    KeyboardKey,
    #[serde(rename = "selection.triggered")]
    SelectionTriggered,
}

#[derive(Clone, Serialize)]
pub(super) struct FocusFinished {
    name: EventName,
    id: String,
    at: i64,
    minutes: u32,
    #[serde(skip)]
    sequence: u64,
}

impl FocusFinished {
    fn new(at: i64, minutes: u32) -> Self {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
        Self {
            name: EventName::FocusFinished,
            id: format!("{at}-{sequence}"),
            at,
            minutes,
            sequence,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(super) struct PinnedEntry {
    view: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    item: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinnedActionResult {
    Copied,
    Opened,
    Queued,
    NeedsPage,
    Unavailable,
}

pub(super) enum Call {
    Refresh,
    Action { id: String, form: Values, entry: Option<PinnedEntry> },
    Interaction { id: String, form: Values, outcome: InteractionOutcome, entry: Option<PinnedEntry> },
    Event(FocusFinished),
    HostEvent(EventName, Value),
    #[cfg(windows)]
    WriteResult { id: String, result: Value },
    #[cfg(windows)]
    Selection { started: std::time::Instant, text: String },
}

impl Call {
    pub(super) fn action(&self) -> Option<(&str, &Values)> {
        match self {
            Self::Action { id, form, .. } | Self::Interaction { id, form, .. } => Some((id, form)),
            _ => None,
        }
    }

    pub(super) fn pinned_entry<'a>(&'a self, current: Option<&'a PinnedEntry>) -> Option<&'a PinnedEntry> {
        match self {
            Self::Action { entry, .. } | Self::Interaction { entry, .. } => entry.as_ref(),
            _ => current,
        }
    }

    #[cfg(windows)]
    pub(super) fn can_request_host_launch(&self) -> bool {
        matches!(self, Self::Action { .. })
    }

    #[cfg(windows)]
    pub(super) fn write_action_id(&self) -> Option<&str> {
        match self { Self::Action { id, .. } => Some(id), _ => None }
    }

    pub(super) fn host_event_id(&self, name: EventName) -> Option<&str> {
        match self {
            Self::HostEvent(event, payload) if *event == name => payload["id"].as_str(),
            _ => None,
        }
    }

    pub(super) fn prepare(self, input: &mut Value) -> &'static str {
        match self {
            Self::Refresh => "JSON.stringify(refresh(__input))",
            Self::Action { id, form, .. } => {
                input["action"] = json!({ "id": id, "form": form });
                "JSON.stringify(action(__input))"
            }
            Self::Interaction { id, form, outcome, .. } => {
                input["action"] = json!({ "id": id, "form": form, "interaction": outcome });
                "JSON.stringify(action(__input))"
            }
            #[cfg(windows)]
            Self::WriteResult { id, result } => {
                input["action"] = json!({ "id": id, "form": {}, "lastWrite": result });
                "JSON.stringify(action(__input))"
            }
            Self::Event(event) => {
                input["event"] = json!(event);
                "JSON.stringify(event(__input))"
            }
            Self::HostEvent(name, mut event) => {
                event["name"] = json!(name);
                input["event"] = event;
                "JSON.stringify(event(__input))"
            }
            #[cfg(windows)]
            Self::Selection { text, .. } => {
                input["event"] = json!({
                    "name": EventName::SelectionTriggered, "at": chrono::Utc::now().timestamp(), "text": text,
                });
                "JSON.stringify(event(__input))"
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScriptNotice {
    id: String,
    title: String,
    body: Option<String>,
    icon: Option<String>,
}

impl ScriptNotice {
    pub(super) fn validate(&mut self, logs: &mut Vec<String>) -> Result<()> {
        if !valid_text(&self.id, 128) {
            return Err(fail("notice.id 需要 1 至 128 个字符，不能只含空白或包含控制字符"));
        }
        if !valid_text(&self.title, 40) {
            return Err(fail("notice.title 需要 1 至 40 个字符，不能只含空白或包含控制字符"));
        }
        if self.icon.as_deref().is_some_and(|icon| crate::plugin_setting_catalog::icon_path(icon).is_none()) {
            return Err(fail("notice.icon 须使用内置画布图标名称"));
        }
        if let Some(body) = &mut self.body {
            if body.chars().any(|ch| ch != '\n' && ch.is_control()) {
                return Err(fail("notice.body 只允许换行和普通文本"));
            }
            if let Some((end, _)) = body.char_indices().nth(120) {
                logs.push(format!("notice.body 共 {} 字，已截取前 120 字", body.chars().count()));
                body.truncate(end);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct NoticeHistory {
    ids: BTreeSet<String>,
    last_ms: Option<i64>,
}

impl NoticeHistory {
    pub(super) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    #[cfg(windows)]
    fn accept(&mut self, id: &str, now_ms: i64) -> bool {
        if self
            .last_ms
            .is_some_and(|last| now_ms.saturating_sub(last) < 60_000)
            || !self.ids.insert(id.to_owned())
        {
            return false;
        }
        self.last_ms = Some(now_ms);
        true
    }
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(super) enum InteractionOutcome {
    Confirm { button: String },
    Cancel,
    Timeout,
}

struct PluginPrompt {
    plugin_id: String,
    revision: u64,
    action: String,
    form: Values,
    card: crate::plugin_status::StatusInteraction,
    opened_at_ui_time: f64,
    created: std::time::Instant,
}

struct BrowserLinkRequest {
    plugin_id: String,
    revision: u64,
    url: Url,
    opened_at_ui_time: f64,
    created: std::time::Instant,
}

pub(super) struct FormDraft {
    revision: u64,
    values: Values,
}

#[derive(Default)]
pub(super) struct InteractionState {
    browser_link: Option<BrowserLinkRequest>,
    prompt: Option<PluginPrompt>,
    pub(super) revision: u64,
    pub(super) forms: BTreeMap<String, FormDraft>,
    pub(super) action_repaint: Option<egui::Context>,
    pub(super) action_changed: bool,
    pub(super) notices: BTreeMap<String, ScriptNotice>,
    calls: BTreeMap<String, VecDeque<Call>>,
    pinned_entry: Option<(String, PinnedEntry)>,
    pinned_actions: BTreeSet<String>,
    pinned_action_results: VecDeque<bool>,
    last_event: u64,
}

impl InteractionState {
    pub(super) fn entry_for(&self, id: &str) -> Option<&PinnedEntry> {
        self.pinned_entry.as_ref().filter(|(owner, _)| owner == id).map(|(_, entry)| entry)
    }

    pub(super) fn update_form(
        &mut self,
        id: &str,
        previous: Option<&PluginStatus>,
        status: Option<&PluginStatus>,
        background: bool,
        submitted: Option<(&Values, &BTreeSet<String>)>,
    ) {
        let Some(status) = status.filter(|status| (background || submitted.is_some()) && !status.fields.is_empty()) else {
            self.forms.remove(id);
            return;
        };
        if let Some(draft) = self.forms.get_mut(id) {
            let before = draft.values.len();
            draft.values.retain(|key, value| {
                let Some(field) = status.fields.iter().find(|field| field.key == *key && field.accepts(value)) else {
                    return false;
                };
                let Some((sent, reads)) = submitted else { return true; };
                let Some(old) = previous.and_then(|status| status.fields.iter().find(|field| field.key == *key)) else {
                    return false;
                };
                if old.label != field.label || old.multiline != field.multiline {
                    return false;
                }
                if sent.get(key).is_some_and(|submitted| submitted != value) {
                    return true;
                }
                let failed=matches!(status.state, StatusState::Error | StatusState::Offline);
                (failed || !reads.contains(key))
                    && old.value.as_deref().unwrap_or_default() == field.value.as_deref().unwrap_or_default()
            });
            if before != 0 && draft.values.is_empty() {
                self.forms.remove(id);
            }
        }
    }

    fn refresh_view(&mut self, id: &str) {
        self.forms.remove(id);
        let queue = self.calls.entry(id.to_owned()).or_default();
        if !queue.iter().any(|call| matches!(call, Call::Refresh)) {
            queue.push_back(Call::Refresh);
        }
    }

    pub(super) fn finish_pinned_action(&mut self, id: &str, succeeded: bool) {
        if self.pinned_actions.remove(id) {
            self.pinned_action_results.push_back(succeeded);
        }
    }

    pub(super) fn holds_page(&self, id: &str) -> bool {
        self.browser_link.as_ref().is_some_and(|request| request.plugin_id == id)
            || self.prompt.as_ref().is_some_and(|prompt| prompt.plugin_id == id)
    }

    pub(super) fn has_call(&self, id: &str) -> bool {
        self.calls.contains_key(id)
    }

    fn can_queue_status_action(&self, id: &str) -> bool {
        self.calls.get(id).is_none_or(|queue| queue.len() < MAX_QUEUED_STATUS_ACTIONS)
    }

    #[cfg(windows)]
    pub(super) fn queue_selection(&mut self, id: String, started: std::time::Instant, text: String) {
        let queue = self.calls.entry(id).or_default();
        queue.retain(|call| !matches!(call, Call::Selection { .. }));
        queue.push_back(Call::Selection { started, text });
    }

    #[cfg(windows)]
    pub(super) fn discard_selections(&mut self, active: Option<&str>) {
        self.calls.retain(|id, queue| {
            queue.retain(|call| match call {
                Call::Selection { started, .. } => active == Some(id.as_str())
                    && started.elapsed() < super::plugin_selection::MAX_AGE,
                _ => true,
            });
            !queue.is_empty()
        });
    }

    pub(super) fn pop_call(&mut self, id: &str) -> Call {
        let Some(queue) = self.calls.get_mut(id) else {
            return Call::Refresh;
        };
        let call = queue.pop_front().unwrap();
        if queue.is_empty() {
            self.calls.remove(id);
        }
        call
    }

    pub(super) fn forget(&mut self, id: &str) {
        self.pinned_actions.remove(id);
        if self.entry_for(id).is_some() {
            self.pinned_entry = None;
        }
        self.calls.remove(id);
        self.forms.remove(id);
        self.notices.remove(id);
        if self.browser_link.as_ref().is_some_and(|request| request.plugin_id == id) {
            self.browser_link = None;
        }
        if self.prompt.as_ref().is_some_and(|prompt| prompt.plugin_id == id) {
            self.prompt = None;
        }
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.pinned_actions.retain(|id| keep(id));
        if self.pinned_entry.as_ref().is_some_and(|(id, _)| !keep(id)) {
            self.pinned_entry = None;
        }
        self.calls.retain(|id, _| keep(id));
        self.forms.retain(|id, _| keep(id));
        self.notices.retain(|id, _| keep(id));
        if self.browser_link.as_ref().is_some_and(|request| !keep(&request.plugin_id)) {
            self.browser_link = None;
        }
        if self.prompt.as_ref().is_some_and(|prompt| !keep(&prompt.plugin_id)) {
            self.prompt = None;
        }
    }
}

impl Manifest {
    pub(super) fn has_capability(&self, name: &str) -> bool {
        self.capabilities
            .iter()
            .any(|capability| capability == name)
    }

    fn subscribes_to(&self, name: EventName) -> bool {
        self.events.as_ref().is_some_and(|events| events.contains(&name))
    }

    pub(super) fn declares_device_use(&self) -> bool {
        self.subscribes_to(EventName::DeviceUse)
    }

    // 只有已声明的精确域名可以跳过确认。新能力不授予 HTTP 读取权限。
    fn open_action_url(&self, raw: &str) -> Option<(Url, bool)> {
        #[cfg(not(windows))]
        let _ = raw;
        #[cfg(not(windows))]
        return None;
        #[cfg(windows)]
        self.windows_action_url(raw)
    }

    #[cfg(windows)]
    fn windows_action_url(&self, raw: &str) -> Option<(Url, bool)> {
        if raw.len() > 2048
            || raw.chars().any(|ch| ch.is_control() || ch == '\\')
            || !raw.get(..8)?.eq_ignore_ascii_case("https://")
            || raw[8..].split(['/', '?', '#']).next().is_none_or(|authority| {
                authority.is_empty() || authority.contains('@')
            })
        {
            return None;
        }
        let url = Url::parse(raw).ok()?;
        let Host::Domain(host) = url.host()? else {
            return None;
        };
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some()
            || url.port_or_known_default() != Some(443)
        {
            return None;
        }
        let listed = self.network.as_ref().is_some_and(|network| {
            network.hosts.iter().any(|allowed| allowed.eq_ignore_ascii_case(host))
        });
        if listed {
            return Some((url, false));
        }

        // 非白名单地址只能走用户确认。拒绝本机名、IP 字面量与非标准端口。
        let domain = host.trim_end_matches('.');
        (self.has_capability("browser.open")
            && !raw.chars().any(char::is_whitespace)
            && super::source_https::valid_host(domain)
            && !domain.ends_with(".localhost")
            && !domain.ends_with(".local"))
        .then_some((url, true))
    }

    pub(super) fn check_action_links(&self, status: &PluginStatus) -> Result<()> {
        let links = status.actions.iter().filter_map(|action| action.open.as_deref())
            .chain(status.items.iter().filter_map(|item| item.open.as_deref()));
        for link in links {
            if self.open_action_url(link).is_none() {
                return Err(fail("动作链接须为允许的 HTTPS 地址；未声明域名需要 browser.open"));
            }
        }
        Ok(())
    }

    pub(super) fn check_canvas_actions(&self, nodes: &[Node]) -> Result<()> {
        for node in nodes {
            if let Some(hit) = &node.hit {
                if !self.has_capability("action") {
                    return Err(fail("画布的点击区域需要声明 action"));
                }
                if let Hit::Open(url) = hit {
                    if self.open_action_url(url).is_none() {
                        return Err(fail("动作链接须为允许的 HTTPS 地址；未声明域名需要 browser.open"));
                    }
                }
            }
            if let Kind::Group { group, .. } = &node.kind {
                self.check_canvas_actions(group)?;
            }
        }
        Ok(())
    }
}

impl Record {
    pub(super) fn subscribes_to(&self, name: EventName) -> bool {
        self.package.as_ref().is_some_and(|package| package.manifest.subscribes_to(name))
    }

    pub(super) fn owner_on(&self, tasks_on: bool, calendar_on: bool, quota_on: bool) -> bool {
        let Some(package) = &self.package else {
            return false;
        };
        match package.manifest.owner.as_str() {
            "tasks" => tasks_on && !package.manifest.is_retired_lunar_preview(),
            "calendar" => calendar_on,
            "quota" => quota_on,
            "pages" => package.manifest.is_pinned_component()
                && (self.source_kind().is_none() || self.source_grant().is_some()),
            "status" => {
                !self.status_page_disabled
                    && (!package.manifest.requires_read_source() || self.source_grant().is_some())
            }
            _ => false,
        }
    }
}

impl LocalPlugins {
    pub(crate) fn open_pinned_entry(&mut self, id: &str, view: &str, item: Option<&str>) -> bool {
        if self.status_page(id).is_none() || self.island_prompt_pending() || !self.pinned.offers_primary(id, |primary| {
            matches!(primary, PinnedPrimary::View { view: offered, item: key } if offered == view && key.as_deref() == item)
        }) {
            return false;
        }
        let entry = PinnedEntry { view: view.to_owned(), item: item.map(str::to_owned) };
        if self.interactions.entry_for(id) != Some(&entry) {
            self.clear_pinned_entry();
            self.interactions.pinned_entry = Some((id.to_owned(), entry));
            self.status.remove(id);
            self.interactions.refresh_view(id);
        }
        true
    }

    pub(crate) fn clear_pinned_entry(&mut self) {
        if let Some((id, _)) = self.interactions.pinned_entry.take() {
            self.status.remove(&id);
            self.interactions.refresh_view(&id);
        }
    }

    pub(crate) fn submit_pinned_action(&mut self, ctx: &egui::Context, id: &str, action: &str, label: &str) -> PinnedActionResult {
        use PinnedActionResult::*;
        if !self.pinned.offers_primary(id, |primary| {
            matches!(primary, PinnedPrimary::Action { action: offered, label: name } if offered == action && name == label)
        }) {
            return Unavailable;
        }
        let Some(Ok((revision, status))) = self.status.get(id) else { return Unavailable };
        let Some((index, button)) = status.actions.iter().enumerate().find(|(_, button)| button.id == action && button.label == label)
            else { return Unavailable };
        let result = if button.copy.is_some() { Copied } else if button.open.is_some() { Opened } else { Queued };
        if result == Queued && !self.action_available(id) {
            return Unavailable;
        }
        if !self.submit_action(ctx, id, *revision, ClickTarget::Button(index)) {
            return Unavailable;
        }
        if self.island_prompt_pending() { return NeedsPage; }
        if result == Queued {
            self.interactions.pinned_actions.insert(id.to_owned());
        }
        result
    }

    pub(crate) fn take_action_update(&mut self) -> bool {
        std::mem::take(&mut self.interactions.action_changed)
    }

    pub(crate) fn has_queued_status_action(&self) -> bool {
        self.interactions.calls.values().any(|queue| queue.iter().any(|call| call.action().is_some()))
    }

    pub(crate) fn take_pinned_action_result(&mut self) -> Option<bool> {
        self.interactions.pinned_action_results.pop_front()
    }

    #[cfg(windows)]
    pub(super) fn device_use_granted(&self, id: &str) -> bool {
        self.records.get(id).is_some_and(|record| {
            record.device_use_granted && record.subscribes_to(EventName::DeviceUse)
        })
    }

    #[cfg(windows)]
    pub(super) fn set_device_use_grant(&mut self, id: &str, enabled: bool) -> Result<()> {
        let mut record = self.installed(id)?;
        if !record.subscribes_to(EventName::DeviceUse) {
            return Err(fail("此插件未声明摄像头和麦克风的使用状态事件"));
        }
        if record.device_use_granted != enabled {
            record.device_use_granted = enabled;
            self.put(id, record)?;
            self.forget_view(id);
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(super) fn tick_device_use(&mut self, tasks_on: bool, calendar_on: bool, quota_on: bool) {
        let subscribers = self.records.iter().filter_map(|(id, record)| {
            (record.enabled && record.device_use_granted && record.subscribes_to(EventName::DeviceUse)
                && record.owner_on(tasks_on, calendar_on, quota_on)).then(|| id.clone())
        }).collect();
        for (id, snapshot) in self.device_use.poll(subscribers) {
            self.queue_host_event(&id, EventName::DeviceUse, snapshot);
        }
    }

    pub(super) fn queue_host_event(&mut self, id: &str, name: EventName, event: Value) -> bool {
        if name == EventName::SelectionTriggered {
            return false;
        }
        if !self.records.get(id).is_some_and(|record| record.enabled && record.subscribes_to(name)) {
            return false;
        }
        #[cfg(windows)]
        if name == EventName::DeviceUse && !self.device_use_granted(id) {
            return false;
        }
        #[cfg(not(windows))]
        if name == EventName::DeviceUse {
            return false;
        }
        let queue = self.interactions.calls.entry(id.to_owned()).or_default();
        if let Some(Call::HostEvent(_, waiting)) = queue.iter_mut().find(|call| {
            matches!(call, Call::HostEvent(queued, _) if *queued == name)
        }) {
            let was_snapshot = name == EventName::DeviceUse && waiting["kind"] == "snapshot";
            *waiting = event;
            if was_snapshot && waiting["kind"] == "changed" {
                waiting["kind"] = json!("snapshot");
            }
        } else {
            queue.push_back(Call::HostEvent(name, event));
        }
        true
    }

    pub(crate) fn focus_finished(
        &mut self,
        at: i64,
        minutes: u32,
        tasks_on: bool,
        calendar_on: bool,
        quota_on: bool,
    ) {
        self.queue_event(
            FocusFinished::new(at, minutes),
            tasks_on,
            calendar_on,
            quota_on,
        );
    }

    fn queue_event(
        &mut self,
        event: FocusFinished,
        tasks_on: bool,
        calendar_on: bool,
        quota_on: bool,
    ) {
        if event.sequence <= self.interactions.last_event {
            return;
        }
        self.interactions.last_event = event.sequence;
        for (id, record) in &self.records {
            if record.enabled
                && record.owner_on(tasks_on, calendar_on, quota_on)
                && record.subscribes_to(event.name)
            {
                self.interactions
                    .calls
                    .entry(id.clone())
                    .or_default()
                    .push_back(Call::Event(event.clone()));
            }
        }
    }

    pub(crate) fn status_height(&self, id: &str, native_page_dots: bool) -> f32 {
        let minimum: f32 = if self.interactions.holds_page(id) { 185.0 } else { 0.0 };
        let layout = self.status_layout(id);
        let status = self.status_page(id).and_then(|(_, status, _)| status);
        let draft = status
            .zip(self.interactions.forms.get(id))
            .filter(|(status, _)| status.fields.iter().any(|field| field.multiline))
            .map(|(status, form)| {
                let mut status = status.clone();
                apply_multiline_draft(&mut status, &form.values);
                status
            });
        let status = draft.as_ref().or(status);
        let default_controls = layout.is_none()
            && status.is_none_or(|status| status.canvas.is_none())
            && self
                .records
                .get(id)
                .and_then(|record| record.package.as_ref())
                .is_some_and(|package| package.manifest.has_capability("action"));
        minimum.max(plugin_status_ui::status_page_height(layout, status, native_page_dots)
            + if default_controls {
                plugin_status_ui::DEFAULT_FORM_HEIGHT + status.map_or(0.0, plugin_status_ui::extra_fields_height)
            } else {
                0.0
            })
    }

    pub(crate) fn draw_status_controls(
        &mut self,
        c: &Card,
        id: &str,
        backdrop: plugin_status_ui::StatusBackdrop,
        hide_sensitive: bool,
        block_actions: bool,
        interaction_interval: std::time::Duration,
    ) -> InteractionResponse {
        if c.live && self.interactions.prompt.is_some() {
            self.draw_plugin_prompt(c, id, block_actions);
            return InteractionResponse::default();
        }
        if c.live && self.interactions.browser_link.is_some() {
            self.draw_browser_link_confirmation(c, id, block_actions);
            return InteractionResponse::default();
        }
        let Some((_, status, health)) = self.status_page(id) else {
            return InteractionResponse::default();
        };
        let layout = self.status_layout(id);
        let record = &self.records[id];
        let package = record.package.as_ref().unwrap();
        let logs = &self.devtools.logs;
        let revision = self.status.get(id).and_then(|state| state.as_ref().ok()).map_or(0, |state| state.0);
        let exclusive = self.action_available(id);
        let editable = !self.source_settings_refreshing(id);
        let enabled = editable && self.interactions.can_queue_status_action(id);
        let pending: Vec<&str> = self.jobs.get(id)
            .and_then(|job| job.action.as_ref().map(|(action, _)| action.as_str()))
            .into_iter()
            .chain(self.interactions.calls.get(id).into_iter().flatten()
                .filter_map(|call| call.action().map(|(action, _)| action)))
            .collect();
        let pet_sheets = self.appearance_pet();
        let mut live = LiveResult::default();
        let mut paint_canvas = |card: &Card<'_>, canvas: &Arc<Canvas>, area, theme| {
            let ctx = card.ui.ctx();
            let options = LiveOptions {
                now: chrono::Utc::now(),
                interaction_interval,
                revision,
                allow_action: exclusive,
                interactive: card.live,
                pinned_elapsed: None,
            };
            live = crate::plugin_canvas_ui::draw_live_with_pet(card, id, canvas, area, theme, options, pet_sheets.clone(), |name, pixels, fit| {
                #[cfg(windows)]
                if let Some(key) = crate::plugin_canvas::app_image_key(name) {
                    return record.launch_apps.get(key)?.texture(ctx, key);
                }
                package.canvas_images.get(name)?.texture(ctx, name, pixels, fit)
            });
            if live.timed_out && !record.from_market {
                let key = egui::Id::new(("plugin-canvas-budget-log", id));
                let report = ctx.data_mut(|data| {
                    let reported = data.get_temp::<bool>(key).unwrap_or(false);
                    data.insert_temp(key, true);
                    !reported
                });
                if report {
                    logs.append(id, vec!["画布绘制超过 4 毫秒，已回退到缓存帧".to_owned()]);
                }
            }
        };
        let (mut response, action) = if let Some(controls) = status.filter(|status| {
            health == crate::plugin_status::StatusHealth::Ready && status.has_interactions()
        }) {
            let mut status = controls.clone();
            let layout = layout.cloned();
            let draft = self.interactions.forms.entry(id.to_owned())
                .or_insert_with(|| FormDraft { revision, values: Values::new() });
            apply_multiline_draft(&mut status, &draft.values);
            let mut interaction = Interaction::new(id, revision, draft.revision, &mut draft.values, enabled, editable);
            interaction.set_pending_actions(&pending, exclusive);
            plugin_status_ui::draw_interactive_status_page(
                c, id, &status, layout.as_ref(), backdrop, hide_sensitive, &mut interaction,
                Some(&mut paint_canvas),
            );
            interaction.finish()
        } else {
            plugin_status_ui::draw_status_page(
                c, id, status, health, layout, backdrop, hide_sensitive, Some(&mut paint_canvas),
            );
            (InteractionResponse::default(), None)
        };
        response.canvas_animating = live.animating;
        response.canvas_scroll = live.scroll_area;
        response.canvas_repaint = live.repaint_after;
        if c.live && !block_actions {
            let ctx = c.ui.ctx();
            if let Some(action) = action.or_else(|| live.hit.map(ClickTarget::Canvas)) {
                self.submit_action(ctx, id, revision, action);
                response.gained_focus |= self.island_prompt_pending();
            }
        }
        response
    }

    pub(crate) fn cancel_browser_link(&mut self) {
        self.interactions.browser_link = None;
    }

    pub(crate) fn island_prompt_pending(&self) -> bool {
        self.interactions.browser_link.is_some() || self.interactions.prompt.is_some()
    }

    pub(crate) fn expire_island_prompts(&mut self) {
        let expired = |created: std::time::Instant| created.elapsed() >= std::time::Duration::from_secs(30);
        if self.interactions.browser_link.as_ref().is_some_and(|request| expired(request.created)) {
            self.cancel_browser_link();
        }
        if self.interactions.prompt.as_ref().is_some_and(|prompt| expired(prompt.created)) {
            self.finish_plugin_prompt(InteractionOutcome::Timeout);
        }
    }

    pub(crate) fn clear_island_prompts(&mut self) {
        self.cancel_browser_link();
        self.interactions.prompt = None;
    }

    fn finish_plugin_prompt(&mut self, outcome: InteractionOutcome) {
        let Some(prompt) = self.interactions.prompt.take() else { return };
        if !matches!(self.status.get(&prompt.plugin_id), Some(Ok((current, _))) if *current == prompt.revision)
            || !matches!(self.status_page(&prompt.plugin_id), Some((_, Some(_), StatusHealth::Ready)))
        {
            return;
        }
        let entry = self.interactions.entry_for(&prompt.plugin_id).cloned();
        self.interactions.calls.entry(prompt.plugin_id).or_default()
            .push_back(Call::Interaction { id: prompt.action, form: prompt.form, outcome, entry });
        if let Some(ctx) = &self.interactions.action_repaint { ctx.request_repaint(); }
    }

    fn draw_plugin_prompt(&mut self, card: &Card, id: &str, block_actions: bool) {
        let Some(prompt) = self.interactions.prompt.as_ref() else { return };
        let ctx = card.ui.ctx();
        if block_actions || prompt.plugin_id != id
            || !matches!(self.status.get(id), Some(Ok((current, _))) if *current == prompt.revision)
            || !matches!(self.status_page(id), Some((_, Some(_), StatusHealth::Ready)))
        {
            self.interactions.prompt = None;
            return;
        }
        let remaining = std::time::Duration::from_secs(30).saturating_sub(prompt.created.elapsed());
        if remaining.is_zero() {
            self.finish_plugin_prompt(InteractionOutcome::Timeout);
            return;
        }
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.finish_plugin_prompt(InteractionOutcome::Cancel);
            return;
        }
        ctx.request_repaint_after(remaining);
        let can_choose = ctx.input(|input| input.time > prompt.opened_at_ui_time);
        let outcome = draw_island_prompt(card, "plugin-island-interaction", |ui, height| {
            ui.strong(crate::tr!("插件交互 · 不授予权限", "Plugin interaction · no permissions granted"));
            egui::ScrollArea::vertical().max_height((height - 106.0).clamp(18.0, 72.0)).show(ui, |ui| {
                ui.label(id);
                ui.label(&prompt.card.title);
                ui.label(&prompt.card.body);
            });
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(can_choose, egui::Button::new(crate::tr!("取消", "Cancel"))).clicked() {
                    return Some(InteractionOutcome::Cancel);
                }
                for button in &prompt.card.buttons {
                    if ui.add_enabled(can_choose, egui::Button::new(&button.label)).clicked() {
                        return Some(InteractionOutcome::Confirm { button: button.id.clone() });
                    }
                }
                None
            }).inner
        }).flatten();
        if let Some(outcome) = outcome {
            self.finish_plugin_prompt(outcome);
        }
    }

    fn draw_browser_link_confirmation(
        &mut self, card: &Card, id: &str, block_actions: bool,
    ) {
        let Some(request) = self.interactions.browser_link.as_ref() else { return };
        let ctx = card.ui.ctx();
        let revision = request.revision;
        let remaining = std::time::Duration::from_secs(30).saturating_sub(request.created.elapsed());
        if block_actions || request.plugin_id != id || remaining.is_zero()
            || !matches!(self.status.get(id), Some(Ok((current, _))) if *current == revision)
            || !matches!(self.status_page(id), Some((_, Some(_), StatusHealth::Ready)))
            || ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.cancel_browser_link();
            return;
        }
        ctx.request_repaint_after(remaining);
        let plugin = &self.records[id].package.as_ref().unwrap().manifest.name;
        let url = &request.url;
        let can_choose = ctx.input(|input| input.time > request.opened_at_ui_time);
        let (cancel, open) = draw_island_prompt(card, "plugin-confirm-browser-link", |ui, height| {
            ui.heading(crate::tr!("在浏览器中打开？", "Open in browser?"));
            egui::ScrollArea::vertical().max_height((height - 76.0).clamp(38.0, 93.0)).show(ui, |ui| {
                ui.add(egui::Label::new(crate::tr!("来自插件：{}", "From plugin: {}"; plugin)).wrap());
                ui.add(egui::Label::new(egui::RichText::new(url.host_str().unwrap_or_default()).strong()).wrap());
                ui.add(egui::Label::new(url.as_str()).wrap());
            });
            ui.horizontal(|ui| (
                ui.add_enabled(can_choose, egui::Button::new(crate::tr!("取消", "Cancel"))).clicked(),
                ui.add_enabled(can_choose, egui::Button::new(crate::tr!("打开链接", "Open link"))).clicked(),
            )).inner
        }).unwrap_or_default();
        if open {
            self.confirm_browser_link(ctx, id, revision);
        } else if cancel {
            self.cancel_browser_link();
        }
    }

    fn confirm_browser_link(&mut self, ctx: &egui::Context, id: &str, revision: u64) -> bool {
        let Some(request) = self.interactions.browser_link.take() else { return false };
        if request.plugin_id != id || request.revision != revision
            || request.created.elapsed() >= std::time::Duration::from_secs(30)
            || !matches!(self.status.get(id), Some(Ok((current, _))) if *current == revision)
            || !matches!(self.status_page(id), Some((_, Some(_), StatusHealth::Ready)))
        {
            return false;
        }
        ctx.open_url(egui::OpenUrl::new_tab(request.url));
        true
    }

    fn action_available(&self, id: &str) -> bool {
        !self.jobs.contains_key(id) && !self.interactions.has_call(id)
            && !self.source_settings_refreshing(id)
    }

    fn source_settings_refreshing(&self, id: &str) -> bool {
        #[cfg(windows)]
        if self.source_settings_pending.contains(id) {
            return true;
        }
        self.jobs.get(id).is_some_and(|job| job.settings_refresh)
    }

    fn submit_action(
        &mut self,
        ctx: &eframe::egui::Context,
        id: &str,
        revision: u64,
        target: ClickTarget,
    ) -> bool {
        if self.source_settings_refreshing(id) {
            return false;
        }
        let Some((_, Some(status), StatusHealth::Ready)) = self.status_page(id) else {
            return false;
        };
        if !matches!(self.status.get(id), Some(Ok((current, _))) if *current == revision) {
            return false;
        }
        if self.island_prompt_pending() {
            return false;
        }
        let card = match &target {
            ClickTarget::Button(index) => status.actions.get(*index).and_then(|button| button.interaction.clone()),
            _ => None,
        };
        let queueable = card.is_none() && matches!(&target, ClickTarget::Button(_) | ClickTarget::Item(_));
        let (action, open, copy) = match target {
            ClickTarget::Button(index) => {
                let Some(button) = status.actions.get(index) else {
                    return false;
                };
                (Some(button.id.as_str()), button.open.as_deref(), button.copy.as_deref())
            }
            ClickTarget::Item(index) => {
                let Some(item) = status.items.get(index) else {
                    return false;
                };
                let action = item.action.as_deref();
                (action, item.open.as_deref(), item.copy.as_deref().filter(|_| action.is_none()))
            }
            ClickTarget::CopyItem(index) => {
                (None, None, status.items.get(index).filter(|item| item.action.is_some()).and_then(|item| item.copy.as_deref()))
            }
            ClickTarget::Canvas(ref hit) => {
                let package = self.records[id].package.as_ref().unwrap();
                if status.canvas.is_none() || !package.manifest.has_capability("action") {
                    return false;
                }
                match hit {
                    Hit::Action(action) => (Some(action.as_str()), None, None),
                    Hit::Open(url) => (None, Some(url.as_str()), None),
                    Hit::Copy(text) => (None, None, Some(text.as_str())),
                }
            }
        };
        if let Some(raw) = open {
            let manifest = &self.records[id].package.as_ref().unwrap().manifest;
            let Some((url, confirm)) = manifest.open_action_url(raw) else {
                return false;
            };
            if confirm {
                self.interactions.browser_link = Some(BrowserLinkRequest {
                    plugin_id: id.to_owned(), revision, url, opened_at_ui_time: ctx.input(|input| input.time), created: std::time::Instant::now(),
                });
                ctx.request_repaint();
            } else {
                ctx.open_url(egui::OpenUrl::new_tab(url));
            }
            return true;
        }
        if let Some(text) = copy {
            ctx.copy_text(text.to_owned());
            return true;
        }
        let Some(action) = action else { return false; };
        if queueable {
            if !self.interactions.can_queue_status_action(id)
                || self.jobs.get(id).and_then(|job| job.action.as_ref()).is_some_and(|(id, _)| id == action)
                || self.interactions.calls.get(id).into_iter().flatten()
                    .any(|call| call.action().is_some_and(|(id, _)| id == action))
            {
                return false;
            }
        } else if !self.action_available(id) {
            return false;
        }
        let action = action.to_owned();
        let values = self.interactions.forms.get(id).map(|draft| &draft.values);
        let form = status
            .fields
            .iter()
            .map(|field| {
                let value = values
                    .and_then(|values| values.get(&field.key))
                    .or(field.value.as_ref())
                    .cloned()
                    .unwrap_or_default();
                (field.key.clone(), value)
            })
            .collect();
        self.interactions.action_repaint = Some(ctx.clone());
        if let Some(card) = card {
            self.interactions.prompt = Some(PluginPrompt { plugin_id: id.to_owned(), revision,
                action, form, card, opened_at_ui_time: ctx.input(|input| input.time), created: std::time::Instant::now() });
            ctx.request_repaint();
        } else {
            let entry = self.interactions.entry_for(id).cloned();
            self.interactions.calls.entry(id.to_owned()).or_default().push_back(Call::Action { id: action, form, entry });
            ctx.request_repaint();
        }
        true
    }

    #[cfg(windows)]
    pub(crate) fn take_script_notices(
        &mut self,
        enabled: bool,
        now_ms: i64,
    ) -> Vec<crate::plugin_notice::Event> {
        use crate::plugin_notice::{Completion, Event};
        let pending = std::mem::take(&mut self.interactions.notices);
        if !enabled {
            return Vec::new();
        }
        pending
            .into_iter()
            .filter_map(|(id, notice)| {
                let mut record = self.records.get(&id)?.clone();
                if !record.notice_history.accept(&notice.id, now_ms) {
                    return None;
                }
                let name = record.package.as_ref()?.manifest.name.clone();
                let data = serde_json::to_vec(&record).ok()?;
                // 提醒回执和私有数据共用可重启读取的原子快照。
                if data.len() > 2 * 1024 * 1024
                    || crate::model::atomic_write(&self.path(&id), &data).is_err()
                {
                    return None;
                }
                self.records.insert(id.clone(), record);
                Some(Event::Completed(Completion {
                    source: format!("sdk:{id}"),
                    name,
                    id: notice.id,
                    session: None,
                    markdown: notice.body.unwrap_or_default(),
                    title: Some(notice.title),
                    icon: notice.icon.as_deref().and_then(crate::plugin_setting_catalog::icon_path),
                    action_label: None,
                    interaction: None,
                }))
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "plugin_interactions_tests.rs"]
mod tests;
