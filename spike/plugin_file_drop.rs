//! 宿主在用户主动拖放后处理文件，并在用户确认后保存结果。
use super::{devtools, fail, market, source_read, LocalPlugins, Package, Result, Values};
use crate::{
    paint::{Card, H},
    theme::{self, W},
};
use eframe::egui::{self, Color32};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
};

#[path = "plugin_image_drop.rs"]
mod images;

const FILES_MAX: usize = 8;
const FILE_BYTES_MAX: usize = 128 * 1024;
const BATCH_BYTES_MAX: usize = 512 * 1024;
pub(crate) const BAR_HEIGHT: f32 = 29.0;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Spec {
    extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Mode::is_text")]
    mode: Mode,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Text,
    Image,
}

impl Mode {
    fn is_text(&self) -> bool {
        *self == Self::Text
    }
}

impl Spec {
    pub(super) fn validate(&self) -> Result<()> {
        if !(1..=16).contains(&self.extensions.len())
            || self.extensions.iter().enumerate().any(|(i, extension)| {
                !valid_extension(extension) || self.extensions[..i].contains(extension)
            })
        {
            return Err(fail(
                "fileDrop.extensions 须声明 1 至 16 个不同的小写字母或数字扩展名，每个最多 10 位",
            ));
        }
        if self.mode == Mode::Image
            && !self.extensions.iter().all(|extension| images::supports(extension))
        {
            return Err(fail("图片拖放仅支持 PNG、JPEG 和 WebP 扩展名"));
        }
        Ok(())
    }

    fn accepts(&self, extension: &str) -> bool {
        self.extensions
            .iter()
            .any(|value| value.eq_ignore_ascii_case(extension))
    }

    fn title(&self) -> String {
        format!(
            "拖入 {} 文件",
            self.extensions.join("、").to_ascii_uppercase()
        )
    }

    fn limits(&self) -> &'static str {
        match self.mode {
            Mode::Text => "每次最多 8 个 UTF-8 文件，每个 128 KiB，合计 512 KiB。",
            Mode::Image => images::LIMITS_TEXT,
        }
    }
}

fn valid_extension(extension: &str) -> bool {
    (1..=10).contains(&extension.len())
        && extension
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

impl Package {
    pub(super) fn check_file_drop_entry(&self) -> Result<()> {
        if self.manifest.file_drop.is_some()
            && devtools::run_script(
                self.source.as_bytes(),
                &self.manifest.entry,
                "{}".into(),
                "typeof fileDrop === 'function' ? 'ready' : ''",
                &mut Vec::new(),
            )? != "ready"
        {
            return Err(fail("声明 file.drop 的脚本须提供 fileDrop(input) 函数"));
        }
        Ok(())
    }
}

impl LocalPlugins {
    pub(crate) fn file_drop_spec(&self, id: &str) -> Option<&Spec> {
        let record = self.records.get(id)?;
        if !record.enabled || record.status_page_disabled || record.market_revoked {
            return None;
        }
        record.package.as_ref()?.manifest.file_drop.as_ref()
    }
}

#[derive(Clone)]
struct Target {
    id: String,
    version: String,
    entry: String,
    script: String,
    settings: Values,
    spec: Spec,
}

impl Target {
    fn current(&self, plugins: &LocalPlugins) -> bool {
        plugins.file_drop_spec(&self.id).is_some_and(|spec| {
            let record = &plugins.records[&self.id];
            let package = record.package.as_ref().unwrap();
            package.manifest.version == self.version
                && package.manifest.entry == self.entry
                && package.source == self.script
                && record.values == self.settings
                && *spec == self.spec
        })
    }
}

struct Worker<T> {
    result: mpsc::Receiver<T>,
    cancelled: Arc<AtomicBool>,
}

impl<T: Send + 'static> Worker<T> {
    fn start(
        ctx: &egui::Context,
        task: impl FnOnce(&AtomicBool) -> T + Send + 'static,
    ) -> io::Result<Self> {
        let ctx = ctx.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let thread_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        std::thread::Builder::new()
            .name("daozai-plugin-file-drop".into())
            .spawn(move || {
                let _ = sender.send(task(&thread_cancelled));
                ctx.request_repaint();
            })?;
        Ok(Self { result, cancelled })
    }

    fn poll(&self) -> Option<std::result::Result<T, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(Ok(result)),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("文件任务中断，请重试".into())),
        }
    }
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[derive(Clone)]
struct PendingFile {
    source: PathBuf,
    extension: String,
    bytes: Arc<[u8]>,
}

