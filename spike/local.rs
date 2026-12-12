//! 本地开发包的安装、状态及卡片执行。每次操作原子保存一个插件的快照。
#[path = "plugin_interactions.rs"]
mod interactions;
#[cfg(windows)]
#[path = "device_use.rs"]
mod device_use;
#[cfg(windows)]
#[path = "plugin_file_drop.rs"]
pub(crate) mod plugin_file_drop;
#[path = "plugin_keyboard.rs"]
pub(crate) mod plugin_keyboard;
#[cfg(windows)]
#[path = "plugin_selection.rs"]
mod plugin_selection;
#[path = "plugin_quota_read.rs"]
mod plugin_quota_read;
#[path = "plugin_apps.rs"]
mod plugin_apps;
#[path = "appearance_assets.rs"]
pub(crate) mod appearance_assets;
#[path = "pet_body.rs"]
pub(crate) mod pet_body;
#[path = "canvas_images.rs"]
mod canvas_images;
#[path = "capabilities.rs"]
mod capabilities;
#[path = "font_assets.rs"]
mod font_assets;
#[path = "plugin_devtools.rs"]
mod devtools;
#[path = "navigation_icon.rs"]
mod navigation_icon;
pub(crate) use navigation_icon::NavigationIcon;
#[path = "pinned.rs"]
mod pinned;
pub(crate) use pinned::{PinnedDisplay, PinnedPrimary};
pub(crate) use interactions::PinnedActionResult;
#[path = "cover.rs"]
mod cover;
#[cfg(windows)]
#[path = "market.rs"]
pub(super) mod market;
#[cfg(windows)]
#[path = "market_metrics.rs"]
mod market_metrics;
#[cfg(windows)]
#[path = "market_state.rs"]
mod market_state;
#[cfg(windows)]
#[path = "source_https.rs"]
mod source_https;
#[cfg(windows)]
#[path = "source_request.rs"]
mod source_request;
#[cfg(windows)]
#[path = "source_secrets.rs"]
mod source_secrets;
#[path = "source_read.rs"]
mod source_read;
#[cfg(windows)]
#[path = "source_write.rs"]
mod source_write;
#[path = "script_settings.rs"]
mod script_settings;
#[path = "settings_info.rs"]
mod settings_info;
#[path = "package_data.rs"]
mod package_data;
#[cfg(windows)]
#[path = "plugin_storage_backup.rs"]
mod storage_backup;
#[path = "local_ui.rs"]
mod ui;
pub(crate) use ui::{plugin_setting_switch_row, plugin_tag, sidebar_plugin_tag, SettingsNavigation};
use super::{fail, Result};
use crate::plugin_status::{PluginStatus, StatusHealth, StatusLayout};
use crate::plugin_canvas::Canvas;
use crate::quota_plugin::PluginQuota;
use capabilities::Surface;
use cover::{CoverPng, COVER_FILE};
use interactions::{Call, EventName, InteractionState, NoticeHistory, PinnedEntry, ScriptNotice};
use script_settings::{valid_field, valid_fields, Choice};
use package_data::PackageData;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use source_read::{SourceGrant, SourceKind};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};

const MATERIAL_SOURCE_LIMIT: u64 = 64 * 1024;
const PAGE_SHORTCUT_SOURCE_LIMIT: u64 = 4 * 1024;
const PAGE_SHORTCUT_ENTRY: &str = "shortcuts.json";
const SCRIPT_SOURCE_LIMIT: u64 = 256 * 1024;
const BACKDROP_PERMISSION: &str = "screen.backdrop";
const SOURCE_PERMISSION: &str = "source.read";
#[cfg(windows)]
const SOURCE_WRITE_PERMISSION: &str = "source.write";
const API_VERSION: u32 = 2;
const WIRELESS_PLUGIN_ID: &str = "daozai.wireless-receivers";
#[cfg(windows)]
const WIRELESS_FEEDBACK_URL: &str = "https://github.com/Renly1994/xiaotang-daozai/issues/267";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Field {
    key: String,
    label: String,
    #[serde(rename = "type")]
    kind: String,
    default: String,
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    multiline: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    step: Option<f32>,
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    unit: Option<String>,
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    precision: Option<u8>,
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    choices: Option<Vec<Choice>>,
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    item: Option<Vec<Field>>,
    #[serde(rename = "maxItems", default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    max_items: Option<usize>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Material {
    controls: bool,
    spring: MaterialSpring,
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    shadow: Option<f32>,
    #[serde(default)]
    foreground: MaterialForeground,
}

fn present_value<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MaterialForeground {
    #[default]
    Skin,
    Glass,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MaterialSpring {
    stiffness: f32,
    damping: f32,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Manifest {
    id: String,
    name: String,
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    title_accent: Option<String>,
    author: String,
    version: String,
    api: u32,
    runtime: String,
    entry: String,
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    cover: Option<String>,
    owner: String,
    capabilities: Vec<String>,
    data_version: u32,
    permissions: BTreeMap<String, Value>,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    write_sources: Vec<source_write::WriteSource>,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "is_false")]
    loopback_bearer: bool,
    #[cfg(windows)]
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    loopback_default_url: Option<String>,
    #[cfg(windows)]
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    network: Option<source_https::Network>,
    #[cfg(windows)]
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    attribution: Option<source_https::Attribution>,
    settings: Vec<Field>,
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    settings_info: Option<Vec<settings_info::Section>>,
    #[serde(default = "default_refresh")]
    refresh_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    material: Option<Material>,
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    status_layout: Option<StatusLayout>,
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    navigation_icon: Option<NavigationIcon>,
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    events: Option<Vec<EventName>>,
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    keyboard_keys: Option<Vec<String>>,
    #[cfg(windows)]
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    file_drop: Option<plugin_file_drop::Spec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    data: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    timezones: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MailViewEntry {
    version: u32,
    show_unread: bool,
    start_date_setting: Option<String>,
    aliases_setting: Option<String>,
}

#[cfg(windows)]
fn loopback_secret(plugin: &str, bearer: bool) -> std::io::Result<Option<String>> {
    if !bearer { return Ok(None); }
    source_https::load_secret(&source_https::secret_key(plugin, source_write::SECRET_SLOT))?
        .filter(|value| source_write::valid_token(value)).map(Some)
        .ok_or_else(|| std::io::Error::other("缺少本机数据源凭据"))
}

fn default_refresh() -> u32 {
    60
}
type Values = BTreeMap<String, String>;
const CHRISTMAS_PLUGIN: &str = "daozai.christmas-desktop";
#[derive(Clone, Serialize, Deserialize)]
struct Package {
    manifest: Manifest,
    source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cover: Option<CoverPng>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    data: PackageData,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    canvas_images: canvas_images::CanvasImages,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    font_assets: font_assets::Bundle,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pet_body_images: BTreeMap<String, String>,
    #[serde(skip)]
    page_shortcut_colors: OnceLock<BTreeMap<String, [u8; 3]>>,
    #[serde(skip)]
    appearance: OnceLock<appearance_assets::Pack>,
    #[serde(skip)]
    settings_info: OnceLock<Vec<settings_info::Rows>>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    origin: PathBuf,
    #[serde(default)]
    from_market: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    official_market: bool,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    presentation: Option<market::Presentation>,
    package: Option<Package>,
    enabled: bool,
    values: Values,
    storage: Value,
    #[serde(default)]
    material_granted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_grant: Option<SourceGrant>,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "is_false")]
    device_use_granted: bool,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "is_false")]
    codex_tasks_granted: bool,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection_shortcut: Option<plugin_selection::Shortcut>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    quota_accounts: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    launch_apps: BTreeMap<String, plugin_apps::Grant>,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_refresh_seconds: Option<u32>,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "is_false")]
    market_revoked: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    status_page_disabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    status_page_settings_hidden: bool,
    #[serde(default, skip_serializing_if = "NoticeHistory::is_empty")]
    notice_history: NoticeHistory,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl Record {
    fn source_kind(&self) -> Option<SourceKind> {
        self.package.as_ref()?.manifest.source_kind()
    }

    fn source_grant(&self) -> Option<&SourceGrant> {
        let grant = self.source_grant.as_ref()?;
        if Some(grant.kind()) != self.source_kind() {
            return None;
        }
        #[cfg(windows)]
        if grant.kind() == SourceKind::Https && !self.network()?.accepts(grant) {
            return None;
        }
        #[cfg(windows)]
        {
            let manifest = &self.package.as_ref()?.manifest;
            match grant {
                SourceGrant::LoopbackActions { sources, bearer, .. }
                    if sources != &manifest.write_sources || *bearer != manifest.loopback_bearer => return None,
                SourceGrant::Loopback(_) if !manifest.write_sources.is_empty() => return None,
                _ => {}
            }
        }
        Some(grant)
    }

    #[cfg(windows)]
    fn network(&self) -> Option<&source_https::Network> {
        self.package.as_ref()?.manifest.network.as_ref()
    }

    fn refresh_interval(&self) -> Duration {
        let seconds = self.package.as_ref().unwrap().manifest.refresh_seconds;
        #[cfg(windows)]
        let seconds = self.network().map_or(seconds, |network| {
            network.refresh_seconds(seconds, self.source_refresh_seconds)
        });
        Duration::from_secs(u64::from(seconds))
    }

    fn valid(&self, id: &str) -> bool {
        if !script_settings::valid_storage(&self.storage) {
            return false;
        }
        self.package.as_ref().is_none_or(|package| {
            let manifest = &package.manifest;
            manifest.id == id
                && manifest.validate().is_ok()
                && self.valid_wireless_package(package)
                && manifest.cover.is_some() == package.cover.is_some()
                && !package.source.trim().is_empty()
                && package.source.len() as u64 <= manifest.source_limit()
                && package_data::valid_snapshot(&manifest.data, &package.data)
                && package.settings_info_rows().is_ok()
                && (package.canvas_images.is_empty()
                    || manifest.supports_canvas_images() && canvas_images::valid_snapshot(&package.canvas_images))
                && package.validate_mail_view().is_ok()
                && package.validate_page_shortcut_colors().is_ok()
                && package.validate_appearance().is_ok()
                && package.valid_font_assets()
                && manifest.settings.iter().all(|field| {
                    self.values
                        .get(&field.key)
                        .is_some_and(|value| valid_field(field, value))
                })
        })
    }

    fn valid_wireless_package(&self, package: &Package) -> bool {
        #[cfg(windows)]
        if package.manifest.is_wireless() {
            return self.from_market && package.wireless_table().is_ok();
        }
        !package.manifest.is_wireless()
    }

    fn is_page_shortcuts(&self) -> bool {
        self.package
            .as_ref()
            .is_some_and(|package| package.manifest.is_page_shortcuts())
    }

    #[cfg(feature = "sdk-material")]
    fn material_package(&self) -> Option<&Package> {
        #[cfg(windows)]
        if self.market_revoked {
            return None;
        }
        self.package
            .as_ref()
            .filter(|package| package.manifest.is_material())
    }
}

#[cfg(feature = "sdk-material")]
pub struct MaterialSpec<'a> {
    pub id: &'a str,
    pub source: &'a str,
    pub controls: bool,
    pub stiffness: f32,
    pub damping: f32,
    pub shadow: Option<f32>,
    pub glass_foreground: bool,
    pub params: [f32; 32],
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    #[serde(skip)]
    form_reads: BTreeSet<String>,
    #[serde(default)]
    card: String,
    #[serde(default)]
    marker: String,
    #[serde(default)]
    quota: Option<PluginQuota>,
    #[serde(default)]
    status: Option<PluginStatus>,
    #[serde(default)]
    canvas: Option<Value>,
    #[serde(default)]
    notice: Option<ScriptNotice>,
    pinned: Option<pinned::Pinned>,
    #[serde(default)]
    storage: Value,
    #[serde(default)]
    next_refresh_at: Option<i64>,
    #[serde(default)]
    goto: Option<String>,
    #[cfg(windows)]
    #[serde(rename = "openCodexTask")]
    open_codex_task: Option<CodexTaskRequest>,
    #[cfg(windows)]
    request: Option<source_write::WriteRequest>,
    #[cfg(windows)]
    #[serde(rename = "httpsPost")]
    https_post: Option<Value>,
    #[cfg(windows)]
    #[serde(rename = "launchApp")]
    launch_app: Option<String>,
}

#[cfg(windows)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CodexTaskRequest {
    id: String,
}

#[derive(Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum SourceInput {
    Unconfigured,
    Ready { text: String },
    Offline,
    #[cfg(windows)]
    #[serde(rename = "offline")]
    OfflineWithReason { reason: source_https::SourceFailure },
    #[cfg(windows)]
    #[serde(skip)]
    Multiple(BTreeMap<String, SourceInput>),
}

impl SourceInput {
    fn ready(&self) -> bool {
        match self {
            Self::Ready { .. } => true,
            #[cfg(windows)]
            Self::Multiple(sources) => sources.values().any(Self::ready),
            _ => false,
        }
    }
}

