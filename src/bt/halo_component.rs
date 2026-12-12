//! 无线电量增强的可选安装与版本校验。
use crate::updates::{self, Package};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use url::Url;

const REPOSITORY_PATH: &str = "/xiaotangtoken/xiaotang-daozai-plugins";
const MANIFEST_LIMIT: u64 = 1024;
const MAX_SIZE: u64 = 96 * 1024 * 1024;
const RECEIPT: &str = "component.json";
const CHOICE: &str = "enabled";
const TEST_FEED: &str = "wireless-battery-test.json";
const BUNDLED_VERSION: &str = "1.19.14";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub(crate) struct Component {
    directory: PathBuf,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    enabled: bool,
    work: Option<Arc<AtomicBool>>,
    active: Option<PathBuf>,
    // Some(None) is a verified legacy install without identifiable version metadata.
    verified_install: Option<Option<ComponentVersion>>,
    checking_cache: bool,
    error: Option<String>,
    update_result: Option<UpdateResult>,
}

#[derive(Clone, Copy)]
enum UpdateResult {
    Current,
    Updated,
    Installed,
}

pub(crate) struct Status {
    pub enabled: bool,
    pub busy: bool,
    pub installed: bool,
    pub verified_install: Option<Option<ComponentVersion>>,
    pub error: Option<String>,
    pub update_message: Option<&'static str>,
}

impl Component {
    pub(crate) fn load(directory: PathBuf) -> Self {
        let directory = std::path::absolute(&directory).unwrap_or(directory);
        let enabled = File::open(directory.join(CHOICE))
            .and_then(|file| {
                let mut choice = Vec::new();
                file.take(2).read_to_end(&mut choice)?;
                Ok(choice == b"1")
            })
            .unwrap_or(false);
        let component = Self {
            directory,
            state: Arc::new(Mutex::new(State {
                enabled,
                ..State::default()
            })),
        };
        if enabled {
            component.begin(false, false, || {});
        } else if component.cache_directory().join(RECEIPT).is_file() {
            // Disabled components are never started or installed. Check an existing
            // cache off the UI thread so the installed version still shows.
            component.state.lock().unwrap_or_else(|e| e.into_inner()).checking_cache = true;
            let probe = component.clone();
            if std::thread::Builder::new()
                .name("daozai-battery-cache-version".into())
                .spawn(move || {
                    let result = cached(&probe.cache_directory(), &AtomicBool::new(false));
                    let mut state = probe.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.checking_cache = false;
                    if !state.enabled && state.verified_install.is_none() {
                        state.verified_install = result.ok().map(|(_, version)| version);
                    }
                }).is_err() {
                component.state.lock().unwrap_or_else(|e| e.into_inner()).checking_cache = false;
            }
        }
        component
    }

    pub(crate) fn status(&self) -> Status {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        Status {
            enabled: state.enabled,
            busy: state.work.is_some() || state.checking_cache,
            installed: state.active.is_some(),
            verified_install: state.verified_install,
            error: state.error.clone(),
            update_message: state.update_result.map(|result| match result {
                UpdateResult::Current => crate::tr!("已是最新版", "Already up to date"),
                UpdateResult::Updated => crate::tr!("组件已更新", "Component updated"),
                UpdateResult::Installed => crate::tr!("组件已就绪", "Component ready"),
            }),
        }
    }