#[derive(Clone)]
struct Batch {
    pending: Vec<PendingFile>,
    saved: usize,
    attempted: bool,
}

impl Batch {
    fn save(mut self, cancelled: &AtomicBool) -> Self {
        self.attempted = true;
        self.pending.retain(|file| {
            if source_read::check_cancelled(cancelled).is_ok() && file.save().is_ok() {
                self.saved += 1;
                return false;
            }
            true
        });
        self
    }
}

enum Operation {
    Processing(Worker<std::result::Result<Vec<PendingFile>, String>>),
    Result(Batch),
    Saving(Worker<Batch>),
    Error(String),
}

#[derive(Default)]
pub(crate) struct State(Option<(Target, Operation)>);

impl State {
    pub(crate) fn poll(&mut self, plugins: &LocalPlugins) {
        let Some((target, operation)) = &mut self.0 else {
            return;
        };
        if !target.current(plugins) {
            self.0 = None;
            return;
        }
        let next = match operation {
            Operation::Processing(worker) => worker.poll().map(|result| {
                result.and_then(|result| result).map(|pending| Batch {
                    pending,
                    saved: 0,
                    attempted: false,
                })
            }),
            Operation::Saving(worker) => worker.poll(),
            _ => None,
        };
        if let Some(next) = next {
            *operation = next.map_or_else(Operation::Error, Operation::Result);
        }
    }

    pub(crate) fn start(
        &mut self,
        plugins: &LocalPlugins,
        id: &str,
        paths: Vec<PathBuf>,
        ctx: &egui::Context,
    ) -> std::result::Result<(), String> {
        let spec = plugins.file_drop_spec(id).ok_or("当前页面无法接收文件")?;
        if let Some((target, operation)) = &self.0 {
            if target.current(plugins)
                && match operation {
                    Operation::Processing(_) | Operation::Saving(_) => true,
                    Operation::Result(batch) => !batch.pending.is_empty(),
                    _ => false,
                }
            {
                return Err("请先完成或取消上一批文件".into());
            }
        }
        let record = &plugins.records[id];
        let package = record.package.as_ref().unwrap();
        let target = Target {
            id: id.to_owned(),
            version: package.manifest.version.clone(),
            entry: package.manifest.entry.clone(),
            script: package.source.clone(),
            settings: record.values.clone(),
            spec: spec.clone(),
        };
        let call = target.clone();
        let operation = Worker::start(ctx, move |cancelled| call.process(paths, cancelled))
            .map_or_else(
                |_| Operation::Error("无法启动文件处理，请重试".into()),
                Operation::Processing,
            );
        self.0 = Some((target, operation));
        Ok(())
    }