fn bounded(path: &Path, max: u64) -> Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(fail("文件过大"));
    }
    Ok(String::from_utf8(bytes)?)
}
fn valid_id(id: &str) -> bool {
    id.len() <= 64
        && id.contains('.')
        && id.split('.').all(|p| {
            p.starts_with(|c: char| c.is_ascii_lowercase())
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}
impl Manifest {
    fn has_settings(&self) -> bool {
        if !self.settings.is_empty() {
            return true;
        }
        #[cfg(windows)]
        if self.source_kind() == Some(SourceKind::Https)
            && self.network.as_ref().is_some_and(|network| network.min_refresh_seconds.is_some())
        {
            return true;
        }
        false
    }

    fn has_settings_content(&self) -> bool {
        self.has_settings() || self.settings_info.is_some() || self.has_surface(Surface::IslandPinned)
            || self.has_capability("selection.read") || self.has_capability("quota.read")
            || self.has_capability("apps.launch")
    }

    fn decode(contents: &str) -> Result<Self> {
        #[derive(Deserialize)]
        struct ApiHeader {
            api: u64,
        }
        // 先检查版本，使未来清单新增的字段能够得到明确的升级提示。
        let ApiHeader { api } = serde_json::from_str(contents)?;
        if api > u64::from(API_VERSION) {
            return Err(fail(&format!(
                "需要更新岛仔。此插件需要 API v{api}，当前支持 v{API_VERSION}"
            )));
        }
        let manifest: Self = serde_json::from_str(contents)?;
        manifest.validate()?;
        if manifest.cover.is_none() {
            return Err(fail("请在插件清单中声明 cover: \"cover.png\""));
        }
        Ok(manifest)
    }

    fn is_material(&self) -> bool {
        self.runtime == "material"
    }

    fn is_wireless(&self) -> bool {
        self.runtime == "assets" && self.id == WIRELESS_PLUGIN_ID
    }

    fn is_mail_view(&self) -> bool {
        self.runtime == "assets" && self.has_capability("mail.view")
    }

    fn is_page_shortcuts(&self) -> bool {
        self.runtime == "assets" && self.capabilities.as_slice() == ["navigation.shortcuts"]
    }

    fn is_pinned_component(&self) -> bool {
        self.owner == "pages" && self.runtime == "js" && self.has_capability("island.pinned")
    }

    fn supports_canvas_images(&self) -> bool {
        self.is_pinned_component() || self.has_capability("status.canvas")
    }

    fn appearance_kind(&self) -> Option<appearance_assets::Kind> {
        appearance_assets::Kind::of(self)
    }

    fn source_kind(&self) -> Option<SourceKind> {
        if !cfg!(windows) || self.runtime != "js" {
            return None;
        }
        #[cfg(windows)]
        if self.https_post() {
            return Some(SourceKind::Https);
        }
        let read = self.permissions.get(SOURCE_PERMISSION)?.as_str()?;
        #[cfg(windows)]
        if self.permissions.len() == 2 && read == "loopback"
            && self.permissions.get(SOURCE_WRITE_PERMISSION).and_then(Value::as_str) == Some("loopback")
            && self.has_capability("action") && self.is_status_page() && source_write::valid_sources(&self.write_sources)
        {
            return Some(SourceKind::Loopback);
        }
        if self.permissions.len() != 1 { return None; }
        match read {
            "file" => Some(SourceKind::File),
            "loopback" => Some(SourceKind::Loopback),
            #[cfg(windows)]
            "https" if self.network.as_ref().is_none_or(|network| !network.user_post) => Some(SourceKind::Https),
            _ => None,
        }
    }

    #[cfg(windows)]
    fn https_post(&self) -> bool {
        self.owner == "status" && self.has_capability("action") && self.permissions.len() == 1
            && self.permissions.get(SOURCE_WRITE_PERMISSION).and_then(Value::as_str) == Some("https")
            && self.network.as_ref().is_some_and(|network| network.user_post)
    }

    fn requires_read_source(&self) -> bool {
        #[cfg(windows)]
        if self.https_post() { return false; }
        self.source_kind().is_some()
    }

    /// 这个插件的输出落在哪些位置，由能力表从能力和归属算出。
    fn surfaces(&self) -> Vec<Surface> {
        capabilities::check(&self.runtime, &self.owner, &self.capabilities).unwrap_or_default()
    }

    fn has_surface(&self, surface: Surface) -> bool {
        self.surfaces().contains(&surface)
    }

    fn is_quota_source(&self) -> bool {
        self.has_surface(Surface::Quota)
    }

    fn is_status_page(&self) -> bool {
        self.has_surface(Surface::StatusPage)
    }

    /// 旧版日程归属的插件用 card 返回日历标注。
    fn legacy_calendar_card(&self) -> bool {
        self.owner == "calendar" && self.capabilities.iter().any(|c| c == "card")
    }

    fn source_limit(&self) -> u64 {
        if self.is_material() {
            MATERIAL_SOURCE_LIMIT
        } else if self.is_mail_view() {
            4096
        } else if self.is_page_shortcuts() {
            PAGE_SHORTCUT_SOURCE_LIMIT
        } else if let Some(kind) = self.appearance_kind() {
            kind.limit()
        } else {
            SCRIPT_SOURCE_LIMIT
        }
    }

    fn is_retired_lunar_preview(&self) -> bool {
        self.id == "daozai.lunar-today" && self.version == "1.0.0" && self.owner == "tasks"
    }

    fn min_refresh_seconds(&self) -> u32 {
        if self.owner == "status" && self.has_capability("timer")
            && self.source_kind() == Some(SourceKind::Loopback)
        {
            5
        } else {
            default_refresh()
        }
    }

    fn validate(&self) -> Result<()> {
        let m = self;
        if !valid_id(&m.id)
            || !(1..=API_VERSION).contains(&m.api)
            || m.data_version != 1
            || m.name.trim().is_empty()
            || m.name.chars().count() > 80
            || m.author.trim().is_empty()
            || m.author.chars().count() > 80
            || m.version.split('.').count() != 3
            || !m
                .version
                .split('.')
                .all(|v| v.parse::<u32>().is_ok_and(|n| n.to_string() == v))
        {
            return Err(fail("请核对插件 ID、作者、版本和 API 版本"));
        }
        let min_refresh = m.min_refresh_seconds();
        if !(min_refresh..=86400).contains(&m.refresh_seconds) {
            return Err(fail(&format!("refreshSeconds 须为 {min_refresh}～86400 秒")));
        }
        capabilities::check(&m.runtime, &m.owner, &m.capabilities).map_err(|e| fail(&e))?;
        let christmas = m.has_capability("appearance.christmas");
        if christmas != (m.id == CHRISTMAS_PLUGIN)
            || christmas && (!cfg!(windows) || m.owner != "status" || !m.permissions.is_empty())
        {
            return Err(fail("圣诞桌面能力仅适用于 Windows 上的官方圣诞桌面插件"));
        }
        if m.navigation_icon.is_some() && (m.owner != "status" || !m.has_capability("status.page")) {
            return Err(fail("navigationIcon 只适用于声明了 status.page 的独立功能插件"));
        }
        if m.title_accent.as_deref().is_some_and(|suffix| {
            !m.has_capability("status.page")
                || !crate::plugin_status::valid_text(suffix, 80)
                || !m.name.strip_suffix(suffix).is_some_and(|prefix| !prefix.trim().is_empty())
        }) {
            return Err(fail("titleAccent 必须是状态页插件名称的一段末尾文字"));
        }
        if m.has_capability("event") != m.events.is_some()
            || m.events.as_ref().is_some_and(|events| {
                events.is_empty() || events.iter().enumerate().any(|(i, event)| events[..i].contains(event))
            })
        {
            return Err(fail("声明 event 时须在 events 中订阅至少一个事件，每种事件只能声明一次"));
        }
        if m.events.as_ref().is_some_and(|events| events.contains(&EventName::DeviceUse))
            && (!cfg!(windows) || m.owner != "status")
        {
            return Err(fail("device.use 需要 Windows 独立状态页"));
        }
        let keyboard_event = m.events.as_ref().is_some_and(|events| events.contains(&EventName::KeyboardKey));
        if keyboard_event != m.keyboard_keys.is_some() || keyboard_event != m.has_capability("navigation.goto")
            || m.keyboard_keys.as_deref().is_some_and(|keys| m.owner != "status" || !plugin_keyboard::valid_keys(keys))
        {
            return Err(fail("键盘切页仅适用于状态页，须同时声明 keyboard.key、navigation.goto 和不重复的数字键"));
        }
        let selection = m.events.as_ref().is_some_and(|events| events.contains(&EventName::SelectionTriggered));
        if selection != m.has_capability("selection.read")
            || selection && (!cfg!(windows) || m.owner != "status")
        {
            return Err(fail("划词读取需要 Windows 独立状态页，并同时声明 selection.read 和 selection.triggered"));
        }
        if (m.has_capability("codex.tasks") || m.has_capability("file.drop")) && (!cfg!(windows) || m.owner != "status") {
            return Err(fail("Codex 任务与文件拖放需要 Windows 独立状态页"));
        }
        if m.has_capability("input.state") && (!cfg!(windows) || m.owner != "status" && !m.is_pinned_component()) {
            return Err(fail("输入状态需要 Windows 状态页或页面管理中的常驻组件"));
        }
        #[cfg(windows)]
        {
            if m.has_capability("file.drop") != m.file_drop.is_some() {
                return Err(fail("file.drop 能力须同时声明 fileDrop.extensions"));
            }
            if let Some(spec) = &m.file_drop {
                spec.validate()?;
            }
        }
        if (!m.data.is_empty() || m.timezones) && m.runtime != "js"
            || !package_data::valid_names(&m.data)
        {
            return Err(fail("只有脚本插件可声明时区与包根目录中的 JSON 数据文件"));
        }
        settings_info::validate(m)?;
        if let Some(layout) = &m.status_layout {
            if !m.is_status_page() {
                return Err(fail("statusLayout 只适用于声明了 status.page 的插件"));
            }
            layout.validate().map_err(fail)?;
            if !layout.canvas_fields.is_empty() && !m.has_capability("action") {
                return Err(fail("画布输入框需要声明 action"));
            }
            if !m.has_capability("status.canvas") && layout.components.iter().any(|component| {
                matches!(component, crate::plugin_status::StatusComponent::Canvas {})
            }) {
                return Err(fail("画布布局组件需要声明 status.canvas"));
            }
            if !m.has_capability("action") && layout.components.iter().any(|component| {
                matches!(component, crate::plugin_status::StatusComponent::Actions {} | crate::plugin_status::StatusComponent::Fields {})
            }) {
                return Err(fail("状态页的按钮和表单组件需要 action 能力"));
            }
        }
        #[cfg(windows)]
        {
            let https = m.source_kind() == Some(SourceKind::Https);
            let action = m.capabilities.iter().any(|capability| capability == "action");
            if let Some(network) = &m.network {
                let defaults = m.settings.iter().map(|field| {
                    (field.key.clone(), field.default.clone())
                }).collect();
                if (!https && !(action && network.only_hosts())) || !network.valid(&defaults) {
                    return Err(fail("HTTPS 数据源或宿主打开链接需要有效的域名白名单和地址"));
                }
            } else if https {
                return Err(fail("HTTPS 数据源需要声明 network"));
            }
            if let Some(attribution) = &m.attribution {
                if !https || m.https_post() || !m.network.as_ref().is_some_and(|network| attribution.valid(network)) {
                    return Err(fail("数据来源标注须使用已声明的 HTTPS 域名和有效名称"));
                }
            }
        }
        let material = m.is_material();
        if m.is_wireless() {
            if !cfg!(windows)
                || m.entry != "wireless-receivers.json"
                || m.capabilities.as_slice() != ["wireless.receivers"]
                || m.refresh_seconds != default_refresh()
                || m.material.is_some()
                || !m.permissions.is_empty()
                || !m.settings.is_empty()
            {
                return Err(fail("请核对无线设备兼容包的清单"));
            }
        } else if m.id == WIRELESS_PLUGIN_ID || m.capabilities.iter().any(|c| c == "wireless.receivers") {
            return Err(fail("此插件 ID 专用于无线设备兼容包"));
        } else if let Some(kind) = m.appearance_kind() {
            if m.capabilities.as_slice() != [kind.capability()]
                || m.entry != kind.entry()
                || m.refresh_seconds != default_refresh()
                || !m.permissions.is_empty()
                || !m.settings.is_empty()
                || m.material.is_some()
            {
                return Err(fail("外观资源包只接受一项资源能力和无权限的指定入口"));
            }
        } else if m.is_mail_view() {
            if m.entry != "mail-view.json" || m.refresh_seconds != default_refresh()
                || !m.permissions.is_empty() || m.material.is_some()
            {
                return Err(fail("邮箱视图只支持无权限的 mail-view.json 资源入口"));
            }
        } else if m.runtime == "assets" {
            if !m.is_page_shortcuts()
                || m.entry != PAGE_SHORTCUT_ENTRY
                || m.refresh_seconds != default_refresh()
                || !m.permissions.is_empty()
                || !m.settings.is_empty()
                || m.material.is_some()
            {
                return Err(fail("快捷切换插件仅接受页面管理归属、单一导航能力和无权限的资源入口"));
            }
        } else if material {
            if m.permissions.len() != 1
                || m.permissions
                    .get(BACKDROP_PERMISSION)
                    .and_then(Value::as_bool)
                    != Some(true)
                || !m.material.as_ref().is_some_and(|material| {
                    (0.2..=3.0).contains(&material.spring.stiffness)
                        && (0.1..=1.0).contains(&material.spring.damping)
                        && material
                            .shadow
                            .is_none_or(|shadow| (0.0..=1.5).contains(&shadow))
                })
            {
                return Err(fail(
                    "请核对材质归属、屏幕底片权限、能力、弹簧参数和投影强度",
                ));
            }
        } else if m.material.is_some()
            || (!m.permissions.is_empty() && m.source_kind().is_none())
        {
            return Err(fail("脚本插件的数据源权限或材质参数无效"));
        }
        #[cfg(windows)]
        if (m.loopback_bearer || !m.write_sources.is_empty())
            && m.permissions.get(SOURCE_WRITE_PERMISSION).and_then(Value::as_str) != Some("loopback")
        {
            return Err(fail("本机动作目标和凭据需要 source.write 权限"));
        }
        #[cfg(windows)]
        if m.loopback_default_url.as_deref().is_some_and(|url|
            m.source_kind() != Some(SourceKind::Loopback) || source_read::grant_url(url).is_err())
        {
            return Err(fail("loopbackDefaultUrl 需要本机回环读取权限和有效的完整回环地址"));
        }
        if m.settings.len() > 32
            || (!m.settings.is_empty() && !m.capabilities.iter().any(|c| c == "settings"))
            || !valid_fields(&m.settings, material)
        {
            return Err(fail("设置项名称、类型、默认值或显示格式无效"));
        }
        let entry = Path::new(&m.entry);
        let allowed_name = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        let suffix = if material {
            ".wgsl"
        } else if m.runtime == "assets" {
            ".json"
        } else {
            ".js"
        };
        if !m
            .entry
            .strip_suffix(suffix)
            .is_some_and(|name| name.split('/').all(allowed_name))
            || !entry
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(fail("插件入口文件的类型或路径不符合清单要求"));
        }
        if m.cover.as_deref().is_some_and(|cover| cover != COVER_FILE) {
            return Err(fail("清单 cover 必须是根目录文件 cover.png"));
        }
        Ok(())
    }
}

fn validate_code_free_files(
    dir: &Path, manifest: &Path, entry: &Path, material: bool, extra_file: impl Fn(&Path) -> bool,
) -> Result<()> {
    let (package_type, entry_type) = if material { ("材质包", "WGSL") } else { ("外观资源包", "JSON") };
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for item in fs::read_dir(folder)? {
            let item = item?;
            let path = item.path();
            let kind = item.file_type()?;
            if kind.is_symlink() || path.canonicalize()? != path {
                return Err(fail(&format!("{package_type}内不能包含链接或重定向路径")));
            }
            if kind.is_dir() {
                folders.push(path);
                continue;
            }
            let description = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    matches!(ext.to_ascii_lowercase().as_str(), "md" | "txt" | "rst")
                })
                || path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        matches!(
                            name.to_ascii_uppercase().as_str(),
                            "README" | "LICENSE" | "COPYING" | "NOTICE" | "CHANGELOG"
                        )
                    });
            if !kind.is_file()
                || (path != entry
                    && path != manifest
                    && path != dir.join(COVER_FILE)
                    && !description
                    && !extra_file(&path))
            {
                return Err(fail(&format!(
                    "{package_type}只能包含 plugin.json、一个 {entry_type} 入口、cover.png 和说明文件",
                )));
            }
        }
    }
    Ok(())
}