    pub(super) fn executable(&self) -> Option<PathBuf> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.active.clone().filter(|_| state.enabled)
    }

    pub(crate) fn set_enabled(
        &self,
        enabled: bool,
        download_usb: bool,
        wake: impl FnOnce() + Send + 'static,
    ) -> Result<(), String> {
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if enabled == state.enabled {
                return Ok(());
            }
            fs::create_dir_all(&self.directory)
                .and_then(|_| {
                    crate::model::atomic_write(
                        &self.directory.join(CHOICE),
                        if enabled { b"1" } else { b"0" },
                    )
                })
                .map_err(|_| "无法保存电量增强开关")?;
            state.enabled = enabled;
            state.error = None;
            state.update_result = None;
            if !enabled {
                if let Some(work) = state.work.take() {
                    work.store(true, Ordering::Relaxed);
                }
                state.active = None;
            }
        }
        if enabled {
            self.begin(download_usb, false, wake);
        }
        Ok(())
    }

    pub(crate) fn check_update(&self, wake: impl FnOnce() + Send + 'static) {
        self.begin(true, true, wake);
    }

    pub(crate) fn retry(&self, wake: impl FnOnce() + Send + 'static) {
        self.begin(true, false, wake);
    }

    fn cache_directory(&self) -> PathBuf {
        if bundled_asset().is_some() {
            // 为随本体分发的版本保留独立缓存，回退到旧版岛仔时还能使用原有组件。
            self.directory.join(BUNDLED_VERSION)
        } else {
            self.directory.clone()
        }
    }

    fn begin(&self, allow_download: bool, refresh: bool, wake: impl FnOnce() + Send + 'static) {
        let work = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if state.work.is_some() || !state.enabled {
                return;
            }
            let work = Arc::new(AtomicBool::new(false));
            state.work = Some(work.clone());
            state.error = None;
            state.update_result = None;
            work
        };
        let component = self.clone();
        let result = std::thread::Builder::new()
            .name("daozai-battery-component".into())
            .spawn(move || {
                let directory = component.cache_directory();
                let prepared = prepare_component(&directory, &work, allow_download, refresh);
                {
                    let mut state = component
                        .state
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    if state
                        .work
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &work))
                    {
                        state.work = None;
                        match prepared.and_then(|prepared| prepared.install(&directory)) {
                            Ok((path, version)) => {
                                state.verified_install = Some(version);
                                if refresh {
                                    state.update_result = Some(match &state.active {
                                        Some(active) if active == &path => UpdateResult::Current,
                                        Some(_) => UpdateResult::Updated,
                                        None => UpdateResult::Installed,
                                    });
                                }
                                state.active = Some(path);
                            }
                            Err(error) => state.error = Some(error),
                        }
                    }
                }
                wake();
            });
        if result.is_err() {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.work = None;
            state.error = Some("无法启动组件安装任务".into());
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    size: u64,
    hash: String,
}

impl Receipt {
    fn package(self, url: String) -> Option<Package> {
        (self.size > 0
            && self.size <= MAX_SIZE
            && self.hash.len() == 64
            && self.hash.bytes().all(|ch| ch.is_ascii_hexdigit()))
        .then(|| Package {
            url,
            size: self.size,
            hash: self.hash.to_ascii_lowercase(),
        })
    }
}

fn manifest_url() -> Url {
    Url::parse(&format!(
        "https://gitee.com{REPOSITORY_PATH}/raw/master/wireless-battery/component.json"
    ))
    .expect("固定的电量组件清单地址")
}

pub(crate) type ComponentVersion = [u32; 3];

fn component_version(value: &str) -> Option<ComponentVersion> {
    let mut parts = value.split('.');
    let mut version = [0; 3];
    for value in &mut version {
        let part = parts.next()?;
        *value = part.parse::<u32>().ok().filter(|value| value.to_string() == part)?;
    }
    parts.next().is_none().then_some(version)
}

fn read_manifest(reader: impl Read) -> Result<(ComponentVersion, Package), &'static str> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Manifest {
        version: String,
        size: u64,
        sha256: String,
    }

    const INVALID: &str = "电量组件发布信息无效";
    let mut bytes = Vec::new();
    reader
        .take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取电量组件发布信息")?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err(INVALID);
    }
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    let version = component_version(&manifest.version).ok_or(INVALID)?;
    let package = Receipt {
        size: manifest.size,
        hash: manifest.sha256,
    }
    .package(format!(
        "https://gitee.com{REPOSITORY_PATH}/releases/download/wireless-battery-v{}/daozai-halo.exe",
        manifest.version
    ))
    .ok_or(INVALID)?;
    Ok((version, package))
}

#[derive(Clone, Copy)]
enum Resource {
    Manifest,
    Asset,
}

fn https_on(url: &Url, host: &str) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some(host)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