    pub(crate) fn draw(
        &mut self,
        c: &Card<'_>,
        plugins: &LocalPlugins,
        id: &str,
        y: f32,
        hovering: bool,
    ) {
        let Some(spec) = plugins.file_drop_spec(id) else {
            return;
        };
        let active = self
            .0
            .as_mut()
            .filter(|(target, _)| target.id == id && target.current(plugins));
        let (label, save, discard) = match active.as_deref().map(|(_, operation)| operation) {
            Some(Operation::Processing(_)) => ("正在处理文件…".into(), false, true),
            Some(Operation::Saving(_)) => ("正在保存结果…".into(), false, false),
            Some(Operation::Result(batch)) if batch.pending.is_empty() => (
                if batch.saved > 0 {
                    format!("已在原文件旁保存 {} 个结果", batch.saved)
                } else {
                    "处理完成，没有生成文件".into()
                },
                false,
                false,
            ),
            Some(Operation::Result(batch)) => (
                if batch.attempted {
                    format!(
                        "已保存 {} 个，{} 个待重试",
                        batch.saved,
                        batch.pending.len()
                    )
                } else {
                    format!("已生成 {} 个结果", batch.pending.len())
                },
                true,
                true,
            ),
            Some(Operation::Error(error)) => (error.clone(), false, true),
            None => (spec.title(), false, false),
        };
        let Some(c) = c.edge_control(43.0, y, 333.0, 22.0) else {
            return;
        };
        let background = if hovering {
            Color32::from_rgb(60, 51, 94)
        } else {
            theme::CARD
        };
        c.fill(43.0, y, 333.0, 22.0, 5.0, background);
        if hovering {
            c.stroke(43.0, y, 333.0, 22.0, 5.0, 1.0, theme::BLUE);
        }
        let label_width = if save {
            203.0
        } else if discard {
            270.0
        } else {
            314.0
        };
        let visible = c.fit(&label, 10.5, W::Regular, label_width);
        c.centered_text(
            52.0,
            y + 11.0,
            &visible,
            10.5,
            W::Regular,
            theme::WHITE,
            H::Left,
        );
        if !save && !discard {
            c.hit(43.0, y, 333.0, 22.0, ("plugin-file-drop", id))
                .on_hover_text(format!(
                    "{}。{}",
                    spec.title(),
                    spec.limits()
                ));
        }
        if discard && button(&c, 333.0, y, 37.0, "取消", ("plugin-drop-discard", id)).clicked() {
            self.0 = None;
            return;
        }
        if save
            && button(&c, 261.0, y, 69.0, "保存结果", ("plugin-drop-save", id))
                .on_hover_text("保存到原文件旁，保留原件")
                .clicked()
        {
            if let Some((_, operation @ Operation::Result(_))) = active {
                let Operation::Result(batch) = operation else {
                    return;
                };
                let batch = batch.clone();
                if let Ok(worker) =
                    Worker::start(c.ui.ctx(), move |cancelled| batch.save(cancelled))
                {
                    *operation = Operation::Saving(worker);
                }
            }
        }
    }
}

fn button(
    c: &Card<'_>,
    x: f32,
    y: f32,
    width: f32,
    label: &str,
    id: (&str, &str),
) -> egui::Response {
    let response = c
        .hit(x, y, width, 22.0, id)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.hovered() {
        c.fill(x, y + 2.0, width, 18.0, 4.0, Color32::from_white_alpha(25));
    }
    c.centered_text(
        x + width / 2.0,
        y + 11.0,
        label,
        10.5,
        W::Semibold,
        theme::BLUE,
        H::Center,
    );
    response
}