impl Package {
    fn settings_info_rows(&self) -> Result<&[settings_info::Rows]> {
        let Some(sections) = &self.manifest.settings_info else {
            return Ok(&[]);
        };
        if self.settings_info.get().is_none() {
            let _ = self.settings_info.set(settings_info::resolve(self, sections)?);
        }
        Ok(self.settings_info.get().unwrap())
    }

    #[cfg(windows)]
    fn wireless_table(&self) -> Result<crate::bt::compat::Package> {
        let table = crate::bt::compat::Package::parse(self.source.as_bytes()).map_err(fail)?;
        if table.version() != self.manifest.version {
            return Err(fail("无线设备兼容数据与插件清单版本不一致"));
        }
        Ok(table)
    }

    fn read(path: &Path) -> Result<Self> {
        let manifest = Manifest::decode(&bounded(path, 32 * 1024)?)?;
        let entry = Path::new(&manifest.entry);
        let base = path
            .parent()
            .ok_or_else(|| fail("缺少包目录"))?
            .canonicalize()?;
        let cover = CoverPng::read(&base.join(COVER_FILE))?;
        let resolved = base.join(entry).canonicalize()?;
        if !resolved.starts_with(&base) || !resolved.is_file() {
            return Err(fail("入口越出插件目录"));
        }
        let source = bounded(&resolved, manifest.source_limit())?;
        let data = package_data::read_data(&manifest.data, |name| package_data::read_file(&base, name))?;
        let mut package = Self::from_entry(manifest, source, cover)?;
        package.data = data;
        package.settings_info_rows()?;
        package.read_pet_body(|name, limit| {
            let file = cover::open_plain_file(&base.join(name), "吉祥物图片必须是包根目录的普通文件")?;
            let mut bytes = Vec::new();
            file.take(limit + 1).read_to_end(&mut bytes)?;
            Ok(bytes)
        })?;
        let manifest = &package.manifest;
        if manifest.is_material() || manifest.appearance_kind().is_some() {
            if path.file_name().and_then(|name| name.to_str()) != Some("plugin.json") {
                return Err(fail(if manifest.is_material() {
                    "材质清单必须命名为 plugin.json"
                } else {
                    "外观资源包清单必须命名为 plugin.json"
                }));
            }
            validate_code_free_files(&base, &base.join("plugin.json"), &resolved, manifest.is_material(), |path| {
                package.font_entry().is_some_and(|fonts| fonts.files().any(|file| path == base.join(file)))
                    || path.strip_prefix(&base).ok().and_then(Path::to_str)
                        .is_some_and(|name| package.pet_body_images.contains_key(name))
            })?;
        }
        if let Some(entry) = package.font_entry() {
            package.font_assets = font_assets::read_local(entry, &base, package.font_base_size()?)?;
        }
        if package.manifest.supports_canvas_images() {
            package.canvas_images = canvas_images::read(&base)?;
        }
        Ok(package)
    }

    fn from_entry(manifest: Manifest, source: String, cover: CoverPng) -> Result<Self> {
        if source.trim().is_empty() {
            return Err(fail("插件入口文件为空"));
        }
        let package = Self {
            source,
            manifest,
            cover: Some(cover),
            data: BTreeMap::new(),
            canvas_images: BTreeMap::new(),
            font_assets: BTreeMap::new(),
            pet_body_images: BTreeMap::new(),
            page_shortcut_colors: OnceLock::new(),
            appearance: OnceLock::new(),
            settings_info: OnceLock::new(),
        };
        package.validate_mail_view()?;
        package.validate_page_shortcut_colors()?;
        if package.manifest.appearance_kind() != Some(appearance_assets::Kind::PetBody) {
            package.validate_appearance()?;
        }
        #[cfg(windows)]
        if package.manifest.is_wireless() {
            package.wireless_table()?;
        }
        Ok(package)
    }

    fn validate_appearance(&self) -> Result<()> {
        if self.manifest.appearance_kind() != Some(appearance_assets::Kind::PetBody)
            && !self.pet_body_images.is_empty()
        {
            return Err(fail("只有吉祥物角色包可以包含角色图片"));
        }
        if let Some(kind) = self.manifest.appearance_kind().filter(|_| self.appearance.get().is_none()) {
            let pack = if kind == appearance_assets::Kind::PetBody {
                let body = pet_body::Body::read(&self.source, |name, limit| {
                    let text = self.pet_body_images.get(name).ok_or_else(|| fail(&format!("缺少吉祥物图片 {name}")))?;
                    if text.len() as u64 > limit.div_ceil(3) * 4 {
                        return Err(fail("吉祥物图片合计超过 512 KiB"));
                    }
                    Ok(STANDARD.decode(text)?)
                })?;
                if body.files().count() != self.pet_body_images.len() {
                    return Err(fail("吉祥物快照包含未声明的图片"));
                }
                appearance_assets::Pack::PetBody(Arc::new(body))
            } else {
                appearance_assets::Pack::decode(kind, &self.source)?
            };
            let _ = self.appearance.set(pack);
        }
        Ok(())
    }

    fn read_pet_body(&mut self, load: impl FnMut(&str, u64) -> Result<Vec<u8>>) -> Result<()> {
        use appearance_assets::{Kind, Pack};
        if self.manifest.appearance_kind() == Some(Kind::PetBody) {
            let body = pet_body::Body::read(&self.source, load)?;
            self.pet_body_images = body.files().map(|(name, bytes)| (name.to_owned(), STANDARD.encode(bytes))).collect();
            let _ = self.appearance.set(Pack::PetBody(Arc::new(body)));
        }
        Ok(())
    }

    fn font_entry(&self) -> Option<&font_assets::Entry> {
        match self.appearance.get()? {
            appearance_assets::Pack::Font(entry) => Some(entry),
            _ => None,
        }
    }

    fn font_base_size(&self) -> Result<u64> {
        font_assets::base_size(&self.manifest, &self.source, self.cover.as_ref().map_or(0, |cover| cover.bytes().len()))
    }

    fn valid_font_assets(&self) -> bool {
        match self.font_entry() {
            Some(entry) => self.font_base_size()
                .is_ok_and(|used| font_assets::valid_snapshot(entry, &self.font_assets, used)),
            None => self.font_assets.is_empty(),
        }
    }

    fn validate_mail_view(&self) -> Result<()> {
        if self.manifest.is_mail_view() {
            self.mail_view(&Values::new())?;
        }
        Ok(())
    }

    fn mail_view(&self, values: &Values) -> Result<crate::mail_manage_ui::MailView> {
        let layout: MailViewEntry = serde_json::from_str(&self.source)
            .map_err(|_| fail("无效的邮箱视图入口"))?;
        if layout.version != 1 {
            return Err(fail("不支持的邮箱视图版本"));
        }
        let mut view = crate::mail_manage_ui::MailView { show_unread: layout.show_unread, ..Default::default() };
        for (key, field_type) in [(layout.start_date_setting.as_deref(), "date"), (layout.aliases_setting.as_deref(), "list")] {
            let Some(key) = key else { continue; };
            let Some(field) = self.manifest.settings.iter().find(|field| field.key == key && field.kind == field_type) else {
                return Err(fail("邮箱视图引用了不存在或类型不符的设置"));
            };
            let value = values.get(key).unwrap_or(&field.default);
            if !valid_field(field, value) {
                return Err(fail("邮箱视图设置值无效"));
            }
            if field_type == "date" {
                if field.default != "0001-01-01" {
                    return Err(fail("邮箱视图起始日期默认必须为 0001-01-01（不限日期）"));
                }
                view.start_date = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
                    .filter(|date| *date > chrono::NaiveDate::from_ymd_opt(1, 1, 1).unwrap());
            } else {
                let valid = field.default == "[]" && field.item.as_ref().is_some_and(|items| {
                    items.len() == 2 && ["address", "alias"].iter().all(|key| items.iter().any(|f| f.key == *key && f.kind == "text"))
                });
                if !valid {
                    return Err(fail("邮箱别名必须是 address、alias 两个文本字段，且默认空列表"));
                }
                let rows = serde_json::from_str::<Vec<Values>>(value)?;
                for mut row in rows {
                    let address = row.remove("address").unwrap_or_default().trim().to_ascii_lowercase();
                    let alias = row.remove("alias").unwrap_or_default().trim().to_owned();
                    if !address.is_empty() && !alias.is_empty() && alias.chars().all(|c| !c.is_control()) {
                        view.aliases.entry(address).or_insert(alias);
                    }
                }
            }
        }
        Ok(view)
    }