fn numbered_file(path: &str, prefix: &str, suffix: &str) -> bool {
    path.strip_prefix(prefix)
        .and_then(|tail| tail.strip_suffix(suffix))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

fn gitee_attachment(url: &Url) -> bool {
    https_on(url, "gitee.com")
        && url
            .path()
            .strip_prefix(REPOSITORY_PATH)
            .is_some_and(|path| numbered_file(path, "/attach_files/", "/download/daozai-halo.exe"))
}

fn redirect_target(resource: Resource, first: &Url, from: &Url, location: &str) -> Option<Url> {
    let target = from.join(location).ok()?;
    let trusted = match resource {
        Resource::Manifest => {
            from == first
                && https_on(&target, "raw.giteeusercontent.com")
                && target.path() == first.path()
                && target
                    .query_pairs()
                    .any(|(key, value)| key == "signature" && !value.is_empty())
        }
        Resource::Asset if from == first => gitee_attachment(&target),
        Resource::Asset => {
            gitee_attachment(from)
                && https_on(&target, "foruda.gitee.com")
                && numbered_file(target.path(), "/attach_file/", "/daozai-halo.exe")
        }
    };
    trusted.then_some(target)
}

fn request_component(
    agent: &ureq::Agent,
    first: &Url,
    resource: Resource,
    cancel: &AtomicBool,
) -> Result<ureq::Response, String> {
    const REDIRECT_ERROR: &str = "电量组件下载地址发生非预期跳转";
    let manifest = matches!(resource, Resource::Manifest);
    let network_error = if manifest {
        "无法获取电量组件，请检查网络后重试"
    } else {
        "无法下载电量组件，请重试"
    };
    let mut url = first.clone();
    // 发布附件最多经过仓库附件页和文件服务器两跳。
    for _ in 0..3 {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消下载".into());
        }
        let mut request = agent
            .get(url.as_str())
            .set("User-Agent", concat!("Daozai/", env!("CARGO_PKG_VERSION")))
            .set("Accept", "*/*");
        if manifest {
            request = request.set("Cache-Control", "no-cache");
        }
        let response = request.call().map_err(|error| match error {
            ureq::Error::Status(404, _) if manifest => "官方电量组件暂未发布",
            _ => network_error,
        })?;
        match response.status() {
            200 => return Ok(response),
            301 | 302 | 303 | 307 | 308 => {
                url = response
                    .header("Location")
                    .and_then(|location| redirect_target(resource, first, &url, location))
                    .ok_or(REDIRECT_ERROR)?;
            }
            _ => return Err(network_error.into()),
        }
    }
    Err(REDIRECT_ERROR.into())
}

fn binary_path(directory: &Path, package: &Package) -> PathBuf {
    directory.join(format!("daozai-halo-{}.exe", package.hash))
}

// Metadata is keyed to the verified executable hash. Keep the old strict
// receipt schema intact so older island builds can still use the same cache.
fn version_path(directory: &Path, hash: &str) -> PathBuf {
    directory.join(format!("version-{hash}.txt"))
}

fn legacy_version(hash: &str) -> Option<ComponentVersion> {
    // Released 1.19.5 asset, also used by the existing acceptance feed.
    if hash == "336fd22b64ebecf659d3ada65d94ae9d0a9e787fe607fecd6840a9350aa39b99" {
        return Some([1, 19, 5]);
    }
    let bytes = bundled_asset()?;
    static BUNDLE_HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let bundle_hash = BUNDLE_HASH.get_or_init(|| {
        ring::digest::digest(&ring::digest::SHA256, bytes).as_ref()
            .iter().map(|byte| format!("{byte:02x}")).collect()
    });
    (hash == bundle_hash).then(|| component_version(BUNDLED_VERSION)).flatten()
}

fn cached(directory: &Path, cancel: &AtomicBool) -> Result<(PathBuf, Option<ComponentVersion>), String> {
    let invalid = || "电量组件需要重新下载".to_owned();
    let receipt = File::open(directory.join(RECEIPT)).map_err(|_| invalid())?;
    let package = serde_json::from_reader::<_, Receipt>(receipt.take(1024))
        .ok()
        .and_then(|receipt| receipt.package(String::new()))
        .ok_or_else(invalid)?;
    let path = binary_path(directory, &package);
    if !fs::symlink_metadata(&path)
        .is_ok_and(|meta| meta.file_type().is_file() && meta.len() == package.size)
    {
        return Err(invalid());
    }
    let mut executable = File::open(&path).map_err(|_| invalid())?;
    updates::transfer(&mut executable, &mut io::sink(), &package, cancel, |_| {})
        .map_err(|_| invalid())?;
    let mut value = String::new();
    let version = File::open(version_path(directory, &package.hash)).ok()
        .and_then(|file| file.take(64).read_to_string(&mut value).ok())
        .and_then(|_| component_version(&value))
        .or_else(|| legacy_version(&package.hash));
    Ok((path, version))
}

