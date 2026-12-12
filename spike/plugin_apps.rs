//! 保存用户选定的本机应用映射。脚本只能使用宿主签发的 ID。

use super::*;
#[cfg(windows)]
use eframe::egui;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Grant {
    pub(super) target: PathBuf,
    pub(super) name: String,
}

#[cfg(windows)]
impl Grant {
    fn from_path(path: &Path) -> Result<Self> {
        let selected = source_read::open_local_file(path, &AtomicBool::new(false))?;
        let target = if extension(path, "lnk") { shortcut_target(path)? } else { path.to_path_buf() };
        if !extension(&target, "exe") {
            return Err(fail("请选择本机 EXE 或指向本机 EXE 的无参数快捷方式"));
        }
        let _approved = source_read::open_local_file(&target, &AtomicBool::new(false))?;
        drop(selected);
        let name = path.file_stem().and_then(|name| name.to_str()).unwrap_or("应用")
            .chars().take(80).collect();
        Ok(Self { target, name })
    }

    pub(super) fn texture(&self, ctx: &egui::Context, key: &str) -> Option<(egui::TextureId, egui::Vec2)> {
        let cache = egui::Id::new(("approved-app-icon", key));
        if let Some(texture) = ctx.data(|data| data.get_temp::<Option<egui::TextureHandle>>(cache)) {
            return texture.map(|texture| (texture.id(), texture.size_vec2()));
        }
        let texture = source_read::open_local_file(&self.target, &AtomicBool::new(false)).ok()
            .and_then(|_approved| crate::icons::shell_icon(&self.target))
            .map(|image| ctx.load_texture(key, image, egui::TextureOptions::LINEAR));
        ctx.data_mut(|data| data.insert_temp(cache, texture.clone()));
        texture.map(|texture| (texture.id(), texture.size_vec2()))
    }
}

#[cfg(windows)]
fn extension(path: &Path, expected: &str) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
}

#[cfg(windows)]
fn shortcut_target(path: &Path) -> Result<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        core::{Interface, PCWSTR},
        Win32::{
            System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ},
            UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH},
        },
    };
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut target = vec![0; 32768];
    let mut arguments = [0; 2];
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?.Load(PCWSTR(path.as_ptr()), STGM_READ)?;
        link.GetArguments(&mut arguments)?;
        if arguments[0] != 0 {
            return Err(fail("请选择无启动参数的本机应用快捷方式"));
        }
        link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
    }
    let end = target.iter().position(|&code| code == 0).filter(|&end| end > 0)
        .ok_or_else(|| fail("快捷方式没有可用的本机目标"))?;
    Ok(String::from_utf16(&target[..end])?.into())
}

#[cfg(windows)]
impl LocalPlugins {
    pub(super) fn set_launch_app(&mut self, plugin: &str, picked: Option<&Path>, remove: Option<&str>) -> Result<()> {
        let mut record = self.installed(plugin)?;
        if !record.package.as_ref().unwrap().manifest.has_capability("apps.launch") {
            return Err(fail("此插件未声明本机应用启动权限"));
        }
        if let Some(path) = picked {
            use ring::rand::{SecureRandom, SystemRandom};
            use std::fmt::Write;
            if record.launch_apps.len() >= 8 {
                return Err(fail("同一插件最多可授权 8 个本机应用"));
            }
            let grant = Grant::from_path(path)?;
            if record.launch_apps.values().any(|app| app.target == grant.target) {
                return Err(fail("已授权同一个本机应用"));
            }
            let mut bytes = [0; 16];
            SystemRandom::new().fill(&mut bytes).map_err(|_| fail("无法生成应用授权 ID"))?;
            let mut key = String::with_capacity(32);
            for byte in bytes { write!(key, "{byte:02x}")?; }
            record.launch_apps.insert(key, grant);
        } else if let Some(key) = remove {
            record.launch_apps.remove(key);
        }
        self.put(plugin, record)?;
        self.forget_view(plugin);
        Ok(())
    }

    pub(super) fn launch_granted_app(&self, plugin: &str, key: &str) -> Result<()> {
        let record = self.records.get(plugin).filter(|record| record.enabled && !record.market_revoked)
            .ok_or_else(|| fail("插件当前已停用"))?;
        if !record.package.as_ref().is_some_and(|package| package.manifest.has_capability("apps.launch")) {
            return Err(fail("插件当前未声明应用启动权限"));
        }
        let grant = record.launch_apps.get(key).filter(|grant| extension(&grant.target, "exe"))
            .ok_or_else(|| fail("本机应用授权已失效"))?;
        let _approved = source_read::open_local_file(&grant.target, &AtomicBool::new(false))?;
        let mut command = std::process::Command::new(&grant.target);
        command.current_dir(grant.target.parent().ok_or_else(|| fail("本机应用目录无效"))?);
        let null = std::process::Stdio::null;
        command.stdin(null()).stdout(null()).stderr(null()).spawn()?;
        Ok(())
    }
}