    fn validate_page_shortcut_colors(&self) -> Result<()> {
        if !self.manifest.is_page_shortcuts() || self.page_shortcut_colors.get().is_some() {
            return Ok(());
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct ShortcutEntry {
            colors: BTreeMap<String, String>,
        }

        let ShortcutEntry { colors } = serde_json::from_str(&self.source)
            .map_err(|_| fail("快捷切换入口应包含 colors 对象"))?;
        if colors.is_empty() {
            return Err(fail("请为至少一个功能页提供选中颜色"));
        }
        let palette = colors
            .into_iter()
            .map(|(page, color)| {
                if !crate::app::PAGE_SHORTCUT_KEYS.contains(&page.as_str()) {
                    return Err(fail(&format!("未识别的快捷切换页面：{page}")));
                }
                let hex = color
                    .strip_prefix('#')
                    .filter(|hex| hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
                    .ok_or_else(|| fail(&format!("{page} 的选中颜色须为 #RRGGBB")))?;
                let [_, red, green, blue] = u32::from_str_radix(hex, 16)?.to_be_bytes();
                Ok((page, [red, green, blue]))
            })
            .collect::<Result<_>>()?;
        let _ = self.page_shortcut_colors.set(palette);
        Ok(())
    }

    fn cover_png(&self) -> Option<Vec<u8>> {
        self.cover.as_ref().map(|cover| cover.bytes().to_vec())
    }

    fn settings_values(&self, previous: &Values) -> Values {
        self.manifest
            .settings
            .iter()
            .map(|field| {
                let value = previous
                    .get(&field.key)
                    .filter(|value| valid_field(field, value))
                    .unwrap_or(&field.default);
                (field.key.clone(), value.clone())
            })
            .collect()
    }

    fn render(&self, values: &Values, storage: &Value, today: &str) -> Result<Output> {
        self.render_input(values, storage, today, SourceInput::Unconfigured, Call::Refresh)
    }

    fn render_input(
        &self,
        values: &Values,
        storage: &Value,
        today: &str,
        source: SourceInput,
        call: Call,
    ) -> Result<Output> {
        self.render_input_with(values, storage, today, source, call, None, &mut Vec::new())
            .map(|(output, _)| output)
    }

    fn render_input_with(
        &self,
        values: &Values,
        storage: &Value,
        today: &str,
        source: SourceInput,
        call: Call,
        mock: Option<&devtools::MockInput>,
        logs: &mut Vec<String>,
    ) -> Result<(Output, String)> {
        self.render_input_with_context(values, storage, today, source, call, mock, None, None, None, None, None, logs)
    }

    fn render_input_with_context(
        &self,
        values: &Values,
        storage: &Value,
        today: &str,
        source: SourceInput,
        call: Call,
        mock: Option<&devtools::MockInput>,
        codex: Option<&Value>,
        pinned_entry: Option<&PinnedEntry>,
        input_state: Option<&crate::input::PluginInputState>,
        quota_accounts: Option<Vec<Value>>,
        launch_apps: Option<&BTreeMap<String, plugin_apps::Grant>>,
        logs: &mut Vec<String>,
    ) -> Result<(Output, String)> {
        let mut input = json!({"settings":values,"storage":storage,"today":today});
        if self.manifest.has_capability("island.pinned") && self.manifest.is_status_page() {
            input["supports_pinned_primary"] = Value::Bool(true);
            if let Some(entry) = pinned_entry {
                input["pinnedEntry"] = serde_json::to_value(entry)?;
            }
        }
        if self.manifest.has_capability("island.pinned") && self.manifest.supports_canvas_images() {
            input["supports_pinned_side_canvas"] = Value::Bool(true);
            input["pinned_canvas_max_height"] = json!(crate::plugin_canvas::PINNED_MAX_HEIGHT);
        }
        if let Some(codex) = codex.filter(|_| self.manifest.has_capability("codex.tasks")) {
            input["codexTasks"] = codex.clone();
        }
        if self.manifest.has_capability("input.state") {
            input["inputState"] = serde_json::to_value(mock.and_then(|input| input.input_state.as_ref()).or(input_state))?;
        }
        if self.manifest.has_capability("quota.read") {
            input["quotaAccounts"] = json!(quota_accounts.unwrap_or_default());
        }
        if self.manifest.has_capability("quota.source") {
            input["quota_max_windows"] = json!(crate::quota_plugin::MAX_WINDOWS);
        }
        let launch_apps = launch_apps.filter(|_| self.manifest.has_capability("apps.launch"));
        if self.manifest.has_capability("apps.launch") {
            input["localApps"] = Value::Array(launch_apps.into_iter().flatten()
                .map(|(id, grant)| json!({"id":id, "name":grant.name, "image":format!("app:{id}")})).collect());
        }
        #[cfg(windows)]
        let can_request_host_launch = call.can_request_host_launch();
        let now = match mock.and_then(|mock| mock.now) {
            Some(millis) => chrono::DateTime::from_timestamp_millis(millis)
                .ok_or_else(|| fail("模拟输入 now 超出 Unix 毫秒时间戳的范围"))?,
            None => chrono::Utc::now(),
        };
        script_settings::time_input(
            &mut input, now, self.manifest.timezones, &self.manifest.settings, values,
        );
        if !self.data.is_empty() {
            input["data"] = serde_json::to_value(package_data::data_input(&self.data)?)?;
        }
        let require_source = self.manifest.requires_read_source();
        let source_ready = source.ready();
        #[cfg(windows)]
        if self.manifest.https_post() {
            input["httpsPostAuthorized"] = json!(source_ready);
        }
        if require_source {
            #[cfg(windows)]
            if let Some(sources) = self.manifest.network.as_ref().and_then(|n| n.sources.as_ref()) {
                let sources = match source {
                    SourceInput::Multiple(sources) => sources,
                    _ => sources.iter().map(|source| {
                        (source.key.clone(), SourceInput::Unconfigured)
                    }).collect(),
                };
                input["sources"] = serde_json::to_value(sources)?;
            } else {
                input["source"] = serde_json::to_value(source)?;
            }
            #[cfg(not(windows))]
            {
                input["source"] = serde_json::to_value(source)?;
            }
        }
        let keyboard_event = call.host_event_id(EventName::KeyboardKey).is_some();
        let track_form = call.action().is_some_and(|(_, form)| !form.is_empty());
        let invocation = call.prepare(&mut input);
        let invocation = if track_form { interactions::ACTION_WITH_FORM_READS } else { invocation };
        let mocked_ready = mock.and_then(|mock| mock.apply(&mut input));
        let ready = !require_source || mocked_ready.unwrap_or(source_ready);
        let raw = devtools::run_script(
            self.source.as_bytes(), &self.manifest.entry, input.to_string(), invocation, logs,
        )?;
        let (raw, form_reads) = if track_form {
            serde_json::from_str::<(String, BTreeSet<String>)>(&raw)?
        } else {
            (raw, BTreeSet::new())
        };
        let (output, storage) = script_settings::split_output(&raw)?;
        let mut output: Output = serde_json::from_value(output)?;
        output.storage = storage;
        output.form_reads = form_reads;
        if output.goto.as_deref().is_some_and(|page| {
            !keyboard_event || !self.manifest.has_capability("navigation.goto") || !plugin_keyboard::valid_page(page)
        }) {
            return Err(fail("goto 需要键盘事件，目标须是内置页面键或 plugin: 加插件 ID"));
        }
        #[cfg(windows)]
        if output.open_codex_task.as_ref().is_some_and(|task| {
            !can_request_host_launch || codex.is_none() || !self.manifest.has_capability("codex.tasks")
                || !crate::plugin_status::valid_text(&task.id, 128)
        }) {
            return Err(fail("打开 Codex 会话需要用户点击已授权的 Codex 任务动作"));
        }
        #[cfg(windows)]
        if output.request.as_ref().is_some_and(|request| {
            !can_request_host_launch || !request.valid(&self.manifest.write_sources)
        }) {
            return Err(fail("本机 POST 需要用户点击及匹配的授权动作"));
        }
        #[cfg(windows)]
        if output.https_post.as_ref().is_some_and(|body| {
            !can_request_host_launch || !self.manifest.https_post() || !source_write::valid_body(body)
        }) {
            return Err(fail("HTTPS 提交需要用户点击、对应清单权限和有效的 JSON 对象"));
        }
        #[cfg(windows)]
        if output.launch_app.as_ref().is_some_and(|id| {
            !can_request_host_launch || output.open_codex_task.is_some()
                || output.request.is_some() || output.https_post.is_some()
                || !launch_apps.is_some_and(|apps| apps.contains_key(id))
        }) {
            return Err(fail("启动本机应用需要用户点击及已授权的应用 ID"));
        }
        let surfaces = self.manifest.surfaces();
        let has = |surface| surfaces.contains(&surface);
        if self.manifest.legacy_calendar_card() {
            if !output.marker.is_empty() {
                return Err(fail("日程归属的插件请继续用 card 返回日历标注"));
            }
            output.marker = std::mem::take(&mut output.card);
            if surfaces.len() == 1 && output.marker.trim().is_empty() {
                return Err(fail("卡片文字需要 1 至 160 字"));
            }
        }
        if let Some(status) = &output.status {
            if !has(Surface::StatusPage) {
                return Err(fail("此插件未声明状态页能力"));
            }
            if !self.manifest.has_capability("action") && status.has_interactions() {
                return Err(fail("此插件未声明状态页交互能力"));
            }
            if !status.valid() {
                return Err(fail("状态页需要返回格式有效的 status 或 null"));
            }
            self.manifest.check_action_links(status)?;
        }
        if let Some(canvas) = output.canvas.take() {
            let invalid = |reason: &str| fail(&format!("插件画面有误：{reason}"));
            if !self.manifest.has_capability("status.canvas") {
                return Err(invalid("插件未声明 status.canvas"));
            }
            if self.manifest.status_layout.as_ref().is_some_and(|layout| {
                !layout.components.iter().any(|component| {
                    matches!(component, crate::plugin_status::StatusComponent::Canvas {})
                })
            }) {
                return Err(invalid("有自定义布局时，需要在 statusLayout 中加入 canvas 组件"));
            }
            let canvas = Canvas::parse(canvas).map_err(|error| invalid(&error))?;
            canvas.validate_images(|name| self.canvas_images.contains_key(name)
                || crate::plugin_canvas::app_image_key(name)
                    .is_some_and(|key| launch_apps.is_some_and(|apps| apps.contains_key(key))))
                .map_err(|error| invalid(&error))?;
            self.manifest.check_canvas_actions(&canvas.nodes)
                .map_err(|error| invalid(&error.to_string()))?;
            if output.status.is_none() {
                output.status = Some(serde_json::from_value(json!({
                    "state": "idle", "label": self.manifest.name
                }))?);
            }
            output.status.as_mut().unwrap().canvas = Some(Arc::new(canvas));
        }
        if let Some(quota) = &output.quota {
            if !has(Surface::Quota) {
                return Err(fail("此插件未声明额度来源能力"));
            }
            if !quota.valid() {
                return Err(fail("额度来源需要返回格式有效的 quota 或 null"));
            }
        }
        if let Some(notice) = &mut output.notice {
            if !self.manifest.has_capability("notice") {
                return Err(fail("插件提醒需要声明 notice 能力"));
            }
            notice.validate(logs)?;
        }
        if output.pinned.as_ref().is_some_and(|pinned| !has(Surface::IslandPinned) || !pinned.valid()) {
            return Err(fail("常驻位需要声明 island.pinned 并返回符合格式的 pinned"));
        }
        if let Some(pinned) = &output.pinned {
            pinned.validate_canvas(self)?;
            pinned.validate_primary(self, output.status.as_ref())?;
        }
        if !ready {
            output.status = None;
            output.quota = None;
            output.pinned = None;
        }
        if has(Surface::TasksCard) {
            // 只有卡片一种输出时必须有字；同时有其他输出时，空字表示这次不显示卡片。
            let blank = output.card.trim().is_empty();
            if output.card.chars().count() > 160 || (blank && surfaces.len() == 1) {
                return Err(fail("卡片文字需要 1 至 160 字"));
            }
        } else if !output.card.is_empty() {
            return Err(fail("此插件未声明卡片能力"));
        }
        if has(Surface::CalendarMarker) {
            if output.marker.chars().count() > 160 {
                return Err(fail("日历标注最多 160 字"));
            }
        } else if !output.marker.is_empty() {
            return Err(fail("此插件未声明日历标注能力"));
        }
        if !output.storage.is_null() && !self.manifest.capabilities.iter().any(|s| s == "storage") {
            return Err(fail("未声明私有存储"));
        }
        Ok((output, raw))
    }
}

// 后台先写好临时快照。只有界面仍接受这次结果，才替换正式记录。
struct Staged(PathBuf);
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
enum Rendered {
    Output(Output, Option<Staged>),
    StatusOffline,
}
enum RefreshDeadline {
    Fixed(Instant),
    Loopback {
        started_at: Instant,
        failures: u32,
        attempt_interval: Duration,
    },
}

impl RefreshDeadline {
    fn loopback(now: Instant, interval: Duration, previous: Option<&Self>) -> Self {
        let failures = match previous {
            Some(Self::Loopback { failures, .. }) => *failures,
            _ => 0,
        };
        Self::Loopback { started_at: now, failures, attempt_interval: interval }
    }

    fn due(&self, interval: impl FnOnce() -> Duration) -> Instant {
        match self {
            Self::Fixed(at) => *at,
            Self::Loopback { started_at, failures, attempt_interval } => {
                let interval = interval();
                // 切回前台可以加快成功后的刷新，不能缩短已经开始的失败退避。
                let interval = if *failures > 0 { interval.max(*attempt_interval) } else { interval };
                *started_at + interval * (1 << failures.saturating_sub(1))
            }
        }
    }

    fn record_result(&mut self, succeeded: bool) {
        if let Self::Loopback { failures, .. } = self {
            *failures = if succeeded { 0 } else { (*failures + 1).min(4) };
        }
    }
}

struct Job {
    cancelled: Arc<AtomicBool>,
    reading_source: bool,
    action: Option<(String, Values)>,
    #[cfg(windows)]
    requires_visible_action: bool,
    is_refresh: bool,
    background_refresh: bool,
    pinned_entry: Option<PinnedEntry>,
    settings_refresh: bool,
    keyboard_event: Option<String>,
    #[cfg(windows)]
    fetch: std::sync::mpsc::Receiver<source_https::FetchState>,
    #[cfg(test)]
    worker: std::thread::JoinHandle<()>,
    result: std::sync::mpsc::Receiver<std::result::Result<Rendered, String>>,
}
#[cfg(windows)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct MarketBrowsePreferences {
    list: bool,
    paged: bool,
}

#[cfg(windows)]
impl MarketBrowsePreferences {
    const FILE: &'static str = "market-browse.json";