fn download(
    directory: &Path,
    cancel: &AtomicBool,
    bundled_version: Option<ComponentVersion>,
) -> Result<Option<Prepared>, String> {
    let agent = updates::http_agent_builder()?.redirects(0).build();
    let response = request_component(&agent, &manifest_url(), Resource::Manifest, cancel)?;
    let (version, package) = read_manifest(response.into_reader())?;
    if cancel.load(Ordering::Relaxed) {
        return Err("已取消下载".into());
    }
    if bundled_version.is_some_and(|bundled| version <= bundled) {
        return Ok(None);
    }
    if let Ok((path, _)) = cached(directory, cancel) {
        if path == binary_path(directory, &package) {
            let mut prepared = Prepared::existing(path, Some(version));
            prepared.save_version_for = Some(package.hash);
            return Ok(Some(prepared));
        }
    }
    let asset_url = Url::parse(&package.url).map_err(|_| "电量组件下载地址无效")?;
    let response = request_component(&agent, &asset_url, Resource::Asset, cancel)?;
    prepare(directory, package, Some(version), cancel, response.into_reader()).map(Some)
}

fn bundled_asset() -> Option<&'static [u8]> {
    #[cfg(daozai_bundled_halo)]
    return Some(include_bytes!(concat!(env!("OUT_DIR"), "/daozai-halo.exe")));
    #[cfg(not(daozai_bundled_halo))]
    None
}

fn prepare_component(
    directory: &Path,
    cancel: &AtomicBool,
    allow_download: bool,
    refresh: bool,
) -> Result<Prepared, String> {
    if let Some((path, version)) = test_component(cancel)? {
        return Ok(Prepared::existing(path, version));
    }
    let bundled = bundled_asset().zip(component_version(BUNDLED_VERSION));
    if refresh {
        if let Some(online) = download(directory, cancel, bundled.map(|(_, version)| version))? {
            return Ok(online);
        }
    }
    prepare_local_component(directory, cancel, bundled).or_else(|error| {
        if bundled.is_none() && allow_download && !cancel.load(Ordering::Relaxed) {
            download(directory, cancel, None)?.ok_or(error)
        } else {
            Err(error)
        }
    })
}

fn prepare_local_component(
    directory: &Path,
    cancel: &AtomicBool,
    bundled: Option<(&[u8], ComponentVersion)>,
) -> Result<Prepared, String> {
    let installed = cached(directory, cancel).map(|(path, version)| Prepared::existing(path, version));
    let Some((bytes, version)) = bundled else { return installed; };
    // 保留经过校验的较新版本，也保留版本未知的旧安装。
    if installed.as_ref().is_ok_and(|cached| cached.version.is_none_or(|cached| cached >= version)) {
        return installed;
    }
    let package = Package {
        url: String::new(),
        size: bytes.len() as u64,
        hash: ring::digest::digest(&ring::digest::SHA256, bytes)
            .as_ref().iter().map(|byte| format!("{byte:02x}")).collect(),
    };
    prepare(directory, package, Some(version), cancel, bytes)
        .or_else(|error| installed.map_err(|_| error))
}

fn test_component(cancel: &AtomicBool) -> Result<Option<(PathBuf, Option<ComponentVersion>)>, String> {
    if option_env!("DAOZAI_TEST_BUILD").is_none() {
        return Ok(None);
    }
    let Some((package, path, mut file)) = preview_asset()? else {
        return Ok(None);
    };
    // 测试版直接使用独立的验收组件，正式组件缓存继续供正式版使用。
    updates::transfer(&mut file, &mut io::sink(), &package, cancel, |_| {})
        .map_err(|_| "本地验收组件校验失败".to_owned())?;
    Ok(Some((path, legacy_version(&package.hash))))
}

fn preview_asset() -> Result<Option<(Package, PathBuf, File)>, String> {
    // 本地验收源由测试版程序旁的文件指定，与插件导入的目录无关。
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Feed {
        artifact: PathBuf,
        package: Receipt,
    }
    let path = std::env::current_exe()
        .map_err(|_| "无法找到测试版程序")?
        .with_file_name(TEST_FEED);
    let feed = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("无法读取本地验收源".into()),
    };
    let feed: Feed = serde_json::from_reader(feed.take(4096)).map_err(|_| "本地验收源格式无效")?;
    if !feed.artifact.is_absolute()
        || feed.artifact.file_name().and_then(|name| name.to_str()) != Some("daozai-halo.exe")
    {
        return Err("本地验收组件路径无效".into());
    }
    let package = feed
        .package
        .package(String::new())
        .ok_or("本地验收组件校验信息无效")?;
    let file = File::open(&feed.artifact).map_err(|_| "无法读取本地验收组件")?;
    Ok(Some((package, feed.artifact, file)))
}

struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct Prepared {
    path: PathBuf,
    installation: Option<(Temporary, Receipt)>,
    version: Option<ComponentVersion>,
    save_version_for: Option<String>,
}