#[derive(Serialize)]
struct InputFile {
    name: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileResult {
    source: usize,
    text: String,
    extension: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileResults {
    files: Vec<FileResult>,
}

impl Target {
    fn process(
        self,
        paths: Vec<PathBuf>,
        cancelled: &AtomicBool,
    ) -> std::result::Result<Vec<PendingFile>, String> {
        if !(1..=FILES_MAX).contains(&paths.len()) {
            return Err("请一次拖入 1 至 8 个本地文件".into());
        }
        for path in &paths {
            path.file_name().and_then(|name| name.to_str())
                .ok_or("请拖入普通的本地文件")?;
            if !path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| self.spec.accepts(extension))
            {
                return Err(format!(
                    "该插件只接收 {} 文件",
                    self.spec.extensions.join("、").to_ascii_uppercase()
                ));
            }
        }
        match self.spec.mode {
            Mode::Text => self.process_text(&paths, cancelled),
            Mode::Image => images::process(&self, &paths, cancelled),
        }
    }

    fn process_text(
        &self,
        paths: &[PathBuf],
        cancelled: &AtomicBool,
    ) -> std::result::Result<Vec<PendingFile>, String> {
        let mut bytes = 0;
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            let name = path.file_name().and_then(|name| name.to_str()).unwrap();
            let text = source_read::grant_file(path)?
                .read(cancelled)
                .map_err(|_| {
                    format!("无法读入 {name}：请检查文件类型、编码和大小（每个最多 128 KiB）")
                })?;
            bytes += text.len();
            if bytes > BATCH_BYTES_MAX {
                return Err("本次文件合计超过 512 KiB".into());
            }
            files.push(InputFile {
                name: name.into(),
                text,
            });
        }
        let raw = self.run(&files, cancelled)?;
        parse_results(&raw, paths)
    }

    fn run(
        &self,
        files: impl Serialize,
        cancelled: &AtomicBool,
    ) -> std::result::Result<String, String> {
        source_read::check_cancelled(cancelled).map_err(|_| "文件处理已取消")?;
        devtools::run_script(
            self.script.as_bytes(),
            &self.entry,
            json!({ "files": files, "settings": self.settings }).to_string(),
            "JSON.stringify(fileDrop(__input))",
            &mut Vec::new(),
        )
        .map_err(|_| "插件处理文件失败，请查看插件说明".into())
    }
}

fn parse_results(raw: &str, paths: &[PathBuf]) -> std::result::Result<Vec<PendingFile>, String> {
    let invalid = || "插件返回的文件结果无效".to_owned();
    if raw.len() > BATCH_BYTES_MAX * 6 + 1024 {
        return Err(invalid());
    }
    let FileResults { files } = serde_json::from_str(raw).map_err(|_| invalid())?;
    if files.len() > paths.len() {
        return Err(invalid());
    }
    let mut used = [false; FILES_MAX];
    let mut bytes = 0;
    files
        .into_iter()
        .map(|file| {
            let path = paths.get(file.source).ok_or_else(invalid)?;
            let used = used.get_mut(file.source).ok_or_else(invalid)?;
            if std::mem::replace(used, true) || file.text.len() > FILE_BYTES_MAX {
                return Err(invalid());
            }
            bytes += file.text.len();
            if bytes > BATCH_BYTES_MAX {
                return Err(invalid());
            }
            let extension = match file.extension {
                Some(extension) if valid_extension(&extension) => extension,
                None => path
                    .extension()
                    .and_then(|value| value.to_str())
                    .ok_or_else(invalid)?
                    .to_owned(),
                _ => return Err(invalid()),
            };
            Ok(PendingFile {
                source: path.clone(),
                extension,
                bytes: file.text.into_bytes().into(),
            })
        })
        .collect()
}

impl PendingFile {
    fn save(&self) -> io::Result<()> {
        // 保存期间禁止重命名或替换已核验的父目录，避免写入另一处。
        let _parents = guard_parents(&self.source)?;
        let stem = self
            .source
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap();
        for sequence in 1..=999 {
            let suffix = if sequence == 1 {
                "".into()
            } else {
                format!("-{sequence}")
            };
            let path = self
                .source
                .with_file_name(format!("{stem}-岛仔{suffix}.{}", self.extension));
            if path.symlink_metadata().is_ok() {
                continue;
            }
            match market::write_new(&path, &self.bytes) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                result => return result,
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "结果文件名已用完",
        ))
    }
}