    fn read(dir: &Path) -> Self {
        fs::read(dir.join(Self::FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write(self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        crate::model::atomic_write(&dir.join(Self::FILE), &serde_json::to_vec(&self)?)?;
        Ok(())
    }
}

pub struct LocalPlugins {
    jobs: BTreeMap<String, Job>,
    devtools: devtools::DevTools,
    pinned: pinned::PinnedState,
    #[cfg(windows)]
    wireless: crate::bt::compat::Store,
    #[cfg(windows)]
    market_catalog: Option<std::sync::Arc<market::Catalog>>,
    #[cfg(windows)]
    official_market: market_state::OfficialMarket,
    #[cfg(windows)]
    market_job: Option<market_state::MarketJob>,
    #[cfg(windows)]
    market_favorites: BTreeMap<String, String>,
    #[cfg(windows)]
    market_browse_preferences: MarketBrowsePreferences,
    #[cfg(windows)]
    market_metrics: market_metrics::MarketMetrics,
    invalid: std::collections::BTreeSet<String>,
    dir: PathBuf,
    records: BTreeMap<String, Record>,
    appearance: appearance_assets::Selection,
    active_page_shortcuts: Option<String>,
    cards: BTreeMap<String, String>,
    markers: BTreeMap<String, String>,
    /// 上一轮开着的输出位置。模块重新打开时，让其他归属的插件立刻补算这个位置的内容。
    live: Vec<Surface>,
    quota: BTreeMap<String, PluginQuota>,
    quota_accounts: Vec<plugin_quota_read::Share>,
    quota_shares_updated: Option<(Instant, bool)>,
    status: BTreeMap<String, std::result::Result<(u64, PluginStatus), StatusHealth>>,
    interactions: InteractionState,
    keyboard_jump: Option<(String, String)>,
    #[cfg(windows)]
    selection: plugin_selection::Session,
    input_state: Option<crate::input::PluginInputState>,
    #[cfg(windows)]
    device_use: device_use::Monitor,
    #[cfg(windows)]
    codex_watcher: super::codex_tasks::Watcher,
    #[cfg(windows)]
    codex_snapshot: super::codex_tasks::Snapshot,
    calendar_day: String,
    next: BTreeMap<String, RefreshDeadline>,
    #[cfg(windows)]
    source_fetch: BTreeMap<String, source_https::FetchState>,
    #[cfg(windows)]
    source_settings_pending: std::collections::BTreeSet<String>,
    errors: BTreeMap<String, String>,
    notice: String,
    pending: Option<String>,
    focus: Option<String>,
    drafts: BTreeMap<String, Values>,
    card_index: usize,
    #[cfg(feature = "sdk-material")]
    selected_material: Option<String>,
}
impl LocalPlugins {
    pub fn open(dir: PathBuf) -> Self {
        let mut s = Self {
            jobs: BTreeMap::new(),
            devtools: devtools::DevTools::default(),
            pinned: pinned::PinnedState::open(&dir),
            #[cfg(windows)]
            wireless: Default::default(),
            #[cfg(windows)]
            market_catalog: None,
            #[cfg(windows)]
            official_market: Default::default(),
            #[cfg(windows)]
            market_job: None,
            #[cfg(windows)]
            market_favorites: Default::default(),
            #[cfg(windows)]
            market_browse_preferences: MarketBrowsePreferences::read(&dir),
            #[cfg(windows)]
            market_metrics: market_metrics::MarketMetrics::open(&dir),
            invalid: Default::default(),
            #[cfg(feature = "sdk-material")]
            selected_material: Self::read_material_id(&dir),
            appearance: appearance_assets::Selection::read(&dir),
            dir,
            records: BTreeMap::new(),
            active_page_shortcuts: None,
            cards: BTreeMap::new(),
            markers: BTreeMap::new(),
            live: Vec::new(),
            quota: BTreeMap::new(),
            quota_accounts: Vec::new(),
            quota_shares_updated: None,
            status: BTreeMap::new(),
            interactions: InteractionState::default(),
            keyboard_jump: None,
            #[cfg(windows)]
            selection: Default::default(),
            input_state: None,
            #[cfg(windows)]
            device_use: Default::default(),
            #[cfg(windows)]
            codex_watcher: Default::default(),
            #[cfg(windows)]
            codex_snapshot: Default::default(),
            calendar_day: String::new(),
            next: BTreeMap::new(),
            #[cfg(windows)]
            source_fetch: BTreeMap::new(),
            #[cfg(windows)]
            source_settings_pending: Default::default(),
            errors: BTreeMap::new(),
            notice: String::new(),
            pending: None,
            focus: None,
            drafts: BTreeMap::new(),
            card_index: 0,
        };
        let read = (|| -> Result<()> {
            fs::create_dir_all(&s.dir)?;
            for item in fs::read_dir(&s.dir)? {
                let p = item?.path();
                if p.extension().and_then(|v| v.to_str()) != Some("json") {
                    continue;
                }
                let id = p
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .and_then(|s| s.strip_prefix("local-"))
                    .unwrap_or_default();
                if !valid_id(id) {
                    continue;
                }
                // 快照中的脚本、包数据和设置字符串在 JSON 中还会转义。
                let parsed = bounded(&p, font_assets::SNAPSHOT_LIMIT)
                    .ok()
                    .and_then(|v| {
                        let record = serde_json::from_str::<Record>(&v).ok()?;
                        (v.len() <= 4 * 1024 * 1024 || record.package.as_ref().is_some_and(|package| {
                            package.manifest.has_capability("appearance.font")
                        })).then_some(record)
                    });
                let valid = parsed.as_ref().is_some_and(|r| r.valid(id));
                if valid {
                    s.records.insert(id.into(), parsed.unwrap());
                } else {
                    s.invalid.insert(id.into());
                }
            }
            Ok(())
        })();
        if let Err(e) = read {
            s.notice = e.to_string()
        }
        s.restore_pins();
        s.refresh_page_shortcuts();
        s.retain_available_appearance();
        #[cfg(windows)]
        {
            s.restore_market_catalog();
            s.restore_official_revocations();
            s.sync_wireless();
        }
        s
    }

    #[cfg(windows)]
    pub(crate) fn wireless_store(&self) -> crate::bt::compat::Store {
        self.wireless.clone()
    }

    #[cfg(windows)]
    fn sync_wireless(&self) {
        let table = self
            .records
            .get(WIRELESS_PLUGIN_ID)
            .filter(|record| record.from_market && record.enabled)
            .and_then(|record| record.package.as_ref())
            .and_then(|package| package.wireless_table().ok());
        self.wireless.set(table);
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("local-{id}.json"))
    }
    fn put(&mut self, id: &str, r: Record) -> Result<()> {
        if r.enabled && r.package.as_ref().is_some_and(|p| p.manifest.is_mail_view())
            && self.records.iter().any(|(other, record)| other != id && record.enabled
                && record.package.as_ref().is_some_and(|p| p.manifest.is_mail_view()))
        {
            return Err(fail("只能启用一个邮箱视图，请先停用当前使用的插件"));
        }
        let shortcuts_changed = r.is_page_shortcuts()
            || self.records.get(id).is_some_and(Record::is_page_shortcuts);
        if r.enabled
            && r.is_page_shortcuts()
            && self.active_page_shortcuts.as_deref().is_some_and(|active| active != id)
        {
            return Err(fail("只能启用一个快捷切换插件，请先停用当前使用的插件"));
        }
        if !r.enabled || r.package.is_none() {
            self.forget_appearance(id)?;
        }
        let encoded = serde_json::to_vec(&r)?;
        let pin_on_install = r.package.as_ref().is_some_and(|pkg| pkg.manifest.is_pinned_component())
            && !self.is_pinned_component(id) && !self.pinned.order.iter().any(|item| item == id);
        if pin_on_install {
            let mut order = self.pinned.order.clone();
            order.push(id.to_owned());
            self.pinned.save(&self.dir, order)?;
        }
        if let Err(error) = crate::model::atomic_write(&self.path(id), &encoded) {
            if pin_on_install { self.set_pinned(id, false)?; }
            return Err(error.into());
        }
        self.records.insert(id.into(), r);
        self.restore_pins();
        if shortcuts_changed {
            self.refresh_page_shortcuts();
        }
        #[cfg(windows)]
        {
            self.cancel_market(id);
            if id == WIRELESS_PLUGIN_ID {
                self.sync_wireless();
            }
        }
        Ok(())
    }

    pub(crate) fn is_pinned_component(&self, id: &str) -> bool {
        self.records.get(id).and_then(|r| r.package.as_ref()).is_some_and(|pkg| pkg.manifest.is_pinned_component())
    }

    fn refresh_page_shortcuts(&mut self) {
        self.active_page_shortcuts = self
            .records
            .iter()
            .find(|(_, record)| record.enabled && record.is_page_shortcuts())
            .map(|(id, _)| id.clone());
    }

    pub(crate) fn active_mail_view(&self) -> Option<(&str, crate::mail_manage_ui::MailView)> {
        let (id, record) = self.records.iter().find(|(_, record)| record.enabled
            && record.package.as_ref().is_some_and(|package| package.manifest.is_mail_view()))?;
        Some((id.as_str(), record.package.as_ref()?.mail_view(&record.values).ok()?))
    }

    #[cfg(windows)]
    pub(crate) fn christmas_effects(&self) -> (bool, bool) {
        let Some(record) = self.records.get(CHRISTMAS_PLUGIN).filter(|record|
            record.enabled && !record.market_revoked && !record.status_page_disabled
                && record.package.as_ref().is_some_and(|package| package.manifest.has_capability("appearance.christmas"))
        ) else { return (false, false) };
        Self::christmas_values(record)
    }

    #[cfg(windows)]
    fn christmas_values(record: &Record) -> (bool, bool) {
        let on = |key| record.values.get(key).is_some_and(|value| value == "true");
        (on("desktop-snow"), on("island-snow"))
    }

    #[cfg(windows)]
    pub(crate) fn christmas_switches(&self) -> (bool, bool) {
        self.records.get(CHRISTMAS_PLUGIN).map_or((false, false), Self::christmas_values)
    }

    #[cfg(windows)]
    pub(crate) fn set_christmas_switches(&mut self, desktop: bool, island: bool) -> Result<()> {
        let mut values = self.installed(CHRISTMAS_PLUGIN)?.values;
        values.insert("desktop-snow".into(), desktop.to_string());
        values.insert("island-snow".into(), island.to_string());
        self.save(CHRISTMAS_PLUGIN, values)
    }

    pub(crate) fn active_page_shortcut_colors(&self) -> Option<&BTreeMap<String, [u8; 3]>> {
        self.records
            .get(self.active_page_shortcuts.as_deref()?)?
            .package
            .as_ref()?
            .page_shortcut_colors
            .get()
    }

    #[cfg(feature = "sdk-material")]
    fn read_material_id(dir: &Path) -> Option<String> {
        let text = bounded(&dir.join("active-material.json"), 128).ok()?;
        serde_json::from_str::<Option<String>>(&text)
            .ok()?
            .filter(|id| valid_id(id))
    }

    #[cfg(feature = "sdk-material")]
    pub fn startup_material(dir: &Path) -> bool {
        Self::read_material_id(dir).is_some_and(|id| {
            bounded(&dir.join(format!("local-{id}.json")), 2 * 1024 * 1024)
                .ok()
                .and_then(|text| serde_json::from_str::<Record>(&text).ok())
                .is_some_and(|record| {
                    record.material_granted
                        && record.material_package().is_some()
                        && record.valid(&id)
                })
        })
    }

    #[cfg(feature = "sdk-material")]
    pub fn selected_material_id(&self) -> Option<&str> {
        self.selected_material
            .as_deref()
            .filter(|id| self.material_permission_granted(id))
    }

    #[cfg(feature = "sdk-material")]
    pub fn material_permission_granted(&self, id: &str) -> bool {
        self.records
            .get(id)
            .is_some_and(|record| record.material_granted && record.material_package().is_some())
    }

    #[cfg(feature = "sdk-material")]
    pub fn activate_material(&mut self, id: Option<&str>, grant: bool) -> Result<()> {
        if let Some(id) = id {
            let mut record = self.installed(id)?;
            #[cfg(windows)]
            if record.market_revoked {
                return Err(fail("当前插件版本已撤回，请更新后启用"));
            }
            if record.material_package().is_none() {
                return Err(fail("所选插件不提供 GPU 材质"));
            }
            if !record.material_granted {
                if !grant {
                    return Err(fail("请先确认读取岛体背后屏幕画面的权限"));
                }
                record.material_granted = true;
                self.put(id, record)?;
            }
        }
        if self.selected_material.as_deref() != id {
            crate::model::atomic_write(
                &self.dir.join("active-material.json"),
                &serde_json::to_vec(&id)?,
            )?;
            self.selected_material = id.map(str::to_owned);
        }
        Ok(())
    }

    #[cfg(feature = "sdk-material")]
    pub fn active_material(&self) -> Option<MaterialSpec<'_>> {
        let id = self.selected_material_id()?;
        let record = self.records.get(id)?;
        let package = record.material_package()?;
        let material = package.manifest.material.as_ref()?;
        let mut params = [0.0; 32];
        for (param, field) in params.iter_mut().zip(&package.manifest.settings) {
            *param = record.values.get(&field.key)?.parse().ok()?;
        }
        Some(MaterialSpec {
            id,
            source: &package.source,
            controls: material.controls,
            stiffness: material.spring.stiffness,
            damping: material.spring.damping,
            shadow: material.shadow,
            glass_foreground: matches!(material.foreground, MaterialForeground::Glass),
            params,
        })
    }

    #[cfg(feature = "sdk-material")]
    pub fn set_material_parameter(&mut self, id: &str, key: &str, value: f32) -> Result<()> {
        let mut record = self.installed(id)?;
        let field = record
            .material_package()
            .and_then(|package| {
                package
                    .manifest
                    .settings
                    .iter()
                    .find(|field| field.key == key)
            })
            .ok_or_else(|| fail("找不到该材质参数"))?;
        let value = value.to_string();
        if !valid_field(field, &value) {
            return Err(fail("材质参数超出有效范围"));
        }
        if record.values.get(key) != Some(&value) {
            record.values.insert(key.to_owned(), value);
            self.put(id, record)?;
        }
        Ok(())
    }
    fn forget_view(&mut self, id: &str) {
        if let Some(job) = self.jobs.get(id) {
            job.cancelled.store(true, Ordering::Release);
        }
        self.cards.remove(id);
        self.markers.remove(id);
        self.quota.remove(id);
        self.status.remove(id);
        self.interactions.forget(id);
        self.pinned.set_output(id, None);
        self.next.remove(id);
        #[cfg(windows)]
        {
            self.source_fetch.remove(id);
            self.source_settings_pending.remove(id);
            self.device_use.forget(id);
        }
        self.errors.remove(id);
        self.drafts.remove(id);
    }
    pub(crate) fn install(&mut self, path: &Path) -> Result<()> {
        let path = path.canonicalize()?;
        let pkg = Package::read(&path)?;
        if pkg.manifest.is_wireless() {
            return Err(fail("请从插件集市安装无线设备兼容包"));
        }
        if !cfg!(all(windows, feature = "sdk-material")) && pkg.manifest.is_material() {
            return Err(fail("当前版本未启用 Windows GPU 材质支持"));
        }
        let id = pkg.manifest.id.clone();
        let mut record = Record {
            origin: path.clone(),
            from_market: false,
            official_market: false,
            #[cfg(windows)]
            presentation: None,
            values: Values::new(),
            enabled: false,
            package: None,
            storage: Value::Null,
            material_granted: false,
            source_grant: None,
            #[cfg(windows)]
            device_use_granted: false,
            #[cfg(windows)]
            codex_tasks_granted: false,
            #[cfg(windows)]
            selection_shortcut: None,
            quota_accounts: BTreeSet::new(),
            launch_apps: BTreeMap::new(),
            #[cfg(windows)]
            source_refresh_seconds: None,
            #[cfg(windows)]
            market_revoked: false,
            status_page_disabled: false,
            status_page_settings_hidden: false,
            notice_history: NoticeHistory::default(),
        };
        if let Some(old) = self.records.get(&id) {
            if old.package.is_some() {
                return Err(fail("此插件 ID 已安装"));
            }
            if old.origin != path || old.from_market {
                return Err(fail("保留数据属于原本地清单，请从原位置重装"));
            }
            record.storage = old.storage.clone();
            record.notice_history = old.notice_history.clone();
            record.values = old.values.clone();
        } else if self.path(&id).exists() && !self.invalid.contains(&id) {
            return Err(fail("已有无法读取的插件记录"));
        }
        record.values = pkg.settings_values(&record.values);
        record.package = Some(pkg);
        self.put(&id, record)?;
        self.invalid.remove(&id);
        Ok(())
    }
    fn installed(&self, id: &str) -> Result<Record> {
        self.records
            .get(id)
            .filter(|r| r.package.is_some())
            .cloned()
            .ok_or_else(|| fail("插件未安装"))
    }
    pub(crate) fn enable(&mut self, id: &str, on: bool) -> Result<()> {
        let mut r = self.installed(id)?;
        #[cfg(windows)]
        if on && r.market_revoked {
            return Err(fail("当前插件版本已撤回，请更新后启用"));
        }
        if r.package.as_ref().unwrap().manifest.is_material() {
            #[cfg(feature = "sdk-material")]
            if on || self.selected_material_id() == Some(id) {
                return self.activate_material(on.then_some(id), false);
            } else {
                return Ok(());
            }
            #[cfg(not(feature = "sdk-material"))]
            return Err(fail("当前版本未启用 GPU 材质支持"));
        }
        r.enabled = on;
        self.put(id, r)?;
        self.forget_view(id);
        Ok(())
    }

    pub(crate) fn set_status_page_enabled(&mut self, id: &str, on: bool) -> Result<()> {
        self.set_status_page_display(id, on, false)
    }

    pub(crate) fn set_status_page_display(&mut self, id: &str, on: bool, hide_settings: bool) -> Result<()> {
        let mut record = self.installed(id)?;
        let manifest = &record.package.as_ref().unwrap().manifest;
        if manifest.owner != "status" || !manifest.is_status_page() {
            return Err(fail("此插件没有独立状态页"));
        }
        let disabled = !on;
        let settings_hidden = disabled && hide_settings;
        let runtime_changed = record.status_page_disabled != disabled;
        if runtime_changed || record.status_page_settings_hidden != settings_hidden {
            record.status_page_disabled = disabled;
            record.status_page_settings_hidden = settings_hidden;
            self.put(id, record)?;
            if runtime_changed {
                self.forget_view(id);
            }
        }
        Ok(())
    }

    pub(crate) fn status_page_settings_hidden(&self, id: &str) -> bool {
        self.records.get(id).is_some_and(|record| {
            record.status_page_disabled && record.status_page_settings_hidden
        })
    }

    #[cfg(windows)]
    fn source_kind(&self, id: &str) -> Option<SourceKind> {
        self.records.get(id)?.source_kind()
    }

    #[cfg(windows)]
    fn source_grant(&self, id: &str) -> Option<&SourceGrant> {
        self.records.get(id)?.source_grant()
    }

    fn save(&mut self, id: &str, v: Values) -> Result<()> {
        let mut r = self.installed(id)?;
        #[cfg(windows)]
        let v = {
            let mut values = v;
            if let Some(seconds) = values.remove(source_https::REFRESH_FIELD) {
                let min = r.network().and_then(|network| network.min_refresh_seconds)
                    .ok_or_else(|| fail("此插件未开放刷新间隔设置"))?;
                let seconds = seconds.parse::<u32>().ok()
                    .filter(|value| (min..=source_https::MAX_REFRESH_SECONDS).contains(value))
                    .ok_or_else(|| fail("刷新间隔超出允许范围"))?;
                r.source_refresh_seconds = Some(seconds);
            }
            values
        };
        if !r
            .package
            .as_ref()
            .unwrap()
            .manifest
            .settings
            .iter()
            .all(|f| v.get(&f.key).is_some_and(|s| valid_field(f, s)))
        {
            return Err(fail("请检查设置格式和取值范围"));
        }
        #[cfg(windows)]
        let keep_sources = matches!(r.source_grant(), Some(SourceGrant::HttpsSources { .. }))
            && r.network().is_some_and(|network| network.same_source_urls(&r.values, &v));
        #[cfg(windows)]
        let interval = r.refresh_interval();
        // 重新保存置顶轮播时，解除便签内临时选择的单张常驻。
        if id == "daozai.notes" && v.get("pin_mode").is_some_and(|mode| mode == "rotate") {
            if let Some(storage) = r.storage.as_object_mut() {
                storage.remove("pin_override");
            }
        }
        r.values = v;
        self.put(id, r)?;
        #[cfg(windows)]
        if keep_sources {
            // 旧设置只允许回收已开始的网络读取，不再提交画面或私有存储。
            if let Some(fetch) = self.source_fetch.get_mut(id) {
                let previous = fetch.next_due();
                fetch.set_interval(interval);
                if let Some(due) = fetch.next_due() {
                    let next = self.next.entry(id.to_owned()).or_insert(RefreshDeadline::Fixed(due));
                    if let RefreshDeadline::Fixed(next) = next {
                        *next = if Some(*next) == previous { due } else { (*next).min(due) };
                    }
                }
            }
            self.source_settings_pending.insert(id.to_owned());
            self.interactions.forget(id);
            self.errors.remove(id);
            self.drafts.remove(id);
            return Ok(());
        }
        self.forget_view(id);
        Ok(())
    }
    #[cfg(windows)]
    fn codex_tasks_granted(&self, id: &str) -> bool {
        self.records.get(id).is_some_and(|record| {
            record.codex_tasks_granted
                && record.package.as_ref().is_some_and(|pkg| pkg.manifest.has_capability("codex.tasks"))
        })
    }

    #[cfg(windows)]
    pub(crate) fn codex_live_granted(&self, id: &str) -> bool {
        self.codex_tasks_granted(id)
            && self.records.get(id).is_some_and(|record| {
                record.enabled && record.owner_on(false, false, false)
            })
    }

    #[cfg(windows)]
    pub(crate) fn set_codex_tasks_grant(&mut self, id: &str, granted: bool) -> Result<()> {
        let mut record = self.installed(id)?;
        if !record.package.as_ref().unwrap().manifest.has_capability("codex.tasks") {
            return Err(fail("此插件未声明 Codex 任务能力"));
        }
        if record.codex_tasks_granted != granted {
            record.codex_tasks_granted = granted;
            self.put(id, record)?;
            self.forget_view(id);
        }
        Ok(())
    }

    #[cfg(windows)]
    fn set_selection_shortcut(&mut self, id: &str, shortcut: Option<plugin_selection::Shortcut>) -> Result<()> {
        let mut record = self.installed(id)?;
        if !record.package.as_ref().unwrap().manifest.has_capability("selection.read") {
            return Err(fail("此插件未声明划词读取能力"));
        }
        if shortcut.is_some() && self.records.iter().any(|(owner, other)| {
            owner != id && other.selection_shortcut.is_some()
        }) {
            return Err(fail(crate::tr!("请先撤销另一个插件的划词授权", "Revoke selection access for the other plugin first")));
        }
        if record.selection_shortcut != shortcut {
            record.selection_shortcut = shortcut;
            self.put(id, record)?;
            self.forget_view(id);
        }
        Ok(())
    }

    #[cfg(windows)]
    fn selection_owner(&self) -> Option<(String, plugin_selection::Shortcut)> {
        self.records.iter().find_map(|(id, record)| {
            let shortcut = record.selection_shortcut?;
            (record.enabled && !record.market_revoked && record.owner_on(false, false, false)
                && record.subscribes_to(EventName::SelectionTriggered)).then(|| (id.clone(), shortcut))
        })
    }

    #[cfg(windows)]
    pub(crate) fn poll_selection(&mut self, ctx: &eframe::egui::Context, visible: bool) {
        let owner = visible.then(|| self.selection_owner()).flatten();
        self.interactions.discard_selections(owner.as_ref().map(|(id, _)| id.as_str()));
        if let Some((id, started, text)) = self.selection.poll(ctx, owner) {
            self.deliver_selection(id, started, text);
        }
    }

    #[cfg(windows)]
    fn deliver_selection(&mut self, id: String, started: Instant, text: String) {
        if started.elapsed() < plugin_selection::MAX_AGE
            && self.selection_owner().is_some_and(|(owner, _)| owner == id)
        {
            self.interactions.queue_selection(id, started, text);
        }
    }

    pub(crate) fn set_input_state(&mut self, state: crate::input::PluginInputState) {
        if self.input_state.as_ref() == Some(&state) {
            return;
        }
        self.input_state = Some(state);
        self.next.retain(|id, _| !self.records.get(id).is_some_and(|record| {
            record.enabled && record.source_kind().is_none()
                && record.package.as_ref().is_some_and(|pkg| pkg.manifest.has_capability("input.state"))
        }));
    }

    #[cfg(windows)]
    fn poll_codex_tasks(&mut self) {
        let active = |record: &Record| {
            record.enabled && record.codex_tasks_granted && record.owner_on(false, false, false)
                && record.package.as_ref().is_some_and(|pkg| pkg.manifest.has_capability("codex.tasks"))
        };
        let enabled = self.records.values().any(active);
        let changed = self.codex_watcher.poll(enabled);
        if !enabled {
            self.codex_snapshot = Default::default();
        } else if let Some(snapshot) = changed {
            self.codex_snapshot = snapshot;
            self.next.retain(|id, _| !active(&self.records[id]));
        }
    }

    fn uninstall(&mut self, id: &str, keep: bool) -> Result<()> {
        let record = self.installed(id)?;
        #[cfg(windows)]
        return source_secrets::with_changes(id, &source_secrets::cleared_record(&record), || {
            self.finish_uninstall(id, keep, record)
        });
        #[cfg(not(windows))]
        self.finish_uninstall(id, keep, record)
    }

    fn finish_uninstall(&mut self, id: &str, keep: bool, mut r: Record) -> Result<()> {
        #[cfg(feature = "sdk-material")]
        if self.selected_material.as_deref() == Some(id) {
            self.activate_material(None, false)?;
        }
        if keep {
            r.package = None;
            r.enabled = false;
            r.material_granted = false;
            r.source_grant = None;
            r.quota_accounts.clear();
            r.launch_apps.clear();
            #[cfg(windows)]
            {
                r.device_use_granted = false;
                r.codex_tasks_granted = false;
                r.selection_shortcut = None;
            }
            r.status_page_disabled = false;
            r.status_page_settings_hidden = false;
            self.put(id, r)?
        } else {
            self.forget_appearance(id)?;
            fs::remove_file(self.path(id))?;
            self.records.remove(id);
            if r.is_page_shortcuts() {
                self.refresh_page_shortcuts();
            }
            #[cfg(windows)]
            {
                self.cancel_market(id);
                if id == WIRELESS_PLUGIN_ID {
                    self.sync_wireless();
                }
            }
        }
        self.forget_view(id);
        self.restore_pins();
        Ok(())
    }
    /// 移除重启检查没通过的安装记录。插件已经停止运行，这里只删掉留下的记录文件。
    fn remove_invalid(&mut self, id: &str) -> Result<()> {
        if !self.invalid.contains(id) {
            return Err(fail("没有需要移除的记录"));
        }
        match fs::remove_file(self.path(id)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        self.invalid.remove(id);
        Ok(())
    }
    pub fn pause_owner(&mut self, owner: &str) {
        let records = &self.records;
        let belongs = |id: &str| {
            records
                .get(id)
                .and_then(|record| record.package.as_ref())
                .is_some_and(|package| package.manifest.owner == owner)
        };
        match owner {
            "tasks" => {
                self.cards.clear();
                self.live.retain(|surface| *surface != Surface::TasksCard);
            }
            "calendar" => {
                self.markers.clear();
                self.live.retain(|surface| *surface != Surface::CalendarMarker);
            }
            "quota" => {
                self.quota.clear();
                self.live.retain(|surface| *surface != Surface::Quota);
            }
            "status" => self.status.clear(),
            _ => {}
        }
        self.cards.retain(|id, _| !belongs(id));
        self.markers.retain(|id, _| !belongs(id));
        self.quota.retain(|id, _| !belongs(id));
        self.next.retain(|id, _| !belongs(id));
        self.status.retain(|id, _| !belongs(id));
        self.interactions.retain(|id| !belongs(id));
        #[cfg(windows)]
        {
            self.source_fetch.retain(|id, _| !belongs(id));
            self.source_settings_pending.retain(|id| !belongs(id));
            self.device_use.retain(|id| !belongs(id));
        }
        self.pinned.retain_outputs(|id| !belongs(id));
        for (id, job) in &self.jobs {
            if belongs(id) {
                job.cancelled.store(true, Ordering::Release);
            }
        }
    }

    #[cfg(test)]
    fn tick(&mut self, tasks_on: bool, calendar_on: bool, today: &str) {
        self.tick_features(tasks_on, calendar_on, false, today);
    }

    #[cfg(test)]
    pub(crate) fn tick_features(&mut self, tasks_on: bool, calendar_on: bool, quota_on: bool, today: &str) {
        self.tick_features_with_visible_status(tasks_on, calendar_on, quota_on, today, |_| false);
    }

    pub(crate) fn tick_features_with_visible_status(
        &mut self, tasks_on: bool, calendar_on: bool, quota_on: bool, today: &str, visible: impl Fn(&str) -> bool,
    ) {
        self.tick_features_at(tasks_on, calendar_on, quota_on, today, visible, Instant::now());
    }

    fn tick_features_at(
        &mut self, tasks_on: bool, calendar_on: bool, quota_on: bool, today: &str, visible: impl Fn(&str) -> bool, now: Instant,
    ) {
        let standard_interval = Duration::from_secs(u64::from(default_refresh()));
        self.poll_local_reloads(now);
        #[cfg(windows)]
        self.poll_market();
        let new_day = calendar_on && self.calendar_day != today;
        for (owner, surface, on) in [
            ("tasks", Surface::TasksCard, tasks_on),
            ("calendar", Surface::CalendarMarker, calendar_on),
            ("quota", Surface::Quota, quota_on),
        ] {
            let was_on = self.live.contains(&surface);
            if !on {
                if was_on {
                    self.pause_owner(owner);
                }
            } else if !was_on || (surface == Surface::CalendarMarker && new_day) {
                if was_on {
                    // 换日：昨天的标注作废，日程归属的插件也重新计算。
                    self.pause_owner(owner);
                }
                self.recompute_surface(owner, surface);
                self.live.push(surface);
            }
        }
        if calendar_on {
            self.calendar_day = today.to_owned();
        }
        #[cfg(windows)]
        {
            self.tick_device_use(tasks_on, calendar_on, quota_on);
            self.poll_codex_tasks();
        }
        #[cfg(windows)]
        for (id, job) in &self.jobs {
            if job.requires_visible_action && !visible(id) {
                job.cancelled.store(true, Ordering::Release);
            }
        }
        let finished: Vec<_> = self
            .jobs
            .iter()
            .filter_map(|(id, job)| match job.result.try_recv() {
                Ok(result) => Some((id.clone(), result)),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some((id.clone(), Err("插件线程退出".into()))),
            })
            .collect();
        for (id, result) in finished {
            let job = self.jobs.remove(&id).unwrap();
            let is_action = job.action.is_some();
            if job.cancelled.load(Ordering::Acquire) {
                continue;
            }
            #[cfg(windows)]
            {
                if let Ok(mut fetch) = job.fetch.try_recv() {
                    fetch.set_interval(self.records[&id].refresh_interval());
                    if let Some(next) = fetch.next_due() {
                        self.next.insert(id.clone(), RefreshDeadline::Fixed(next));
                    }
                    self.source_fetch.insert(id.clone(), fetch);
                }
                if self.source_settings_pending.contains(&id) {
                    continue;
                }
            }
            let preserve_status = job.settings_refresh && self.status.get(&id).is_some_and(|entry| {
                entry.as_ref().is_ok_and(|(_, status)| status.fresh_at(chrono::Utc::now().timestamp())
                    && status.state != crate::plugin_status::StatusState::Offline)
            });
            self.interactions.action_changed |= is_action;
            let stale_view = job.pinned_entry.as_ref() != self.interactions.entry_for(&id);
            if stale_view && job.is_refresh {
                continue;
            }
            #[cfg(windows)]
            if let Ok(Rendered::Output(output, _)) = &result {
                if let Some(app) = &output.launch_app {
                    let opened = if visible(&id) { self.launch_granted_app(&id, app) }
                        else { Err(fail("请在插件可见时启动已授权的应用")) };
                    if let Err(error) = opened {
                        self.interactions.finish_pinned_action(&id, false);
                        self.errors.insert(id, error.to_string());
                        continue;
                    }
                }
                if let Some(task) = &output.open_codex_task {
                    let opened = if self.codex_tasks_granted(&id) {
                        self.codex_snapshot.open_task(&task.id)
                    } else {
                        Err("请先授权 Codex 任务")
                    };
                    if let Err(error) = opened {
                        self.interactions.finish_pinned_action(&id, false);
                        self.errors.insert(id, error.to_owned());
                        continue;
                    }
                }
            }
            let result = result.and_then(|rendered| {
                    let Rendered::Output(mut output, staged) = rendered else {
                        return Ok(None);
                    };
                    if let Some(staged) = staged {
                        crate::model::replace_file(&staged.0, &self.path(&id))
                            .map_err(|e| e.to_string())?;
                        self.records.get_mut(&id).unwrap().storage = std::mem::take(&mut output.storage);
                    }
                    Ok(Some(output))
                });
            if is_action {
                self.interactions.finish_pinned_action(&id, matches!(&result, Ok(Some(_))));
            }
            if let Some(next) = self.next.get_mut(&id) {
                next.record_result(matches!(&result, Ok(Some(_))));
            }
            match result {
                Ok(Some(ref output)) if preserve_status && output.status.as_ref().is_none_or(|status| {
                    status.state == crate::plugin_status::StatusState::Offline
                }) => {}
                Ok(Some(Output { card, marker, quota, status, notice, next_refresh_at, pinned, goto, form_reads, .. })) => {
                    if let Some((event, page)) = job.keyboard_event.zip(goto) {
                        self.keyboard_jump = Some((event, page));
                    }
                    #[cfg(windows)]
                    if let Some(notice) = notice {
                        self.interactions.notices.insert(id.clone(), notice);
                    }
                    #[cfg(not(windows))]
                    let _ = notice;
                    // 切页前受理的动作和事件照常生效，页面由新入口的刷新绘制。
                    if stale_view { continue; }
                    let previous = self.status.get(&id).and_then(|result| result.as_ref().ok()).map(|(_, status)| status);
                    let submitted = job.action.as_ref().map(|(_, form)| (form, &form_reads));
                    self.interactions.update_form(&id, previous, status.as_ref(), job.background_refresh, submitted);
                    self.errors.remove(&id);
                    let Some(manifest) = self
                        .records
                        .get(&id)
                        .and_then(|record| record.package.as_ref())
                        .map(|package| &package.manifest)
                    else {
                        continue;
                    };
                    if let (Some(at), Some(RefreshDeadline::Fixed(next))) =
                        (next_refresh_at, self.next.get_mut(&id))
                    {
                        if manifest.has_capability("timer") {
                            let delay = script_settings::next_delay(
                                chrono::Utc::now().timestamp(), at, manifest.refresh_seconds.max(default_refresh()),
                            );
                            let script_due = (now + delay).max(now + standard_interval);
                            if job.settings_refresh && !job.reading_source {
                                *next = (*next).min(script_due);
                            } else {
                                *next = (*next).min(script_due).max(now + standard_interval);
                            }
                        }
                    }
                    let live = self.live.clone();
                    for surface in manifest.surfaces() {
                        // 模块关着时这一位置的结果直接丢掉，重新打开时会补算。
                        let shown = surface == Surface::StatusPage || live.contains(&surface);
                        match surface {
                            Surface::IslandPinned => self.pinned.set_output(&id, pinned.as_ref()),
                            Surface::StatusPage => match &status {
                                Some(status) => {
                                    self.interactions.revision += 1;
                                    self.status.insert(id.clone(), Ok((self.interactions.revision, status.clone())));
                                }
                                None => {
                                    self.status.remove(&id);
                                }
                            },
                            Surface::Quota => match &quota {
                                Some(quota) if shown => {
                                    self.quota.insert(id.clone(), quota.clone());
                                }
                                _ => {
                                    self.quota.remove(&id);
                                }
                            },
                            Surface::TasksCard => {
                                if shown && !card.trim().is_empty() {
                                    self.cards.insert(id.clone(), card.clone());
                                } else {
                                    self.cards.remove(&id);
                                }
                            }
                            Surface::CalendarMarker => {
                                if shown && !marker.trim().is_empty() {
                                    self.markers.insert(id.clone(), marker.clone());
                                } else {
                                    self.markers.remove(&id);
                                }
                            }
                        }
                    }
                }
                _ if stale_view => {}
                Ok(None) if preserve_status => {}
                Ok(None) => {
                    self.errors.remove(&id);
                    if !job.background_refresh { self.interactions.forms.remove(&id); }
                    self.pinned.set_output(&id, None);
                    self.status.insert(id, Err(StatusHealth::Offline));
                }
                Err(e) if e == devtools::SCRIPT_TIMEOUT && !is_action => {
                    if !job.reading_source && !self.errors.get(&id).is_some_and(|error| error == &e) {
                        // 调度超时后用原输入补算一次，已有画面与常驻继续显示。
                        self.next.remove(&id);
                    }
                    self.errors.insert(id, e);
                }
                Err(e) if is_action || preserve_status => {
                    // 动作未提交，保留上一帧和表单，用户可以直接重试。
                    self.errors.insert(id, e);
                }
                Err(e) => {
                    self.cards.remove(&id);
                    self.markers.remove(&id);
                    self.quota.remove(&id);
                    self.status.remove(&id);
                    if !job.background_refresh { self.interactions.forms.remove(&id); }
                    self.pinned.set_output(&id, None);
                    self.errors.insert(id, e);
                }
            }
        }
        if self.jobs.len() >= 2 {
            return;
        }
        let due: Vec<_> = self
            .records
            .iter()
            .filter(|(id, r)| {
                #[cfg(windows)]
                let settings_due = self.source_settings_pending.contains(*id);
                #[cfg(not(windows))]
                let settings_due = false;
                !self.jobs.contains_key(*id)
                    && !self.interactions.holds_page(id)
                    && !self.interactions.notices.contains_key(*id)
                    && r.enabled
                    && r.package.as_ref().is_some_and(|pkg| {
                        r.owner_on(tasks_on, calendar_on, quota_on)
                            && (settings_due || self.interactions.has_call(id) || self.next.get(*id).is_none_or(|next| {
                                pkg.manifest.has_capability("timer")
                                    && next.due(|| if visible(id) { r.refresh_interval() } else { standard_interval }) <= now
                            }))
                    })
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            if self.jobs.len() >= 2 {
                break;
            }
            #[cfg(windows)]
            let cached_source = if self.source_settings_pending.contains(&id) {
                self.records[&id].network().zip(self.source_fetch.get(&id))
                    .and_then(|(network, fetch)| network.cached_sources(fetch))
            } else {
                None
            };
            #[cfg(not(windows))]
            let cached_source: Option<SourceInput> = None;
            let record = &self.records[&id];
            let reading_source = cached_source.is_none() && record.source_grant().is_some()
                && (record.package.as_ref().unwrap().manifest.requires_read_source() || self.interactions.has_call(&id));
            // 慢数据源只占一个后台名额，普通插件仍可刷新。
            if reading_source && self.jobs.values().any(|job| job.reading_source) {
                continue;
            }
            #[cfg(windows)]
            let settings_refresh = self.source_settings_pending.remove(&id);
            #[cfg(not(windows))]
            let settings_refresh = false;
            let background_refresh = !settings_refresh && !self.interactions.has_call(&id);
            let call = if settings_refresh { Call::Refresh } else { self.interactions.pop_call(&id) };
            #[cfg(windows)]
            if matches!(&call, Call::Selection { started, .. } if started.elapsed() >= plugin_selection::MAX_AGE) {
                continue;
            }
            let pinned_entry = call.pinned_entry(self.interactions.entry_for(&id)).cloned();
            let worker_entry = pinned_entry.clone();
            let action = call.action().map(|(id, form)| (id.to_owned(), form.clone()));
            let is_action = action.is_some();
            let is_refresh = matches!(&call, Call::Refresh);
            #[cfg(windows)]
            let requires_visible_action = call.write_action_id().is_some() && self.records[&id].package.as_ref()
                .is_some_and(|pkg| !pkg.manifest.write_sources.is_empty()
                    || pkg.manifest.https_post() || pkg.manifest.has_capability("apps.launch"));
            #[cfg(windows)]
            if requires_visible_action && !visible(&id) { continue; }
            let keyboard_event = call.host_event_id(EventName::KeyboardKey).map(str::to_owned);
            let mut r = self.records[&id].clone();
            let today = today.to_owned();
            let interval = r.refresh_interval();
            if cached_source.is_none() {
                let next = if interval < standard_interval && r.source_kind() == Some(SourceKind::Loopback) {
                    let attempt_interval = if visible(&id) { interval } else { standard_interval };
                    RefreshDeadline::loopback(now, attempt_interval, self.next.get(&id))
                } else {
                    RefreshDeadline::Fixed(now + interval.max(standard_interval))
                };
                self.next.insert(id.clone(), next);
            }
            static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let stage = self
                .path(&id)
                .with_extension(format!("{}-{seq}.pending", std::process::id()));
            let cancelled = Arc::new(AtomicBool::new(false));
            let worker_cancelled = Arc::clone(&cancelled);
            #[cfg(windows)]
            let (send_fetch, fetch_report) = std::sync::mpsc::channel();
            #[cfg(windows)]
            let mut fetch = self.source_fetch.get(&id).cloned().unwrap_or_default();
            #[cfg(windows)]
            if settings_refresh && cached_source.is_none() {
                if let Some(minimum) = r.network().and_then(|network| network.min_refresh_seconds) {
                    fetch.retry_cold_after_save(now, Duration::from_secs(u64::from(minimum)));
                }
            }
            let script_logs = self.devtools.logs.clone();
            #[cfg(windows)]
            let codex = self.codex_tasks_granted(&id).then(|| self.codex_snapshot.clone());
            let input_state = r.package.as_ref().filter(|pkg| pkg.manifest.has_capability("input.state"))
                .and(self.input_state.as_ref()).cloned();
            let quota_accounts = self.shared_quota(&r);
            let plugin_id = id.clone();
            let run = move || {
                let source = match (cached_source, r.source_grant()) {
                    (Some(source), _) => source,
                    #[cfg(windows)]
                    (None, Some(SourceGrant::HttpsSources { .. })) => {
                        let package = r.package.as_ref().unwrap();
                        let source = r.network().unwrap().read_sources(
                            &package.manifest.id, &r.values, &worker_cancelled, &mut fetch, interval,
                        );
                        let _ = send_fetch.send(fetch);
                        source
                    }
                    #[cfg(windows)]
                    (None, Some(grant @ (SourceGrant::Https { url } | SourceGrant::HttpsPrivate { url, .. }))) => {
                        let private = match grant { SourceGrant::HttpsPrivate { ip, .. } => Some(*ip), _ => None };
                        let source = r.network().unwrap().read_single(
                            &plugin_id, url, private, &worker_cancelled, &mut fetch, interval,
                        );
                        let _ = send_fetch.send(fetch);
                        source
                    }
                    #[cfg(windows)]
                    (None, Some(SourceGrant::HttpsPost { .. })) => SourceInput::Ready { text: String::new() },
                    #[cfg(windows)]
                    (None, Some(SourceGrant::LoopbackActions { url, bearer, .. })) => {
                        let result = loopback_secret(&plugin_id, *bearer)
                            .and_then(|token| source_read::read_http(url, token.as_deref(), &worker_cancelled));
                        match result {
                            Ok(text) => SourceInput::Ready { text },
                            Err(_) => SourceInput::Offline,
                        }
                    }
                    (None, Some(grant)) => match grant.read(&worker_cancelled) {
                        Ok(text) => SourceInput::Ready { text },
                        Err(_) => SourceInput::Offline,
                    },
                    (None, None) => SourceInput::Unconfigured,
                };
                if worker_cancelled.load(Ordering::Acquire) {
                    return Err("读取已取消".into());
                }
                #[cfg(windows)]
                if matches!(&call, Call::Selection { started, .. } if started.elapsed() >= plugin_selection::MAX_AGE) {
                    worker_cancelled.store(true, Ordering::Release);
                    return Err("划词事件已过期".into());
                }
                let package = r.package.as_ref().unwrap();
                if matches!(&call, Call::Refresh)
                    && package.manifest.is_status_page()
                    && matches!(&source, SourceInput::Offline | SourceInput::OfflineWithReason { .. })
                {
                    return Ok(Rendered::StatusOffline);
                }
                let mut logs = Vec::new();
                #[cfg(windows)]
                let status_offline = package.manifest.is_status_page()
                    && matches!(&source, SourceInput::Multiple(_))
                    && !source.ready();
                #[cfg(windows)]
                let codex_input = codex.as_ref().map(serde_json::to_value).transpose().map_err(|error| error.to_string())?;
                #[cfg(not(windows))]
                let codex_input: Option<Value> = None;
                #[cfg(windows)]
                let write_action_id = call.write_action_id().map(str::to_owned);
                let output = package.render_input_with_context(
                    &r.values, &r.storage, &today, source.clone(), call, None, codex_input.as_ref(), worker_entry.as_ref(), input_state.as_ref(),
                    quota_accounts.clone(), Some(&r.launch_apps), &mut logs,
                );
                if worker_cancelled.load(Ordering::Acquire) {
                    return Err("读取已取消".into());
                }
                if !r.from_market {
                    if let Err(error) = &output {
                        let detail = error.to_string();
                        if detail.starts_with("插件画面有误") {
                            logs.push(detail);
                        }
                    }
                    script_logs.append(&plugin_id, std::mem::take(&mut logs));
                }
                let (output, _) = output.map_err(|error| error.to_string())?;
                #[cfg(windows)]
                let output = if output.request.is_some() || output.https_post.is_some() {
                    let id = write_action_id.ok_or("网络提交需要用户点击")?;
                    let response = match (r.source_grant(), &output.request, &output.https_post) {
                        (Some(SourceGrant::LoopbackActions { url, sources, bearer }), Some(request), None) if source.ready() =>
                            loopback_secret(&plugin_id, *bearer).and_then(|token|
                                source_write::execute(&plugin_id, url, sources, token.as_deref(), request, &worker_cancelled)),
                        (Some(grant @ SourceGrant::HttpsPost { .. }), None, Some(body)) =>
                            r.network().unwrap().post(&plugin_id, grant, body, &worker_cancelled),
                        _ => return Err("请先授权网络提交并连接数据源".into()),
                    };
                    let call = Call::WriteResult { id, result: response.unwrap_or_else(|err| json!({"error":err.to_string()})) };
                    let result = package.render_input_with_context(
                        &r.values, &output.storage, &today, source, call, None, codex_input.as_ref(),
                        worker_entry.as_ref(), input_state.as_ref(), quota_accounts, Some(&r.launch_apps), &mut logs,
                    ).map(|(output, _)| output).map_err(|e| e.to_string());
                    if !r.from_market { script_logs.append(&plugin_id, logs); }
                    result?
                } else { output };
                #[cfg(windows)]
                if status_offline {
                    return Ok(Rendered::StatusOffline);
                }
                let staged = if r.storage != output.storage {
                    r.storage = output.storage.clone();
                    let data = serde_json::to_vec(&r).map_err(|e| e.to_string())?;
                    crate::model::atomic_write(&stage, &data).map_err(|e| e.to_string())?;
                    Some(Staged(stage))
                } else {
                    None
                };
                Ok(Rendered::Output(output, staged))
            };
            let (completed, result) = std::sync::mpsc::channel();
            let repaint = self.interactions.action_repaint.clone().filter(|_| is_action);
            let worker = std::thread::Builder::new().name("daozai-plugin-read".into()).spawn(move || {
                let _ = completed.send(run());
                if let Some(ctx) = repaint { ctx.request_repaint(); }
            });
            match worker {
                Ok(_worker) => {
                    self.jobs.insert(id, Job {
                        cancelled,
                        reading_source,
                        action,
                        #[cfg(windows)]
                        requires_visible_action,
                        is_refresh,
                        background_refresh,
                        pinned_entry,
                        settings_refresh,
                        keyboard_event,
                        #[cfg(windows)]
                        fetch: fetch_report,
                        #[cfg(test)]
                        worker: _worker,
                        result,
                    });
                }
                Err(_) => {
                    if let Some(next) = self.next.get_mut(&id) {
                        next.record_result(false);
                    }
                    let message = if is_action {
                        self.interactions.finish_pinned_action(&id, false);
                        "暂时无法启动插件操作，请稍后重试"
                    } else {
                        self.status.remove(&id);
                        "暂时无法启动插件刷新，请稍后重试"
                    };
                    self.errors.insert(id, message.into());
                }
            }
        }
    }

    /// 某个模块重新打开或换日时，让带有这个输出位置、但归属在别处的插件马上重算。
    fn recompute_surface(&mut self, owner: &str, surface: Surface) {
        let ids: Vec<_> = self
            .records
            .iter()
            .filter(|(_, record)| {
                record.package.as_ref().is_some_and(|package| {
                    package.manifest.owner != owner && package.manifest.has_surface(surface)
                })
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(job) = self.jobs.get(&id) {
                job.cancelled.store(true, Ordering::Release);
            }
            self.next.remove(&id);
            #[cfg(windows)]
            self.device_use.forget(&id);
        }
    }

    pub(crate) fn quota_sources(&self) -> impl Iterator<Item = (&str, &str, &PluginQuota)> {
        self.quota.iter().filter_map(|(id, quota)| {
            let record = self.records.get(id).filter(|record| record.enabled)?;
            let package = record.package.as_ref()?;
            Some((id.as_str(), package.manifest.name.as_str(), quota))
        })
    }

    pub(crate) fn refresh_quota(&mut self) {
        self.next.retain(|id, _| {
            !self.records.get(id).and_then(|record| record.package.as_ref())
                .is_some_and(|package| package.manifest.is_quota_source())
        });
    }

    pub(crate) fn status_page_preferences(&self) -> impl Iterator<Item = (&str, &str, bool, bool)> {
        self.status_page_preferences_for(false)
    }

    pub(crate) fn independent_status_page_preferences(&self) -> impl Iterator<Item = (&str, &str, bool, bool)> {
        self.status_page_preferences_for(true)
    }

    fn status_page_preferences_for(&self, independent_only: bool) -> impl Iterator<Item = (&str, &str, bool, bool)> {
        self.records.iter().filter_map(move |(id, record)| {
            let manifest = &record.package.as_ref()?.manifest;
            if !manifest.is_status_page() || (independent_only && manifest.owner != "status") {
                return None;
            }
            Some((
                id.as_str(),
                manifest.name.as_str(),
                record.enabled,
                self.status_page_owner_enabled(record, manifest),
            ))
        })
    }

    fn status_page_owner_enabled(&self, record: &Record, manifest: &Manifest) -> bool {
        if manifest.owner == "status" {
            return !record.status_page_disabled;
        }
        capabilities::SCRIPT_OWNERS.iter().any(|(owner, surfaces)| {
            *owner == manifest.owner.as_str() && surfaces.iter().any(|surface| self.live.contains(surface))
        })
    }

    pub(crate) fn status_pages(&self) -> impl Iterator<Item = (&str, &str)> {
        self.status_page_preferences()
            .filter_map(|(id, name, plugin_on, page_on)| (plugin_on && page_on).then_some((id, name)))
    }

    pub(crate) fn status_layout(&self, id: &str) -> Option<&StatusLayout> {
        self.records
            .get(id)?
            .package
            .as_ref()?
            .manifest
            .status_layout
            .as_ref()
    }

    pub(crate) fn navigation_icon(&self, id: &str) -> Option<&NavigationIcon> {
        self.records.get(id)?.package.as_ref()?.manifest.navigation_icon.as_ref()
    }

    pub(crate) fn status_title_accent(&self, id: &str) -> Option<(&str, Option<[u8; 3]>)> {
        let manifest = &self.records.get(id)?.package.as_ref()?.manifest;
        let suffix = manifest.title_accent.as_deref()?;
        let color = manifest.status_layout.as_ref().and_then(|layout| layout.style.accent_rgb());
        Some((suffix, color))
    }

    #[cfg(windows)]
    pub(crate) fn source_attribution(
        &self,
        id: &str,
    ) -> Option<(&str, Option<&str>, Option<&chrono::DateTime<chrono::Local>>)> {
        let attribution = self.records.get(id)?.package.as_ref()?.manifest.attribution.as_ref()?;
        let last_success = self.source_fetch.get(id).and_then(|fetch| fetch.last_success.as_ref());
        Some((&attribution.label, attribution.url.as_deref(), last_success))
    }

    pub(crate) fn status_page(&self, id: &str) -> Option<(&str, Option<&PluginStatus>, StatusHealth)> {
        let record = self
            .records
            .get(id)
            .filter(|record| record.enabled)?;
        let package = record
            .package
            .as_ref()
            .filter(|package| package.manifest.is_status_page())?;
        if !self.status_page_owner_enabled(record, &package.manifest) {
            return None;
        }
        let (snapshot, health) = match self.status.get(id) {
            Some(Ok((_, snapshot))) if snapshot.fresh_at(chrono::Utc::now().timestamp()) => {
                (Some(snapshot), StatusHealth::Ready)
            }
            Some(Ok(_)) => (None, StatusHealth::Stale),
            Some(Err(health)) => (None, *health),
            None if package.manifest.requires_read_source() && record.source_grant().is_none() => {
                (None, StatusHealth::Unconfigured)
            }
            None if self.errors.get(id).is_some_and(|error| error.starts_with("插件画面有误")) => {
                (None, StatusHealth::CanvasInvalid)
            }
            None if self.errors.get(id).is_some_and(|error| error != devtools::SCRIPT_TIMEOUT) => {
                (None, StatusHealth::Invalid)
            }
            None => (None, StatusHealth::Waiting),
        };
        Some((package.manifest.name.as_str(), snapshot, health))
    }
    pub fn has_card(&self) -> bool {
        !self.cards.is_empty()
    }

    pub fn calendar_annotation_enabled(&self) -> bool {
        self.records.values().any(|record| {
            record.enabled
                && record
                    .package
                    .as_ref()
                    .is_some_and(|package| package.manifest.has_surface(Surface::CalendarMarker))
        })
    }

    pub fn calendar_annotation(&self, today: &str) -> Option<&str> {
        if self.calendar_day != today {
            return None;
        }
        self.markers.values().next().map(String::as_str)
    }
}

impl Drop for LocalPlugins {
    fn drop(&mut self) {
        for job in self.jobs.values() {
            job.cancelled.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
#[path = "local_management_test.rs"]
mod management_test;
#[cfg(test)]
#[path = "local_tests.rs"]
mod tests;
#[cfg(all(test, windows))]
#[path = "source_lifecycle_tests.rs"]
mod source_lifecycle_tests;
#[cfg(all(test, windows))]
#[path = "quota_source_tests.rs"]
mod quota_source_tests;
#[cfg(all(test, windows))]
#[path = "status_source_tests.rs"]
mod status_source_tests;
#[cfg(test)]
#[path = "script_input_tests.rs"]
mod script_input_tests;