impl Prepared {
    fn existing(path: PathBuf, version: Option<ComponentVersion>) -> Self {
        Self { path, installation: None, version, save_version_for: None }
    }

    fn install(self, directory: &Path) -> Result<(PathBuf, Option<ComponentVersion>), String> {
        if let Some((staged, receipt)) = self.installation {
            crate::model::replace_file(&staged.0, &self.path).map_err(|_| "无法安装电量组件")?;
            let metadata = serde_json::to_vec(&receipt).map_err(|_| "无法保存电量组件版本")?;
            crate::model::atomic_write(&directory.join(RECEIPT), &metadata)
                .map_err(|_| "无法保存电量组件版本")?;
        }
        if let (Some(hash), Some([major, minor, patch])) = (self.save_version_for, self.version) {
            let value = format!("{major}.{minor}.{patch}");
            // Display metadata must not prevent a verified component from running.
            let _ = crate::model::atomic_write(&version_path(directory, &hash), value.as_bytes());
        }
        Ok((self.path, self.version))
    }
}

fn prepare(
    directory: &Path,
    package: Package,
    version: Option<ComponentVersion>,
    cancel: &AtomicBool,
    mut input: impl Read,
) -> Result<Prepared, String> {
    let path = binary_path(directory, &package);
    // 组件可能正在运行。相同版本经过校验后直接复用安全缓存。
    if let Ok((known, saved)) = cached(directory, cancel) {
        if known == path {
            let mut prepared = Prepared::existing(path, version.or(saved));
            prepared.save_version_for = Some(package.hash);
            return Ok(prepared);
        }
    }
    fs::create_dir_all(directory).map_err(|_| "无法创建电量组件目录")?;
    let temporary = Temporary(directory.join(format!(
        ".download-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
    )));
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary.0)
        .map_err(|_| "无法写入电量组件目录")?;
    updates::transfer(&mut input, &mut output, &package, cancel, |_| {})
        .map_err(|_| "电量组件下载不完整或校验失败")?;
    output.sync_all().map_err(|_| "无法保存电量组件")?;
    Ok(Prepared {
        path,
        version,
        save_version_for: Some(package.hash.clone()),
        installation: Some((
            temporary,
            Receipt {
                size: package.size,
                hash: package.hash,
            },
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn upgrades_an_older_wireless_cache_from_the_bundle_without_network() {
        let directory = std::env::temp_dir().join(format!(
            "daozai-bundled-halo-{}-{}", std::process::id(), NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
        ));
        let cancel = AtomicBool::new(false);
        let install = |bytes: &[u8], version| prepare_local_component(&directory, &cancel, Some((bytes, version)))
            .unwrap().install(&directory).unwrap();
        let (old, _) = install(b"old", [1, 19, 10]);
        let (new, version) = install(b"new", [1, 19, 14]);
        assert_ne!(old, new);
        assert_eq!(version, Some([1, 19, 14]));
        assert_eq!(fs::read(&new).unwrap(), b"new");
        let (path, version) = install(b"older bundle", [1, 19, 12]);
        assert_eq!((path, version), (new, Some([1, 19, 14])));
    }

    #[test]
    fn airpods_enhancement_requires_both_plugin_and_enhancement_switches() {
        use super::super::compat::{Package, Store};
        let directory=std::env::temp_dir().join(format!(
            "daozai-airpods-enhancement-{}-{}",std::process::id(),NEXT_TEMP.fetch_add(1,Ordering::Relaxed),
        ));
        let component=Component::load(directory.clone());
        let store=Store::default().with_component(component.clone());
        assert!(!store.airpods_enabled());
        let (finished,ready)=std::sync::mpsc::channel();
        component.set_enabled(true,false,move||{let _=finished.send(());}).unwrap();
        ready.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
        assert!(!store.airpods_enabled());
        let pack=||Package::parse(br#"{"id":"daozai.wireless-receivers","api_version":1,"version":"1.0.3","receivers":[]}"#).unwrap();
        store.set(Some(pack()));
        assert!(store.airpods_enabled());
        store.set(None);
        assert!(!store.airpods_enabled());
        store.set(Some(pack()));
        component.set_enabled(false,false,||{}).unwrap();
        assert!(!store.airpods_enabled());
        remove_test_installation(&component);
    }

    #[test]
    fn optional_battery_validates_bounded_gitee_manifest() {
        let value = json!({
            "version": "1.19.1", "size": 30, "sha256": "A".repeat(64)
        });
        let parse = |value: &serde_json::Value| read_manifest(value.to_string().as_bytes());
        let (version, package) = parse(&value).unwrap();
        assert_eq!(version, [1, 19, 1]);
        assert_eq!(package.size, 30);
        assert_eq!(package.hash, "a".repeat(64));
        assert_eq!(
            package.url,
            "https://gitee.com/xiaotangtoken/xiaotang-daozai-plugins/releases/download/wireless-battery-v1.19.1/daozai-halo.exe"
        );
        for (field, invalid) in [
            ("version", json!("v1.19.1")),
            ("version", json!("1.19")),
            ("version", json!("1.19.1.0")),
            ("version", json!("1.19.01")),
            ("version", json!("1.19.1/other")),
            ("version", json!("1.19.4294967296")),
            ("sha256", json!("sha256:short")),
            ("sha256", json!("z".repeat(64))),
            ("size", json!(0)),
            ("size", json!(MAX_SIZE + 1)),
            ("url", json!("https://example.com/daozai-halo.exe")),
        ] {
            let mut changed = value.clone();
            changed[field] = invalid;
            assert!(parse(&changed).is_err(), "错误字段 {field}");
        }
        assert!(read_manifest(&b""[..]).is_err());
        assert!(read_manifest(&b"<html>Not Found</html>"[..]).is_err());
        let mut oversized = value.to_string().into_bytes();
        oversized.resize(MANIFEST_LIMIT as usize + 1, b' ');
        assert!(read_manifest(&oversized[..]).is_err());
    }

    #[test]
    fn optional_battery_only_accepts_expected_gitee_redirect_paths() {
        let feed = manifest_url();
        let signed = format!(
            "https://raw.giteeusercontent.com{}?signature=test",
            feed.path()
        );
        let raw = |from, target: &str| redirect_target(Resource::Manifest, &feed, from, target);
        let signed_url = raw(&feed, &signed).unwrap();
        assert_eq!(signed_url.as_str(), signed);
        assert!(raw(&signed_url, &signed).is_none());
        for unexpected in [
            signed.replace("https://", "http://"),
            signed.replace(".com/", ".com:444/"),
            signed.replace(".com/", ".com.example/"),
            signed.replace("://", "://user@"),
            signed.replace("/master/", "/other/"),
            signed.replace("signature=test", "signature="),
            format!("{signed}#fragment"),
        ] {
            assert!(raw(&feed, &unexpected).is_none(), "{unexpected}");
        }

        let release = Url::parse(&format!("https://gitee.com{REPOSITORY_PATH}/releases/download/wireless-battery-v1.19.1/daozai-halo.exe")).unwrap();
        let attach_path = format!("{REPOSITORY_PATH}/attach_files/123/download/daozai-halo.exe");
        let object = "https://foruda.gitee.com/attach_file/456/daozai-halo.exe?attname=daozai-halo.exe&token=test&ts=1";
        let next = |from, target: &str| redirect_target(Resource::Asset, &release, from, target);
        let attach = next(&release, &attach_path).unwrap();
        let final_url = next(&attach, object).unwrap();
        assert_eq!(final_url.as_str(), object);
        assert!(next(&release, object).is_none());
        assert!(next(&final_url, &attach_path).is_none());
        for unexpected in [
            attach_path.replace(REPOSITORY_PATH, "/another/repo"),
            attach_path.replace("/123/", "/abc/"),
            attach_path.replace("/123/", "/"),
            attach_path.replace("daozai-halo.exe", "other.exe"),
            format!("https://untrusted.example{attach_path}"),
        ] {
            assert!(next(&release, &unexpected).is_none(), "{unexpected}");
        }
        for unexpected in [
            object.replace("/456/", "/456/extra/"),
            object.replace("foruda.gitee.com", "gitee.com"),
            object.replace(".com/", ".com:444/"),
            object.replace("daozai-halo.exe?", "another.exe?"),
        ] {
            assert!(next(&attach, &unexpected).is_none(), "{unexpected}");
        }
    }

    #[test]
    fn optional_battery_requests_each_hop_without_account_credentials() {
        let release = Url::parse(&format!("https://gitee.com{REPOSITORY_PATH}/releases/download/wireless-battery-v1.19.1/daozai-halo.exe")).unwrap();
        let attachment = format!("{REPOSITORY_PATH}/attach_files/123/download/daozai-halo.exe");
        let object = "https://foruda.gitee.com/attach_file/456/daozai-halo.exe?token=fixture";
        let steps = [
            (release.to_string(), Some(attachment.clone())),
            (
                format!("https://gitee.com{attachment}"),
                Some(object.into()),
            ),
            (object.into(), None),
        ];
        let calls = Arc::new(AtomicU64::new(0));
        let seen = calls.clone();
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .middleware(move |request: ureq::Request, _: ureq::MiddlewareNext| {
                let (expected, location) = &steps[seen.fetch_add(1, Ordering::Relaxed) as usize];
                assert_eq!(request.url(), expected);
                assert!(request.header("Authorization").is_none());
                assert!(request.header("Cookie").is_none());
                match location {
                    Some(location) => {
                        format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\n\r\n").parse()
                    }
                    None => ureq::Response::new(200, "OK", "fixture"),
                }
            })
            .build();
        let cancel = AtomicBool::new(false);
        let response = request_component(&agent, &release, Resource::Asset, &cancel).unwrap();
        assert_eq!(response.into_string().unwrap(), "fixture");
        assert_eq!(calls.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn optional_battery_reports_missing_or_invalid_gitee_responses() {
        let feed = manifest_url();
        for (status, headers, hint) in [
            (404, "", "暂未发布"),
            (500, "", "无法获取"),
            (204, "", "无法获取"),
            (302, "", "跳转"),
            (
                302,
                "Location: https://untrusted.example/private\r\n",
                "跳转",
            ),
        ] {
            let expected = feed.to_string();
            let agent = ureq::AgentBuilder::new()
                .redirects(0)
                .middleware(move |request: ureq::Request, _: ureq::MiddlewareNext| {
                    assert_eq!(request.url(), expected.as_str());
                    assert_eq!(request.header("Cache-Control"), Some("no-cache"));
                    format!("HTTP/1.1 {status} Fixture\r\n{headers}\r\n").parse()
                })
                .build();
            let error =
                request_component(&agent, &feed, Resource::Manifest, &AtomicBool::new(false))
                    .unwrap_err();
            assert!(error.contains(hint), "{error}");
            assert!(!error.contains("untrusted.example"));
        }
    }

    #[test]
    fn optional_battery_default_creates_nothing_and_rejects_tampered_component() {
        let directory = std::env::temp_dir().join(format!(
            "daozai-optional-battery-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
        ));
        let component = Component::load(directory.clone());
        assert!(!component.status().enabled);
        assert!(component.executable().is_none());
        assert!(!directory.exists());
        let bytes = b"component fixture";
        let package = || Package {
            url: String::new(),
            size: bytes.len() as u64,
            hash: ring::digest::digest(&ring::digest::SHA256, bytes)
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        };
        let cancel = AtomicBool::new(false);
        assert!(prepare(&directory, package(), Some([2, 0, 1]), &cancel, &b"corrupted fixture"[..]).is_err());
        assert!(!directory.join(RECEIPT).exists());
        let (installed, version) = prepare(&directory, package(), Some([2, 0, 1]), &cancel, &bytes[..])
            .unwrap()
            .install(&directory)
            .unwrap();
        assert_eq!(version, Some([2, 0, 1]));
        assert_eq!(cached(&directory, &cancel).unwrap(), (installed.clone(), version));
        let metadata = version_path(&directory, &package().hash);
        fs::remove_file(&metadata).unwrap();
        assert_eq!(cached(&directory, &cancel).unwrap().1, None);
        // A check of the same validated bytes must restore missing display
        // metadata without rewriting the old-format receipt or executable.
        let restored = prepare(&directory, package(), version, &cancel, &b""[..]).unwrap();
        assert!(restored.installation.is_none());
        restored.install(&directory).unwrap();
        assert_eq!(cached(&directory, &cancel).unwrap().1, version);
        if component.cache_directory() == directory {
            let reloaded = Component::load(directory.clone());
            let started = std::time::Instant::now();
            while reloaded.status().busy && started.elapsed() < std::time::Duration::from_secs(2) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(reloaded.status().verified_install, Some(version));
            assert!(reloaded.executable().is_none());
        }
        fs::write(&installed, b"corrupted fixture").unwrap();
        assert!(cached(&directory, &cancel).is_err());
        assert!(component.executable().is_none());
        fs::remove_file(installed).unwrap();
        fs::remove_file(metadata).unwrap();
        fs::remove_file(directory.join(RECEIPT)).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    #[ignore = "需要在测试二进制旁配置本地验收组件"]
    fn optional_battery_preview_runs_only_after_opt_in() {
        assert!(option_env!("DAOZAI_TEST_BUILD").is_some());
        assert!(preview_asset().unwrap().is_some());
        verify_installation(std::time::Duration::from_secs(25));
    }

    #[test]
    #[ignore = "需要连接已公开发布电量组件的 Gitee 仓库"]
    fn optional_battery_gitee_installs_and_runs_only_after_opt_in() {
        assert!(
            option_env!("DAOZAI_TEST_BUILD").is_none(),
            "请使用正式构建参数"
        );
        verify_installation(std::time::Duration::from_secs(90));
    }

    #[cfg(daozai_bundled_halo)]
    #[test]
    fn optional_battery_bundled_installs_and_runs_only_after_opt_in() {
        verify_installation(std::time::Duration::from_secs(25));
    }

    fn install_for_test(download_timeout: std::time::Duration) -> (Component, PathBuf) {
        use std::sync::mpsc;
        let directory = std::env::temp_dir().join(format!(
            "daozai-battery-install-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
        ));
        let component = Component::load(directory.clone());
        assert!(!directory.exists());
        let (finished, ready) = mpsc::channel();
        component
            .set_enabled(true, true, move || {
                let _ = finished.send(());
            })
            .unwrap();
        ready.recv_timeout(download_timeout).unwrap();
        let path = component
            .executable()
            .unwrap_or_else(|| panic!("{:?}", component.status().error));
        let cancel = AtomicBool::new(false);
        if let Some((preview, _)) = test_component(&cancel).unwrap() {
            assert_eq!(path, preview);
            assert!(!directory.join(RECEIPT).exists());
        } else {
            assert_eq!(cached(&component.cache_directory(), &cancel).unwrap().0, path);
            if let Some(bytes) = bundled_asset() {
                assert_eq!(fs::read(&path).unwrap(), bytes);
                assert!(!directory.join(RECEIPT).exists());
            }
        }
        (component, path)
    }

    #[test]
    #[ignore = "需要正式电量组件下载源或本地验收源"]
    fn optional_battery_manual_check_reports_latest() {
        use std::{sync::mpsc, time::Duration};
        let download_timeout = Duration::from_secs(90);
        let (component, path) = install_for_test(download_timeout);
        assert_eq!(component.status().update_message, None);
        let (finished, ready) = mpsc::channel();
        component.check_update(move || {
            let _ = finished.send(());
        });
        ready.recv_timeout(download_timeout).unwrap();
        let status = component.status();
        assert!(status.error.is_none(), "{:?}", status.error);
        assert_eq!(status.update_message, Some("已是最新版"));
        assert_eq!(component.executable().as_ref(), Some(&path));
        component.set_enabled(false, false, || {}).unwrap();
        assert_eq!(component.status().update_message, None);
        remove_test_installation(&component);
    }

    fn verify_installation(download_timeout: std::time::Duration) {
        use super::super::halo_worker::{Receiver, Worker};
        use std::time::{Duration, Instant};
        let (component, path) = install_for_test(download_timeout);
        let worker = Worker::spawn(path.clone()).unwrap();
        worker.set_targets(
            1,
            vec![Receiver {
                vid: 1,
                pid: 2,
                usb_instance: r"USB\VID_0001&PID_0002\DAOZAI-COMPONENT-PREVIEW".into(),
            }],
        );
        let deadline = Instant::now() + Duration::from_secs(25);
        let snapshot = loop {
            if let Some(snapshot) = worker.snapshot(Instant::now()) {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "组件没有返回验收快照");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(snapshot.generation, 1);
        assert!(snapshot.devices.is_empty());
        component.set_enabled(false, false, || {}).unwrap();
        worker.shutdown().unwrap().join().unwrap();
        assert!(component.executable().is_none());
        assert!(
            !Component::load(component.directory.clone())
                .status()
                .enabled
        );
        remove_test_installation(&component);
    }

    fn remove_test_installation(component: &Component) {
        use std::time::Duration;
        let cache = component.cache_directory();
        if let Ok((path, _)) = cached(&cache, &AtomicBool::new(false)) {
            let hash = path.file_stem().unwrap().to_str().unwrap()
                .strip_prefix("daozai-halo-").unwrap();
            let metadata = version_path(&cache, hash);
            // 测试退出后 Windows 任务对象负责释放子进程的文件句柄。
            for _ in 0..20 {
                if fs::remove_file(&path).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(!path.exists());
            fs::remove_file(cache.join(RECEIPT)).unwrap();
            if metadata.is_file() {
                fs::remove_file(metadata).unwrap();
            }
            if cache != component.directory {
                fs::remove_dir(&cache).unwrap();
            }
        }
        fs::remove_file(component.directory.join(CHOICE)).unwrap();
        fs::remove_dir(&component.directory).unwrap();
    }
}