fn guard_parents(path: &Path) -> io::Result<Vec<File>> {
    use windows::{
        core::PCWSTR,
        Win32::Storage::FileSystem::{
            GetDriveTypeW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        },
    };
    source_read::grant_file(path).map_err(io::Error::other)?;
    let parts: Vec<_> = path.ancestors().collect();
    let root = parts.last().unwrap().to_string_lossy();
    let root: Vec<_> = root.encode_utf16().chain([0]).collect();
    let invalid = || io::Error::other("结果只能保存到原文件所在的本地目录");
    if !matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3 | 6) {
        return Err(invalid());
    }
    parts
        .iter()
        .rev()
        .skip(1)
        .take(parts.len() - 2)
        .map(|parent| {
            let directory = OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES.0)
                .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(parent)?;
            let metadata = directory.metadata()?;
            if !metadata.is_dir()
                || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            {
                return Err(invalid());
            }
            Ok(directory)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn file_drop_checks_extensions_and_output_slots() -> Result<()> {
        let spec = |extensions: &[&str]| Spec {
            extensions: extensions.iter().map(|value| (*value).into()).collect(),
            mode: Mode::Text,
        };
        assert!(spec(&["xml", "srt", "csv"]).validate().is_ok());
        for extensions in [
            &[][..],
            &[".xml"],
            &["XML"],
            &["xml", "xml"],
            &["../xml"],
            &["extensiontoo"],
        ] {
            assert!(spec(extensions).validate().is_err());
        }
        let paths = [
            PathBuf::from(r"D:\项目\录音.SRT"),
            PathBuf::from(r"D:\项目\表格.csv"),
        ];
        let files = parse_results(
            r#"{"files":[{"source":0,"text":"字幕"},{"source":1,"text":"表格","extension":"tsv"}]}"#,
            &paths,
        )?;
        assert_eq!(files[0].extension, "SRT");
        assert_eq!(files[1].extension, "tsv");
        for raw in [
            r#"{"files":[{"source":2,"text":"超出输入"}]}"#,
            r#"{"files":[{"source":0,"text":"一次"},{"source":0,"text":"重复"}]}"#,
            r#"{"files":[{"source":0,"text":"文件","extension":"../txt"}]}"#,
            r#"{"files":[{"source":0,"text":"文件","path":"D:\\其他\\a.txt"}]}"#,
        ] {
            assert!(parse_results(raw, &paths).is_err(), "{raw}");
        }
        assert!(parse_results(
            &json!({"files": [{"source": 0, "text": "x".repeat(FILE_BYTES_MAX + 1)}]}).to_string(),
            &paths
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn file_drop_passes_only_name_and_text_and_keeps_originals() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "daozai-drop-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&root)?;
        let path = root.join("字幕.srt");
        let existing = root.join("字幕-岛仔.srt");
        let result_path = root.join("字幕-岛仔-2.srt");
        fs::write(&path, "原字幕")?;
        fs::write(&existing, "已有结果")?;
        let cancelled = AtomicBool::new(false);
        let target = Target {
            id: "test.subtitle".into(), version: "1.0.0".into(), entry: "main.js".into(),
            script: r#"function fileDrop(input) {
                const item = input.files[0];
                if (Object.keys(item).sort().join(',') !== 'name,text' || item.name !== '字幕.srt') throw Error('invalid');
                return {files: [{source: 0, text: item.text + '已修复'}]};
            }"#.into(),
            settings: Values::new(), spec: Spec { extensions: vec!["srt".into()], mode: Mode::Text },
        };
        let pending = target.clone().process(vec![path.clone()], &cancelled)?;
        assert!(!result_path.exists());
        let unavailable = root.join("待恢复目录");
        let delayed = PendingFile {
            source: unavailable.join("第二份.srt"),
            extension: "srt".into(),
            bytes: "另一个结果".as_bytes().into(),
        };
        let mut pending = pending;
        pending.push(delayed);
        let batch = Batch {
            pending,
            saved: 0,
            attempted: false,
        }
        .save(&cancelled);
        assert_eq!(batch.saved, 1);
        assert_eq!(batch.pending.len(), 1);
        assert_eq!(fs::read_to_string(&path)?, "原字幕");
        assert_eq!(fs::read_to_string(&existing)?, "已有结果");
        assert_eq!(fs::read_to_string(&result_path)?, "原字幕已修复");
        fs::create_dir(&unavailable)?;
        let batch = batch.save(&cancelled);
        assert_eq!(batch.saved, 2);
        assert!(batch.pending.is_empty());
        assert!(!root.join("字幕-岛仔-3.srt").exists());
        assert_eq!(
            fs::read_to_string(unavailable.join("第二份-岛仔.srt"))?,
            "另一个结果"
        );
        fs::write(&path, [0xff])?;
        assert!(target
            .clone()
            .process(vec![path.clone()], &cancelled)
            .is_err());
        fs::write(&path, vec![b'x'; FILE_BYTES_MAX + 1])?;
        assert!(target
            .clone()
            .process(vec![path.clone()], &cancelled)
            .is_err());
        assert!(target
            .process(vec![path; FILES_MAX + 1], &cancelled)
            .is_err());
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn file_drop_converts_png_with_sample_and_saves_only_on_confirmation() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "daozai-image-drop-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&root)?;
        let source = root.join("照片.PNG");
        let saved = root.join("照片-岛仔.jpg");
        image::RgbaImage::from_fn(128, 96, |x, _| {
            if x < 64 {
                image::Rgba([12, 48, 200, 0])
            } else {
                image::Rgba([235, 60, 20, 255])
            }
        })
        .save_with_format(&source, image::ImageFormat::Png)?;
        let original = fs::read(&source)?;

        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("spike/examples/image-file-drop/plugin.json");
        let package = Package::read(&manifest)?;
        package.check_file_drop_entry()?;
        let settings = package.settings_values(&Values::from([("longest-edge".into(), "64".into())]));
        let target = Target {
            id: package.manifest.id.clone(),
            version: package.manifest.version.clone(),
            entry: package.manifest.entry.clone(),
            script: format!(r#"{}
                const sampleFileDrop = fileDrop;
                fileDrop = function(input) {{
                    const item = input.files[0];
                    if (Object.keys(item).sort().join(',') !== 'format,height,name,width' ||
                        item.name !== '照片.PNG' || item.width !== 128 || item.height !== 96 || item.format !== 'png') {{
                        throw Error('unexpected image metadata');
                    }}
                    return sampleFileDrop(input);
                }};"#,
                package.source,
            ),
            settings,
            spec: package.manifest.file_drop.clone().unwrap(),
        };
        let wrong_extension = serde_json::from_str::<Spec>(r#"{"mode":"image","extensions":["txt"]}"#)?;
        assert!(wrong_extension.validate().is_err());
        let cancelled = AtomicBool::new(false);
        let mut invalid = target.clone();
        invalid.script = r#"function fileDrop() {
            return {files: [{source: 0, format: 'png', quality: 82}]};
        }"#.into();
        assert!(invalid.process(vec![source.clone()], &cancelled).is_err());

        let pending = target.clone().process(vec![source.clone()], &cancelled)?;
        assert!(!saved.exists());
        let batch = Batch {
            pending,
            saved: 0,
            attempted: false,
        }
        .save(&cancelled);
        assert_eq!(batch.saved, 1);
        assert!(batch.pending.is_empty());
        let actual = image::open(&saved)?.into_rgb8();
        assert_eq!(actual.dimensions(), (64, 48));
        assert!(actual.get_pixel(8, 20).0.iter().all(|value| *value > 245));
        let [red, green, blue] = actual.get_pixel(56, 20).0;
        assert!(red > 220 && green < 75 && blue < 40);
        assert_eq!(fs::read(&source)?, original);
        fs::write(&source, b"not a PNG")?;
        assert!(target.process(vec![source.clone()], &cancelled).is_err());
        fs::remove_file(&saved)?;
        fs::remove_file(&source)?;
        fs::remove_dir(&root)?;
        Ok(())
    }
}
