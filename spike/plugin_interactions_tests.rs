use super::*;
use crate::plugin_status::StatusComponent;
use eframe::egui;

const ID: &str = "example.sticky-notes";
const TODAY: &str = "2026-11-23";
const MANIFEST: &str = include_str!("examples/sticky-notes/plugin.json");

struct Fixture {
    root: PathBuf,
    manifest: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("daozai-actions-{}-{stamp}", std::process::id()));
        fs::create_dir(&root)?;
        let manifest = root.join("plugin.json");
        fs::write(&manifest, MANIFEST)?;
        fs::write(
            root.join("cover.png"),
            include_bytes!("examples/sticky-notes/cover.png"),
        )?;
        fs::write(
            root.join("main.js"),
            include_str!("examples/sticky-notes/main.js"),
        )?;
        Ok(Self { root, manifest })
    }

    fn host(&self) -> Result<LocalPlugins> {
        let mut host = LocalPlugins::open(self.root.join("installed"));
        host.install(&self.manifest)?;
        host.enable(ID, true)?;
        settle(&mut host);
        Ok(host)
    }

    fn pinned_host(&self, script: &str) -> Result<LocalPlugins> {
        let mut manifest: Value = serde_json::from_slice(&fs::read(&self.manifest)?)?;
        manifest["capabilities"].as_array_mut().unwrap().extend([json!("island.pinned"), json!("status.canvas")]);
        fs::write(&self.manifest, manifest.to_string())?;
        fs::write(self.root.join("main.js"), script)?;
        let mut host = self.host()?;
        host.set_pinned(ID, true)?;
        Ok(host)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn settle(host: &mut LocalPlugins) {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        host.tick(true, true, TODAY);
        if host.jobs.is_empty() {
            break;
        }
        assert!(Instant::now() < until, "等待插件刷新超时");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn revision(host: &LocalPlugins) -> u64 {
    host.status[ID].as_ref().unwrap().0
}

fn shown(host: &LocalPlugins) -> &str {
    &host.status_page(ID).unwrap().1.unwrap().label
}

fn queue_note(host: &mut LocalPlugins, current: u64, note: &str) -> bool {
    host.interactions
        .forms
        .insert(ID.into(), FormDraft { revision: current, values: Values::from([("note".into(), note.into())]) });
    host.submit_action(
        &egui::Context::default(),
        ID,
        current,
        ClickTarget::Button(0),
    )
}

#[test]
fn native_actions_queue_in_order_and_keep_unsubmitted_form_text() -> Result<()> {
    use super::super::management_test::frame;
    let fixture = Fixture::new()?;
    fs::write(fixture.root.join("main.js"), r#"
function refresh({storage}) {
    return {storage, status:{state:"idle",label:"连续操作",
        fields:[{key:"note",label:"便签",max:80,multiline:true}],
        actions:[{id:"save",label:"保存"},{id:"filter",label:"筛选"},{id:"reject",label:"校验"}],
        items:[{label:"第一项",action:"first"},{label:"第二项",action:"second"}]}};
}
function action(input) {
    const {id,form} = input.action;
    if (id === "reject") {
        const output = refresh({storage:input.storage});
        output.status.state = "error";
        output.status.summary = form.note ? "未能保存" : "请输入便签";
        return output;
    }
    const storage = {order:[...(input.storage?.order || []), id]};
    if (id === "save") storage.note = form.note;
    return refresh({storage});
}"#)?;
    let mut host=fixture.host()?;
    let current=revision(&host);
    let ctx=egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let draft="未提交\n下一行";
    host.interactions.forms.insert(ID.into(), FormDraft {
        revision:current, values:Values::from([("note".into(), draft.into())]),
    });

    assert!(host.submit_action(&ctx, ID, current, ClickTarget::Item(0)));
    host.tick(true, true, TODAY);
    assert!(host.jobs.contains_key(ID));
    assert!(host.submit_action(&ctx, ID, current, ClickTarget::Item(1)));
    let draw = |host: &mut LocalPlugins, ui: &mut egui::Ui| {
        let bounds=egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(419.0, 380.0));
        host.draw_status_controls(
            &Card::new(ui, bounds.min, bounds), ID,
            crate::plugin_status_ui::StatusBackdrop { palette:None, island:egui::Color32::BLACK },
            true, false, crate::display_layout::DEFAULT_INTERACTION_INTERVAL,
        );
    };
    let output=frame(&ctx, vec![], |ui| draw(&mut host, ui));
    let position=output.shapes.iter().find_map(|shape| match &shape.shape {
        egui::Shape::Text(text) if text.galley.text()=="筛选" => Some(text.visual_bounding_rect().center()),
        _ => None,
    }).expect("执行列表动作期间仍可点筛选");
    frame(&ctx, vec![egui::Event::PointerMoved(position)], |ui| draw(&mut host, ui));
    let mouse=|pressed| egui::Event::PointerButton {
        pos:position, button:egui::PointerButton::Primary, pressed, modifiers:Default::default(),
    };
    frame(&ctx, vec![mouse(true)], |ui| draw(&mut host, ui));
    settle(&mut host);
    assert_ne!(revision(&host), current);
    frame(&ctx, vec![mouse(false)], |ui| draw(&mut host, ui));
    settle(&mut host);

    assert_eq!(host.records[ID].storage["order"], json!(["first", "second", "filter"]));
    assert_eq!(host.interactions.forms[ID].revision, current);
    assert_eq!(host.interactions.forms[ID].values["note"], draft);
    assert!(!host.submit_action(&ctx, ID, current, ClickTarget::Item(0)));

    assert!(host.submit_action(&ctx, ID, revision(&host), ClickTarget::Button(2)));
    settle(&mut host);
    assert_eq!(host.interactions.forms[ID].values["note"], draft, "插件提示校验失败时保留输入");
    assert!(host.submit_action(&ctx, ID, revision(&host), ClickTarget::Button(0)));
    host.tick(true, true, TODAY);
    host.interactions.forms.get_mut(ID).unwrap().values.insert("note".into(), "提交后又输入".into());
    settle(&mut host);
    assert_eq!(host.records[ID].storage["note"], draft);
    assert_eq!(host.interactions.forms[ID].values["note"], "提交后又输入");
    assert!(host.submit_action(&ctx, ID, revision(&host), ClickTarget::Button(0)));
    settle(&mut host);
    assert_eq!(host.records[ID].storage["note"], "提交后又输入");
    assert!(!host.interactions.forms.contains_key(ID), "脚本读到且成功提交的文字应清空");
    Ok(())
}

#[test]
fn pinned_entry_refresh_and_action_follow_the_clicked_view() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut host = fixture.pinned_host(r#"
function refresh({storage, pinnedEntry, supports_pinned_primary}) {
    const detail = pinnedEntry && pinnedEntry.view + "/" + pinnedEntry.item;
    return {
        status: {state:"idle", label:detail || "全部", actions:[{id:"save",label:"保存"}]},
        pinned: {text:"今日", primary:supports_pinned_primary ? {view:"tasks",item:"today"} : undefined},
        storage: detail ? {...storage, seen:(storage?.seen || 0) + 1} : storage
    };
}
function action(input) {
    const output = refresh(input);
    output.storage = {...input.storage, clicked:output.status.label};
    return output;
}"#)?;
    assert_eq!(shown(&host), "全部");
    assert!(!host.open_pinned_entry(ID, "tasks", Some("other")));
    assert!(!host.open_pinned_entry("another.plugin", "tasks", Some("today")));
    assert!(host.open_pinned_entry(ID, "tasks", Some("today")));
    host.tick(true, true, TODAY);
    assert!(host.jobs.contains_key(ID));
    host.clear_pinned_entry();
    settle(&mut host);
    assert_eq!(shown(&host), "全部");
    assert!(host.records[ID].storage["seen"].is_null());

    assert!(host.open_pinned_entry(ID, "tasks", Some("today")));
    settle(&mut host);
    assert_eq!(shown(&host), "tasks/today");
    assert_eq!(host.records[ID].storage["seen"], 1);
    assert!(host.submit_action(&egui::Context::default(), ID, revision(&host), ClickTarget::Button(0)));
    host.clear_pinned_entry();
    settle(&mut host);
    assert_eq!(shown(&host), "全部");
    assert_eq!(host.records[ID].storage["clicked"], "tasks/today");

    host.set_pinned(ID, false)?;
    assert!(!host.open_pinned_entry(ID, "tasks", Some("today")));
    Ok(())
}

#[test]
fn pinned_shortcuts_match_the_current_button_and_report_only_its_own_result() -> Result<()> {
    use PinnedActionResult::*;
    let fixture = Fixture::new()?;
    let mut host = fixture.pinned_host(r#"
function refresh({storage}) {
    const actions = [{id:"save",label:"记一次"}, {id:"copy",label:"复制",copy:"7832"}, {id:"fail",label:"失败"}];
    const canvas = actions.map(({id,label}) => ({
        width:32, nodes:[{rect:[1,1,12,12],fill:"$accent"}], primary:{action:id,label}
    }));
    return {status:{state:"idle",label:"便签",actions}, pinned:{canvas}, storage};
}

function action(input) {
    if (input.action.id === "fail") throw Error("模拟操作失败");
    return refresh({storage:{count:(input.storage?.count || 0) + 1}});
}"#)?;
    let ctx = egui::Context::default();
    let out = ctx.run(Default::default(), |ctx| {
        assert_eq!(host.submit_pinned_action(ctx, ID, "copy", "记一次"), Unavailable);
        assert_eq!(host.submit_pinned_action(ctx, ID, "copy", "复制"), Copied);
    });
    assert!(out.platform_output.commands.iter().any(|cmd| matches!(cmd, egui::OutputCommand::CopyText(s) if s == "7832")));
    assert!(!host.interactions.has_call(ID));
    assert_eq!(host.submit_pinned_action(&ctx, ID, "save", "记一次"), Queued);
    assert_eq!(host.submit_pinned_action(&ctx, ID, "save", "记一次"), Unavailable);
    assert_eq!(host.take_pinned_action_result(), None);
    settle(&mut host);
    assert_eq!(host.records[ID].storage["count"], 1);
    assert_eq!(host.take_pinned_action_result(), Some(true));
    assert_eq!(host.take_pinned_action_result(), None);
    assert_eq!(host.submit_pinned_action(&ctx, ID, "fail", "失败"), Queued);
    settle(&mut host);
    assert_eq!(host.take_pinned_action_result(), Some(false));
    assert_eq!(host.records[ID].storage["count"], 1);
    host.enable(ID, false)?;
    assert_eq!(host.submit_pinned_action(&ctx, ID, "copy", "复制"), Unavailable);
    Ok(())
}

#[cfg(windows)]
#[test]
fn pinned_shortcut_keeps_the_browser_confirmation_on_the_host() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut manifest: Value = serde_json::from_str(MANIFEST)?;
    manifest["capabilities"].as_array_mut().unwrap().push(json!("browser.open"));
    fs::write(&fixture.manifest, manifest.to_string())?;
    let mut host = fixture.pinned_host(r#"
function refresh() {
    return {pinned:{text:"书签",primary:{action:"open",label:"打开"}},
            status:{state:"idle",label:"书签",actions:[{id:"open",label:"打开",open:"https://example.org/notes"}]}};
}"#)?;
    let ctx = egui::Context::default();
    let out = ctx.run(Default::default(), |ctx| {
        assert_eq!(host.submit_pinned_action(ctx, ID, "open", "打开"), PinnedActionResult::NeedsPage);
    });
    assert!(!out.platform_output.commands.iter().any(|cmd| matches!(cmd, egui::OutputCommand::OpenUrl(_))));
    assert!(host.island_prompt_pending());
    host.cancel_browser_link();
    assert!(!host.island_prompt_pending());
    assert!(!host.interactions.has_call(ID));
    Ok(())
}

#[test]
fn canvas_action_dispatch_discards_the_previous_revision() -> Result<()> {
    let fixture = Fixture::new()?;
    let id = "example.canvas-live-demo";
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/canvas-live-demo/plugin.json");
    let mut host = LocalPlugins::open(fixture.root.join("installed"));
    host.install(&manifest)?;
    host.enable(id, true)?;
    settle(&mut host);
    let current = host.status[id].as_ref().unwrap().0;
    let ctx = egui::Context::default();
    assert!(host.submit_action(&ctx, id, current, ClickTarget::Canvas(Hit::Action("pause".into()))));
    settle(&mut host);
    assert_eq!(host.records[id].storage["paused"], true);
    assert!(!host.submit_action(&ctx, id, current, ClickTarget::Canvas(Hit::Action("resume".into()))));
    Ok(())
}

#[test]
fn timer_refresh_keeps_the_edited_field_and_accepts_other_new_defaults() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.root.join("main.js"), r#"
function refresh({storage}) {
    const count = (storage?.count ?? 0) + 1;
    return {storage:{count},status:{state:"idle",label:"便签",
        fields:[{key:"note",label:"正文",max:80,multiline:true,value:"初稿"},
                {key:"tag",label:"标签",max:12,value:String(count)}],
        actions:[{id:"save",label:"保存"}]}};
}
function action({action}) {
    return {storage:action.form,status:{state:"idle",label:"已保存"}};
}"#)?;
    let mut host = fixture.host()?;
    let old = revision(&host);
    let text = "初稿 后续\n第二行";
    host.interactions.forms.insert(ID.to_owned(), FormDraft { revision: old, values: Values::from([("note".into(), text.into())]) });
    host.next.remove(ID);
    settle(&mut host);
    assert_ne!(revision(&host), old);
    assert_eq!(host.interactions.forms[ID].revision, old);
    assert!(!host.take_action_update());
    assert!(!host.submit_action(&egui::Context::default(), ID, old, ClickTarget::Button(0)));
    assert!(host.submit_action(&egui::Context::default(), ID, revision(&host), ClickTarget::Button(0)));
    settle(&mut host);
    assert_eq!(host.records[ID].storage["note"], text);
    assert_eq!(host.records[ID].storage["tag"], "2");
    assert!(host.take_action_update());
    assert!(!host.take_action_update());
    assert!(!host.interactions.forms.contains_key(ID));
    Ok(())
}

#[cfg(windows)]
#[test]
fn long_notice_body_preserves_status_storage_and_unicode() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.root.join("main.js"), r#"
function refresh() {
    return {storage:{seen:true},status:{state:"idle",label:"已更新"},
        notice:{id:"one",title:"通知",body:"岛".repeat(119)+"🌙尾"}};
}"#)?;
    let host = fixture.host()?;
    assert_eq!(shown(&host), "已更新");
    assert_eq!(host.records[ID].storage["seen"], true);
    let body = host.interactions.notices[ID].body.as_deref().unwrap();
    assert_eq!(body.chars().count(), 120);
    assert!(body.ends_with('🌙'));
    Ok(())
}

#[test]
fn failed_action_keeps_status_storage_and_draft_for_retry() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut manifest: Value = serde_json::from_str(MANIFEST)?;
    manifest["capabilities"].as_array_mut().unwrap().push(json!("island.pinned"));
    fs::write(&fixture.manifest, manifest.to_string())?;
    fs::write(fixture.root.join("main.js"), r#"
function refresh({storage}) {
    const note = storage?.note || "上次有效";
    return {storage:{note}, pinned:{text:note}, status:{state:"idle",label:note,
        fields:[{key:"note",label:"便签",max:80}],
        actions:[{id:"fail",label:"失败"}, {id:"save",label:"重试"}]}};
}
function action({action}) {
    if (action.id === "fail") throw Error("模拟动作失败");
    return refresh({storage:{note:action.form.note}});
}
"#)?;
    let mut host = fixture.host()?;
    let current = revision(&host);
    let disk_before = fs::read(host.path(ID))?;
    assert_eq!(shown(&host), "上次有效");

    assert!(queue_note(&mut host, current, "保留草稿"));
    settle(&mut host);
    assert!(host.errors[ID].contains("模拟动作失败"));
    assert_eq!(revision(&host), current);
    assert_eq!(shown(&host), "上次有效");
    assert!(host.pinned.output.contains_key(ID));
    assert_eq!(host.interactions.forms[ID].values["note"], "保留草稿");
    assert_eq!(host.records[ID].storage["note"], "上次有效");
    assert_eq!(fs::read(host.path(ID))?, disk_before);

    assert!(host.submit_action(&egui::Context::default(), ID, current, ClickTarget::Button(1)));
    settle(&mut host);
    assert_eq!(shown(&host), "保留草稿");
    assert_ne!(revision(&host), current);
    assert!(!host.errors.contains_key(ID));
    assert!(!host.interactions.forms.contains_key(ID));
    assert_eq!(host.records[ID].storage["note"], "保留草稿");
    Ok(())
}

#[test]
fn invalid_manifest_combinations_and_interaction_fields_are_rejected() -> Result<()> {
    let manifest = Manifest::decode(MANIFEST)?;
    let layout = manifest.status_layout.unwrap();
    assert!(layout.components.contains(&StatusComponent::Actions {}));
    assert_eq!(
        layout.style.density,
        crate::plugin_status::StatusDensity::Comfortable
    );
    let base: Value = serde_json::from_str(MANIFEST)?;
    for (field, value) in [
        (
            "capabilities",
            json!(["action", "event", "notice", "storage"]),
        ),
        (
            "capabilities",
            json!(["status.page", "event", "notice", "storage"]),
        ),
        (
            "capabilities",
            json!(["status.page", "action", "notice", "storage"]),
        ),
        ("events", json!(["unknown"])),
        ("events", json!([])),
        ("events", json!(["focus.finished", "focus.finished"])),
        ("network", json!({"hosts":["127.0.0.1"]})),
        ("network", json!({"hosts":["*.example.com"]})),
        ("network", json!({"hosts":["example.com","EXAMPLE.COM"]})),
    ] {
        let mut invalid = base.clone();
        invalid[field] = value;
        assert!(Manifest::decode(&invalid.to_string()).is_err(), "{invalid}");
    }
    assert!(capabilities::check("js", "tasks", &["card".into(), "action".into()]).is_err());
    assert!(capabilities::check(
        "js",
        "tasks",
        &["card".into(), "status.page".into(), "action".into()],
    )
    .is_ok());

    for (field, value) in [
        ("actions", json!([{"id":"add","label":"一二三四五六七"}])),
        ("actions", json!(vec![json!({"id":"add","label":"加"}); 4])),
        (
            "actions",
            json!([{"id":"add","label":"加"},{"id":"add","label":"增加"}]),
        ),
        ("fields", json!([{"key":"note","label":"备注","max":201}])),
        (
            "fields",
            json!([{"key":"note","label":"备注","max":3,"value":"换行\n"}]),
        ),
        (
            "fields",
            json!([{"key":"note","label":"备注","max":1,"value":"两字"}]),
        ),
        (
            "fields",
            json!(vec![json!({"key":"note","label":"备注","max":3}); 4]),
        ),
        (
            "actions",
            json!([{"id":"copy","label":"复制","copy":"测".repeat(2001)}]),
        ),
        ("items", json!([{"label":"项目","copy":"测".repeat(2001)}])),
        (
            "items",
            json!([{"label":"项目","open":"https://example.com","copy":"文字"}]),
        ),
    ] {
        let mut output = json!({"state":"idle","label":"就绪"});
        output[field] = value;
        assert!(!serde_json::from_value::<PluginStatus>(output)?.valid());
    }
    Ok(())
}

#[test]
fn stale_buttons_and_late_results_are_discarded() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut host = fixture.host()?;
    let old = revision(&host);
    assert!(queue_note(&mut host, old, "初始便签"));
    assert!(!queue_note(&mut host, old, "重复点击"));
    settle(&mut host);
    assert_eq!(shown(&host), "便签 1 / 8");
    assert!(!queue_note(&mut host, old, "旧输出"));

    let current = revision(&host);
    assert!(queue_note(&mut host, current, "停用前点击"));
    host.tick(true, true, TODAY);
    assert!(host.jobs.contains_key(ID));
    host.enable(ID, false)?;
    settle(&mut host);
    assert!(!queue_note(&mut host, current, "插件已停用"));
    assert_eq!(
        host.records[ID].storage["items"].as_array().unwrap().len(),
        1
    );
    host.enable(ID, true)?;
    settle(&mut host);
    assert!(!queue_note(&mut host, current, "停用前输出"));

    let current = revision(&host);
    assert!(queue_note(&mut host, current, "设置修改前点击"));
    host.tick(true, true, TODAY);
    host.save(ID, Values::new())?;
    settle(&mut host);
    assert_eq!(
        host.records[ID].storage["items"].as_array().unwrap().len(),
        1
    );
    assert!(!queue_note(&mut host, current, "设置修改前输出"));
    Ok(())
}

#[test]
fn duplicate_focus_event_is_discarded_and_disabled_plugins_do_not_replay_it() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut host = fixture.host()?;
    let finished = FocusFinished::new(1_700_000_000, 25);
    host.queue_event(finished.clone(), true, true, false);
    host.queue_event(finished.clone(), true, true, false);
    settle(&mut host);
    host.queue_event(finished, true, true, false);
    settle(&mut host);
    assert_eq!(shown(&host), "便签 1 / 8");
    assert_eq!(host.records[ID].storage["items"][0]["text"], "完成一次专注");

    host.set_status_page_enabled(ID, false)?;
    let paused = FocusFinished::new(1_700_001_500, 25);
    host.queue_event(paused.clone(), true, true, false);
    host.set_status_page_enabled(ID, true)?;
    host.queue_event(paused, true, true, false);
    settle(&mut host);
    assert_eq!(shown(&host), "便签 1 / 8");

    let current = revision(&host);
    assert!(queue_note(&mut host, current, "测试便签"));
    host.tick(true, true, TODAY);
    host.queue_event(FocusFinished::new(1_700_003_000, 25), true, true, false);
    settle(&mut host);
    assert_eq!(shown(&host), "便签 3 / 8");
    Ok(())
}

#[cfg(windows)]
#[test]
fn input_status_component_defaults_to_pinned_without_a_page_and_keeps_unpin() -> Result<()> {
    let fixture = Fixture::new()?;
    let dir = fixture.root.join("component");
    let mut host = LocalPlugins::open(dir.clone());
    let id = "daozai.input-status";
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/input-status/plugin.json");
    host.install(&path)?;
    host.enable(id, true)?;
    host.set_input_state(crate::input::PluginInputState {caps_lock:true, ..Default::default()});
    settle(&mut host);
    assert_eq!(host.pinned_displays(false).0.len(), 1);
    assert!(host.status_pages().next().is_none());
    assert!(host.independent_status_page_preferences().next().is_none());
    assert!(host.standalone_settings_pages().next().is_none());
    assert_eq!(host.settings_destination(id), Some(crate::extras::SETTINGS_TAB_PAGES));

    host.set_pinned(id, false)?;
    host.enable(id, false)?;
    drop(host);
    let mut host = LocalPlugins::open(dir);
    host.enable(id, true)?;
    host.set_input_state(crate::input::PluginInputState {caps_lock:true, ..Default::default()});
    settle(&mut host);
    assert!(host.pinned_displays(false).0.is_empty(), "重新启用应保留取消常驻的选择");
    host.set_pinned(id, true)?;
    assert_eq!(host.pinned_displays(false).0.len(), 1);
    Ok(())
}

#[cfg(windows)]
#[test]
fn input_state_refreshes_subscribers_with_the_latest_snapshot() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.root.join("main.js"), r#"
function refresh(input) {
    const state = input.inputState;
    const label = state === undefined ? "无订阅" : state === null ? "等待采样" :
        [+state.capsLock, +state.numLock, +state.scrollLock, state.language, state.mode, state.method].join("/");
    return {status:{state:"idle",label}};
}"#)?;
    let mut host = fixture.host()?;
    assert_eq!(shown(&host), "无订阅");
    let initial = crate::input::PluginInputState {
        caps_lock: false, num_lock: true, scroll_lock: false, language: Some("zh-CN".into()),
        mode: Some("native".into()), method: Some("微软拼音".into()),
    };
    let original = revision(&host);
    host.set_input_state(initial.clone());
    settle(&mut host);
    assert_eq!(revision(&host), original);
    host.uninstall(ID, false)?;
    drop(host);

    let mut manifest: Value = serde_json::from_str(MANIFEST)?;
    manifest["capabilities"].as_array_mut().unwrap().push(json!("input.state"));
    fs::write(&fixture.manifest, manifest.to_string())?;
    let mut host = fixture.host()?;
    assert_eq!(shown(&host), "等待采样");
    host.set_input_state(initial.clone());
    host.tick(true, true, TODAY);
    assert!(host.jobs.contains_key(ID));
    let mut latest = initial.clone();
    latest.mode = Some("alphanumeric".into());
    host.set_input_state(latest.clone());
    settle(&mut host);
    assert_eq!(shown(&host), "0/1/0/zh-CN/alphanumeric/微软拼音");
    let current = revision(&host);
    host.set_input_state(latest);
    settle(&mut host);
    assert_eq!(revision(&host), current);

    host.enable(ID, false)?;
    host.set_input_state(initial);
    settle(&mut host);
    host.enable(ID, true)?;
    settle(&mut host);
    assert_eq!(shown(&host), "0/1/0/zh-CN/native/微软拼音");
    Ok(())
}

#[cfg(windows)]
#[test]
fn device_use_consent_is_per_plugin_and_revoking_it_discards_queued_events() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut manifest: Value = serde_json::from_str(MANIFEST)?;
    manifest["events"] = json!(["focus.finished", "device.use"]);
    fs::write(&fixture.manifest, manifest.to_string())?;
    let mut host = fixture.host()?;

    let mut event = json!({"id":"one","at":1,"kind":"snapshot","devices":{"camera":[],"microphone":[]}});
    assert!(!host.queue_host_event(ID, EventName::DeviceUse, event.clone()));
    host.set_device_use_grant(ID, true)?;
    assert!(host.device_use_granted(ID));
    assert!(host.queue_host_event(ID, EventName::DeviceUse, event.clone()));
    event["id"] = json!("two");
    event["kind"] = json!("changed");
    event["devices"]["camera"] = json!(["Camera.exe"]);
    assert!(host.queue_host_event(ID, EventName::DeviceUse, event.clone()));
    let mut input = json!({});
    let call = host.interactions.pop_call(ID);
    assert_eq!(call.host_event_id(EventName::DeviceUse), Some("two"));
    call.prepare(&mut input);
    assert_eq!(input["event"]["name"], "device.use");
    assert_eq!(input["event"]["kind"], "snapshot");
    assert_eq!(input["event"]["devices"]["camera"], json!(["Camera.exe"]));
    assert!(!host.interactions.has_call(ID));

    assert!(host.queue_host_event(ID, EventName::DeviceUse, event.clone()));
    host.set_device_use_grant(ID, false)?;
    assert!(!host.interactions.has_call(ID));
    assert!(!host.queue_host_event(ID, EventName::DeviceUse, event.clone()));
    host.set_device_use_grant(ID, true)?;
    host.enable(ID, false)?;
    assert!(host.device_use_granted(ID));
    assert!(!host.queue_host_event(ID, EventName::DeviceUse, event.clone()));
    drop(host);

    let mut host = LocalPlugins::open(fixture.root.join("installed"));
    assert!(host.device_use_granted(ID));
    host.uninstall(ID, true)?;
    host.install(&fixture.manifest)?;
    host.enable(ID, true)?;
    assert!(!host.device_use_granted(ID));
    assert!(!host.queue_host_event(ID, EventName::DeviceUse, event));
    Ok(())
}

#[cfg(windows)]
#[test]
fn notices_respect_disable_deduplication_cooldown_and_restart() -> Result<()> {
    use crate::plugin_notice::Event;
    let fixture = Fixture::new()?;
    let mut host = fixture.host()?;
    let give = |host: &mut LocalPlugins, id: &str| -> Result<()> {
        host.interactions.notices.insert(
            ID.into(),
            serde_json::from_value(json!({
                "id": id, "title": "便签已满", "body": "已记录 8 条便签。", "icon": "star",
            }))?,
        );
        Ok(())
    };
    give(&mut host, "today")?;
    assert!(host.take_script_notices(false, 0).is_empty());
    for index in 1..=8 {
        let current = revision(&host);
        assert!(queue_note(&mut host, current, &format!("便签 {index}")));
        settle(&mut host);
    }
    let first = host.take_script_notices(true, 0);
    assert!(
        matches!(&first[..], [Event::Completed(notice)] if notice.title.as_deref() == Some("便签已满"))
    );
    give(&mut host, "next")?;
    assert!(host.take_script_notices(true, 59_999).is_empty());
    give(&mut host, "notes-full")?;
    assert!(host.take_script_notices(true, 60_000).is_empty());
    give(&mut host, "next")?;
    assert_eq!(host.take_script_notices(true, 60_000).len(), 1);

    let mut reopened = LocalPlugins::open(fixture.root.join("installed"));
    give(&mut reopened, "next")?;
    assert!(reopened.take_script_notices(true, 120_000).is_empty());
    give(&mut reopened, "with-icon")?;
    let decorated = reopened.take_script_notices(true, 120_000);
    assert!(matches!(&decorated[..], [Event::Completed(notice)]
        if notice.icon == crate::plugin_setting_catalog::icon_path("star")));
    let mut unknown: ScriptNotice = serde_json::from_value(json!({"id":"x","title":"提醒","icon":"https://example.test/a.svg"}))?;
    assert!(unknown.validate(&mut Vec::new()).is_err());
    Ok(())
}

#[test]
fn status_page_egui_button_submits_masked_form_and_updates_output() -> Result<()> {
    use super::super::management_test::{click, click_at, frame, has_text};
    use crate::paint::Card;

    let fixture = Fixture::new()?;
    let mut host = fixture.host()?;
    let current = revision(&host);
    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let block_actions = std::cell::Cell::new(true);
    let mut draw = |ui: &mut egui::Ui| {
        let card = Card::new(ui, egui::Pos2::ZERO, ui.max_rect());
        host.draw_status_controls(
            &card,
            ID,
            crate::plugin_status_ui::StatusBackdrop { palette: None, island: eframe::egui::Color32::BLACK },
            true,
            block_actions.get(),
            crate::display_layout::DEFAULT_INTERACTION_INTERVAL,
        );
    };
    let before = frame(&ctx, vec![], &mut draw);
    assert!(has_text(&before, "便签 0 / 8"));
    let note_id = egui::Id::new(("plugin-field", ID, current, "note", true)).with("value");
    let pos = ctx.read_response(note_id).unwrap().rect.center();
    click_at(&ctx, pos, &mut draw);
    assert!(ctx.memory(|memory| memory.has_focus(note_id)));
    frame(
        &ctx,
        vec![egui::Event::Text("今天整理素材".into())],
        &mut draw,
    );
    click(&ctx, "添加", &mut draw);
    block_actions.set(false);
    click(&ctx, "添加", draw);
    settle(&mut host);

    let after = frame(&ctx, vec![], |ui| {
        let card = Card::new(ui, egui::Pos2::ZERO, ui.max_rect());
        host.draw_status_controls(
            &card,
            ID,
            crate::plugin_status_ui::StatusBackdrop { palette: None, island: eframe::egui::Color32::BLACK },
            true,
            false,
            crate::display_layout::DEFAULT_INTERACTION_INTERVAL,
        );
    });
    assert!(has_text(&after, "便签 1 / 8"));
    assert!(has_text(&after, "今天整理素材"));
    assert!(has_text(&after, "复制"));
    assert_eq!(host.records[ID].storage["items"][0]["text"], "今天整理素材");
    let record: Record = serde_json::from_str(&fs::read_to_string(host.path(ID))?)?;
    assert_eq!(record.storage["items"][0]["text"], "今天整理素材");
    click(&ctx, "今天整理素材", |ui| {
        let card = Card::new(ui, egui::Pos2::ZERO, ui.max_rect());
        host.draw_status_controls(
            &card,
            ID,
            crate::plugin_status_ui::StatusBackdrop { palette: None, island: eframe::egui::Color32::BLACK },
            true,
            false,
            crate::display_layout::DEFAULT_INTERACTION_INTERVAL,
        );
    });
    settle(&mut host);
    assert_eq!(shown(&host), "便签 0 / 8");
    assert_eq!(host.records[ID].storage["items"], json!([]));
    Ok(())
}

#[test]
fn canvas_fields_stay_in_the_canvas_and_submit_the_focused_draft() -> Result<()> {
    use super::super::management_test::{click_at, frame, has_text};
    use crate::paint::Card;

    let fixture = Fixture::new()?;
    let mut manifest: Value = serde_json::from_str(MANIFEST)?;
    manifest["capabilities"].as_array_mut().unwrap().push(json!("status.canvas"));
    manifest["statusLayout"] = json!({
        "components": [{"type": "canvas"}, {"type": "fields"}, {"type": "actions"}],
        "style": {"surface": "plain"},
        "canvasFields": [
            {"key": "note", "rect": [4, 207, 130, 22], "placeholder": "记一笔…", "action": "add"},
            {"key": "search", "rect": [202, 7, 182, 24], "placeholder": "搜索便签", "action": "search"}
        ]
    });
    fs::write(&fixture.manifest, manifest.to_string())?;
    fs::write(fixture.root.join("main.js"), r#"
function refresh({storage}) {
    return {canvas: {height: 230, nodes: [
        {rect:[0,0,387,230],fill:"$card"},
        {rect:[4,65,106,26],fill:"$accent",hit:{action:"canvas-click"}},
    ]},
        storage,
        status: {
            state:"idle",label:"便签",
            fields: [{key:"note",label:"新便签",max:80}, {key:"search",label:"搜索便签",max:80}],
            actions: [{id:"add",label:"添加"}, {id:"search",label:"搜索"}]
        }
    };
}
function action({action}) {
    return refresh({storage: {id: action.id, form: action.form}});
}
"#)?;
    let mut host = fixture.host()?;
    let current = revision(&host);
    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let mut draw = |ui: &mut egui::Ui| {
        let card = Card::new(ui, egui::Pos2::ZERO, ui.max_rect());
        host.draw_status_controls(
            &card, ID,
            crate::plugin_status_ui::StatusBackdrop { palette: None, island: egui::Color32::BLACK },
            true,
            false,
            crate::display_layout::DEFAULT_INTERACTION_INTERVAL,
        );
    };
    let page = frame(&ctx, vec![], &mut draw);
    for label in ["新便签", "添加", "搜索"] {
        assert!(!has_text(&page, label), "{label} 不应在画布以外重复显示");
    }
    let rect = |key| {
        let id = egui::Id::new(("plugin-field", ID, current, key, true)).with("value");
        ctx.read_response(id).unwrap().rect
    };
    let note = rect("note");
    let search = rect("search");
    assert!(note.left() < search.left());
    assert!((note.top() - search.top() - 200.0 * crate::plugin_status_ui::STATUS_CANVAS_SCALE).abs() < 1.0);
    click_at(&ctx, search.center(), &mut draw);
    frame(&ctx, vec![
        egui::Event::Ime(egui::ImeEvent::Enabled),
        egui::Event::Ime(egui::ImeEvent::Preedit("素材".into())),
        egui::Event::Ime(egui::ImeEvent::Commit("素材".into())),
    ], &mut draw);
    frame(&ctx, vec![egui::Event::Key {
        key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false,
        modifiers: egui::Modifiers::NONE,
    }], draw);
    settle(&mut host);
    assert_eq!(host.records[ID].storage["id"], "search");
    assert_eq!(host.records[ID].storage["form"]["search"], "素材");

    let mut draw = |ui: &mut egui::Ui| {
        let card = Card::new(ui, egui::Pos2::ZERO, ui.max_rect());
        host.draw_status_controls(
            &card, ID,
            crate::plugin_status_ui::StatusBackdrop { palette: None, island: egui::Color32::BLACK },
            true, false,
            crate::display_layout::DEFAULT_INTERACTION_INTERVAL,
        );
    };
    frame(&ctx, vec![], &mut draw);
    // Canvas starts 42 points below the top, with node coordinates scaled by the viewport.
    let scale = crate::plugin_status_ui::STATUS_CANVAS_SCALE;
    click_at(&ctx, egui::pos2(crate::app::STATUS_BODY_MARGIN + 50.0 * scale, 42.0 + 78.0 * scale), draw);
    settle(&mut host);
    assert_eq!(host.records[ID].storage["id"], "canvas-click");
    Ok(())
}

#[test]
fn host_actions_validate_links_and_dispatch_without_running_script() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut host = fixture.host()?;
    let current = revision(&host);
    assert!(queue_note(&mut host, current, "记得整理素材"));
    settle(&mut host);

    let status: PluginStatus = serde_json::from_value(json!({
        "state": "idle", "label": "就绪",
        "actions": [{"id": "web", "label": "打开", "open": "https://example.com/help#tips"}],
        "items": [{"label": "便签", "action": "note-1", "copy": "记得整理素材"}]
    }))?;
    assert!(status.valid());
    let mut manifest: Value = serde_json::from_str(MANIFEST)?;
    let package = host.records.get_mut(ID).unwrap().package.as_mut().unwrap();
    assert!(package.manifest.check_action_links(&status).is_err());
    manifest["network"] = json!({"hosts": ["example.com"]});
    package.manifest = Manifest::decode(&manifest.to_string())?;
    assert!(package.manifest.check_action_links(&status).is_ok());
    for url in [
        "http://example.com/help",
        "https://example.com.evil.invalid",
        "https://example.com:444",
        "https://user@example.com",
        "https:///example.com",
    ] {
        let mut invalid = status.clone();
        invalid.actions[0].open = Some(url.into());
        assert!(
            package.manifest.check_action_links(&invalid).is_err(),
            "{url}"
        );
        invalid.items[0].open = invalid.actions[0].open.take();
        assert!(
            package.manifest.check_action_links(&invalid).is_err(),
            "{url}"
        );
    }
    let current = revision(&host);
    host.status.insert(ID.into(), Ok((current, status)));
    let ctx = egui::Context::default();
    let out = ctx.run(Default::default(), |ctx| {
        assert!(host.submit_action(ctx, ID, current, ClickTarget::Button(0)));
        assert!(host.submit_action(ctx, ID, current, ClickTarget::CopyItem(0)));
        assert!(!host.submit_action(ctx, ID, current - 1, ClickTarget::CopyItem(0)));
    });
    assert!(!host.interactions.has_call(ID));
    assert!(out.platform_output.commands.iter().any(|command| {
        matches!(command, egui::OutputCommand::OpenUrl(url) if url.url == "https://example.com/help#tips")
    }));
    assert!(out.platform_output.commands.iter().any(|command| {
        matches!(command, egui::OutputCommand::CopyText(text) if text == "记得整理素材")
    }));
    assert!(host.submit_action(&ctx, ID, current, ClickTarget::Item(0)));
    settle(&mut host);
    assert_eq!(host.records[ID].storage["items"], json!([]));
    Ok(())
}

#[cfg(windows)]
#[test]
fn saved_browser_links_require_an_explicit_confirmation() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut host = fixture.host()?;
    let mut manifest: Value = serde_json::from_str(MANIFEST)?;
    let capabilities = manifest["capabilities"].as_array_mut().unwrap();
    capabilities.push(json!("browser.open"));
    let package = host.records.get_mut(ID).unwrap().package.as_mut().unwrap();
    package.manifest = Manifest::decode(&manifest.to_string())?;
    assert!(package.manifest.source_kind().is_none());
    let mut status: PluginStatus = serde_json::from_value(json!({
        "state": "idle", "label": "Bookmarks",
        "items": [{"label": "Saved link", "open": "HTTPS://example.org/a?x=1#section"}]
    }))?;
    for invalid in [
        "http://example.org/", "file:///C:/test", "javascript:alert(1)",
        "https://user@example.org/", "https://@example.org/", "https://example.org:444/",
        "https://127.0.0.1/", "https://[::1]/", "https://example.localhost/",
        "https://myhost.local/", "https://localhost/", "https:///example.org/",
        "https://example.org/a b", "https://example.org/\\local",
    ] {
        status.items[0].open = Some(invalid.into());
        assert!(package.manifest.check_action_links(&status).is_err(), "{invalid}");
    }
    status.items[0].open = Some("HTTPS://example.org/a?x=1#section".into());
    assert!(package.manifest.check_action_links(&status).is_ok());
    let current = revision(&host);
    host.status.insert(ID.into(), Ok((current, status)));
    let ctx = egui::Context::default();
    let opened = |out: &egui::FullOutput| {
        out.platform_output.commands.iter().filter_map(|command| match command {
            egui::OutputCommand::OpenUrl(url) => Some(url.url.clone()), _ => None,
        }).collect::<Vec<_>>()
    };
    let initial = ctx.run(Default::default(), |ctx| {
        assert!(!host.submit_action(ctx, ID, current.wrapping_sub(1), ClickTarget::Item(0)));
        assert!(!host.confirm_browser_link(ctx, ID, current));
        assert!(host.submit_action(ctx, ID, current, ClickTarget::Item(0)));
        assert!(!host.submit_action(ctx, ID, current, ClickTarget::Item(0)));
    });
    assert!(opened(&initial).is_empty());
    assert!(!host.interactions.has_call(ID));
    let rejected = ctx.run(Default::default(), |ctx| {
        assert!(!host.confirm_browser_link(ctx, ID, current.wrapping_add(1)));
        assert!(!host.confirm_browser_link(ctx, ID, current));
        assert!(host.submit_action(ctx, ID, current, ClickTarget::Item(0)));
        host.cancel_browser_link();
        assert!(!host.confirm_browser_link(ctx, ID, current));
    });
    assert!(opened(&rejected).is_empty());
    let confirmed = ctx.run(Default::default(), |ctx| {
        assert!(host.submit_action(ctx, ID, current, ClickTarget::Item(0)));
        assert!(host.confirm_browser_link(ctx, ID, current));
        assert!(!host.confirm_browser_link(ctx, ID, current));
    });
    assert_eq!(opened(&confirmed), ["https://example.org/a?x=1#section"]);
    assert!(host.submit_action(&ctx, ID, current, ClickTarget::Item(0)));
    {
        use super::super::management_test::{click, frame, has_text};
        crate::theme::load_fonts(&ctx);
        let mut draw = |ui: &mut egui::Ui| {
            let clip = egui::Rect::from_min_size(egui::pos2(68., 18.), egui::vec2(350., 182.));
            host.draw_browser_link_confirmation(&Card::new(ui, clip.min, clip), ID, false);
        };
        frame(&ctx, vec![], &mut draw);
        let dialog = frame(&ctx, vec![], &mut draw);
        assert!(has_text(&dialog, "example.org"));
        assert!(has_text(&dialog, "https://example.org/a?x=1#section"));
        assert!(opened(&dialog).is_empty());
        click(&ctx, crate::tr!("取消", "Cancel"), draw);
    }
    assert!(host.interactions.browser_link.is_none());
    for min in [egui::pos2(68., 8.), egui::pos2(70., 350.), egui::pos2(3., 145.)] {
        use super::super::management_test::frame;
        assert!(host.submit_action(&ctx, ID, current, ClickTarget::Item(0)));
        let bounds = egui::Rect::from_min_size(min, egui::vec2(350., 192.));
        let mut draw = |ui: &mut egui::Ui| {
            host.draw_status_controls(
                &Card::new(ui, bounds.min, bounds), ID,
                crate::plugin_status_ui::StatusBackdrop { palette: None, island: egui::Color32::BLACK },
                true, false,
                crate::display_layout::DEFAULT_INTERACTION_INTERVAL,
            );
        };
        frame(&ctx, vec![], &mut draw);
        let out = frame(&ctx, vec![], &mut draw);
        assert!(opened(&out).is_empty());
        let position = out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == crate::tr!("打开链接", "Open link") => {
                let center = text.visual_bounding_rect().center();
                assert!(bounds.contains(center) && shape.clip_rect.contains(center));
                Some(center)
            }
            _ => None,
        }).expect("the real confirm button must be inside the island clip");
        let moved = frame(&ctx, vec![egui::Event::PointerMoved(position)], &mut draw);
        assert!(opened(&moved).is_empty());
        let button = |pressed| egui::Event::PointerButton { pos: position,
            button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        assert!(opened(&frame(&ctx, vec![button(true)], &mut draw)).is_empty());
        assert_eq!(opened(&frame(&ctx, vec![button(false)], &mut draw)),
                   ["https://example.org/a?x=1#section"]);
    }
    assert!(host.submit_action(&ctx, ID, current, ClickTarget::Item(0)));
    host.interactions.browser_link.as_mut().unwrap().created =
        std::time::Instant::now() - std::time::Duration::from_secs(31);
    assert!(!host.confirm_browser_link(&ctx, ID, current));
    Ok(())
}

#[test]
fn declarative_island_interactions_are_bounded_and_return_typed_results() -> Result<()> {
    let mut status = json!({"state":"idle","label":"Workflow","actions":[{"id":"choose","label":"Choose",
        "interaction":{"title":"Which view?","body":"Pick the compact view.","buttons":[{"id":"compact","label":"Compact"}]}}]});
    assert!(serde_json::from_value::<PluginStatus>(status.clone())?.valid());
    status["actions"][0]["open"] = json!("https://example.org/");
    assert!(!serde_json::from_value::<PluginStatus>(status.clone())?.valid());
    status["actions"][0].as_object_mut().unwrap().remove("open");
    status["actions"][0]["interaction"]["buttons"][0]["open"] = json!("https://example.org/");
    assert!(serde_json::from_value::<PluginStatus>(status).is_err());
    for (outcome, expected) in [
        (InteractionOutcome::Confirm { button: "compact".into() }, json!({"outcome":"confirm","button":"compact"})),
        (InteractionOutcome::Cancel, json!({"outcome":"cancel"})),
        (InteractionOutcome::Timeout, json!({"outcome":"timeout"})),
    ] {
        let mut input = json!({});
        let call = Call::Interaction { id:"choose".into(), form: Values::new(), outcome, entry: None };
        #[cfg(windows)]
        assert!(!call.can_request_host_launch());
        let entry = call.prepare(&mut input);
        assert_eq!(entry, "JSON.stringify(action(__input))");
        assert_eq!(input["action"], json!({"id":"choose","form":{},"interaction":expected}));
    }
    #[cfg(windows)]
    assert!(Call::Action { id: "launch".into(), form: Values::new(), entry: None }.can_request_host_launch());
    Ok(())
}

#[test]
fn status_click_opens_only_declarative_prompt_and_finishes_once() -> Result<()> {
    use super::super::management_test::{click, frame};
    let fixture = Fixture::new()?;
    let mut host = fixture.host()?;
    let current = revision(&host);
    let status: PluginStatus = serde_json::from_value(json!({
        "state":"idle", "label":"Workflow", "actions":[{
            "id":"pick", "label":"Choose",
            "interaction":{"title":"Pick a view","body":"Change only this plugin.",
                "buttons":[{"id":"compact","label":"Compact"}]}
        }]
    }))?;
    host.status.insert(ID.into(), Ok((current, status)));
    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    assert!(host.submit_action(&ctx, ID, current, ClickTarget::Button(0)));
    assert!(host.island_prompt_pending() && !host.interactions.has_call(ID));
    {
        let bounds = egui::Rect::from_min_size(egui::pos2(70.,22.), egui::vec2(345.,184.));
        let mut draw = |ui: &mut egui::Ui| {
            host.draw_status_controls(
                &Card::new(ui, bounds.min, bounds), ID,
                crate::plugin_status_ui::StatusBackdrop { palette: None, island: egui::Color32::BLACK },
                true, false,
                crate::display_layout::DEFAULT_INTERACTION_INTERVAL,
            );
        };
        let initial = frame(&ctx, vec![], &mut draw);
        assert!(initial.platform_output.commands.iter().all(|cmd| !matches!(cmd, egui::OutputCommand::OpenUrl(_))));
        click(&ctx, "Compact", draw);
    }
    assert!(!host.island_prompt_pending());
    let call = host.interactions.pop_call(ID);
    let mut input = json!({});
    call.prepare(&mut input);
    assert_eq!(input["action"]["interaction"], json!({"outcome":"confirm","button":"compact"}));
    assert!(!host.interactions.has_call(ID));

    assert!(host.submit_action(&ctx, ID, current, ClickTarget::Button(0)));
    host.interactions.prompt.as_mut().unwrap().created =
        std::time::Instant::now() - std::time::Duration::from_secs(31);
    host.expire_island_prompts();
    host.expire_island_prompts();
    host.interactions.pop_call(ID).prepare(&mut input);
    assert_eq!(input["action"]["interaction"], json!({"outcome":"timeout"}));
    assert!(!host.interactions.has_call(ID));

    assert!(host.submit_action(&ctx, ID, current, ClickTarget::Button(0)));
    host.clear_island_prompts();
    assert!(!host.interactions.has_call(ID), "privacy cancellation never runs plugin code");

    for forget in [true, false] {
        assert!(host.submit_action(&ctx, ID, current, ClickTarget::Button(0)));
        host.interactions.forget("another.plugin");
        host.interactions.retain(|id| id == ID);
        assert!(host.island_prompt_pending());
        if forget {
            host.interactions.forget(ID);
        } else {
            host.interactions.retain(|id| id != ID);
        }
        assert!(!host.island_prompt_pending());
        assert!(!host.interactions.has_call(ID));
    }
    Ok(())
}

#[test]
fn browser_open_requires_status_page_and_action() {
    let check = |owner, names: &[&str]| {
        capabilities::check("js", owner, &names.iter().map(|name| name.to_string()).collect::<Vec<_>>())
    };
    assert!(check("status", &["status.page", "browser.open"]).is_err());
    assert!(check("tasks", &["card", "action", "browser.open"]).is_err());
    assert!(check("status", &["status.page", "action", "browser.open"]).is_ok());
}


#[cfg(windows)]
#[test]
fn loopback_default_address_is_validated_and_never_installs_a_grant() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut manifest: Value = serde_json::from_slice(&fs::read(&fixture.manifest)?)?;
    manifest["permissions"] = json!({"source.read":"loopback"});
    manifest["loopbackDefaultUrl"] = json!("http://127.0.0.1:39778/status");
    fs::write(&fixture.manifest, manifest.to_string())?;
    let host = fixture.host()?;
    assert!(host.source_grant(ID).is_none());
    let package = Package::read(&fixture.manifest)?;
    assert_eq!(package.manifest.loopback_default_url.as_deref(), Some("http://127.0.0.1:39778/status"));

    manifest["loopbackDefaultUrl"] = json!("http://example.com/status");
    fs::write(&fixture.manifest, manifest.to_string())?;
    assert!(Package::read(&fixture.manifest).is_err());
    manifest["loopbackDefaultUrl"] = json!("http://127.0.0.1:39778/status");
    manifest["permissions"] = json!({"source.read":"file"});
    fs::write(&fixture.manifest, manifest.to_string())?;
    assert!(Package::read(&fixture.manifest).is_err());
    Ok(())
}

#[test]
fn sdk_keyboard_action_receives_ordered_pages_and_can_return_a_plugin_target() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut manifest: Value = serde_json::from_slice(&fs::read(&fixture.manifest)?)?;
    manifest["capabilities"].as_array_mut().unwrap().push(json!("navigation.goto"));
    manifest["events"] = json!(["keyboard.key"]);
    manifest["keyboardKeys"] = json!(["2"]);
    fs::write(&fixture.manifest, manifest.to_string())?;
    fs::write(fixture.root.join("main.js"), r#"
function refresh() { return {status:{state:"idle",label:"就绪"}} }
function action() { return refresh() }
function event(input) {
  const selected = input.event.pages[Number(input.event.key) - 1];
  return {...refresh(), goto: selected.id};
}
"#)?;
    let mut host = fixture.host()?;
    let mut session = plugin_keyboard::Session::new(ID.into());
    session.send(&mut host, "2", vec![json!({"id":"music","name":"音乐"}),
        json!({"id":"plugin:example.notes","name":"便签"})]);
    settle(&mut host);
    let (token, page) = host.take_keyboard_jump().expect("键盘事件应返回跳转目标");
    assert!(session.accept(&token));
    assert_eq!(page, "plugin:example.notes");
    Ok(())
}

#[cfg(windows)]
#[test]
fn authorized_visible_click_posts_once_and_displays_the_receipt() -> Result<()> {
    use std::{io::{BufRead, BufReader, Read, Write}, net::TcpListener};
    let fixture = Fixture::new()?;
    let mut manifest: Value = serde_json::from_slice(&fs::read(&fixture.manifest)?)?;
    manifest["permissions"] = json!({"source.read":"loopback","source.write":"loopback"});
    manifest["writeSources"] = json!([{"key":"device","path":"/change"}]);
    fs::write(&fixture.manifest, manifest.to_string())?;
    fs::write(fixture.root.join("main.js"), r#"
function refresh() {
  return {status:{state:"idle",label:"就绪",actions:[{id:"send",label:"提交"}]}};
}
function action(input) {
  if (input.action.lastWrite) return {status:{state:"succeeded",label:input.action.lastWrite.body.message}};
  return {...refresh(),request:{key:"device",method:"POST",body:{enabled:true}}};
}"#)?;
    let mut host = fixture.host()?;

    let server = TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}/snapshot", server.local_addr()?);
    server.set_nonblocking(true)?;
    let proxy = std::thread::spawn(move || -> std::io::Result<Vec<String>> {
        let until = Instant::now() + Duration::from_secs(6);
        let mut methods = Vec::new();
        while methods.len() < 3 && Instant::now() < until {
            let (mut stream, _) = match server.accept() {
                Ok(pair) => pair,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(error) => return Err(error),
            };
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line)?;
            methods.push(line.trim().to_owned());
            let mut content_length = 0;
            loop {
                line.clear();
                if reader.read_line(&mut line)? == 0 || line == "\r\n" { break; }
                let (name, value) = line.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body)?;
            let (status, response) = if methods.last().unwrap().starts_with("POST") {
                assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"enabled":true}));
                ("202 Accepted", "{\"message\":\"已收到\"}")
            } else { ("200 OK", "{}") };
            write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len())?;
        }
        Ok(methods)
    });

    let sources = serde_json::from_value(manifest["writeSources"].clone())?;
    host.set_source_grant(ID, Some(SourceGrant::LoopbackActions { url: base, sources, bearer: false }))?;
    let settle_visible = |host: &mut LocalPlugins, visible: bool| {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            host.tick_features_with_visible_status(true, true, false, TODAY, |_| visible);
            if host.jobs.is_empty() { break; }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    settle_visible(&mut host, true);
    let ctx = egui::Context::default();
    assert!(host.submit_action(&ctx, ID, revision(&host), ClickTarget::Button(0)));
    settle_visible(&mut host, false);
    assert_eq!(shown(&host), "就绪");
    assert!(host.submit_action(&ctx, ID, revision(&host), ClickTarget::Button(0)));
    settle_visible(&mut host, true);
    assert_eq!(shown(&host), "已收到");
    assert_eq!(proxy.join().unwrap()?, ["GET /snapshot HTTP/1.1", "GET /snapshot HTTP/1.1", "POST /change HTTP/1.1"]);
    host.set_source_grant(ID, None)?;
    assert!(host.source_grant(ID).is_none());
    Ok(())
}

#[cfg(windows)]
#[test]
fn https_post_is_click_only_and_does_not_read_the_endpoint_on_refresh() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut manifest: Value = serde_json::from_slice(&fs::read(&fixture.manifest)?)?;
    manifest["permissions"] = json!({"source.write":"https"});
    manifest["network"] = json!({"userUrl":true,"userPost":true});
    fs::write(&fixture.manifest, manifest.to_string())?;
    fs::write(fixture.root.join("main.js"), r#"
function refresh(i) {
  return {status:{state:"idle",label:i.httpsPostAuthorized ? "已授权" : "未授权"}};
}
function action(i) {
  return {httpsPost:{text:"样例"}};
}"#)?;
    let mut host = fixture.host()?;
    assert_eq!(shown(&host), "未授权");
    // 授权后定时刷新只检查本地授权，不会向此地址发送 GET。
    let grant = host.records[ID].network().unwrap().grant("https://api.example.invalid/translate")?;
    host.set_source_grant(ID, Some(grant))?;
    settle(&mut host);
    assert_eq!(shown(&host), "已授权");
    let mut package = host.records[ID].package.clone().unwrap();
    package.source = "function refresh(){return {httpsPost:{text:'定时'}}}".into();
    let result = package.render_input(&Values::new(), &Value::Null, TODAY, SourceInput::Unconfigured, Call::Refresh);
    assert!(matches!(result, Err(error) if error.to_string().contains("HTTPS 提交需要用户点击")));
    Ok(())
}

#[cfg(windows)]
#[test]
fn scoped_quota_and_apps_input_contains_only_the_authorized_entries() -> Result<()> {
    use crate::quota::{Account, Provider};
    let fixture = Fixture::new()?;
    let mut manifest: Value = serde_json::from_slice(&fs::read(&fixture.manifest)?)?;
    manifest["capabilities"].as_array_mut().unwrap().extend([json!("quota.read"), json!("apps.launch")]);
    fs::write(&fixture.manifest, manifest.to_string())?;
    fs::write(fixture.root.join("main.js"), r#"
function refresh(i) {
  if (JSON.stringify(i).includes("private-test-slot") || i.localApps.some(a => "target" in a)) throw "泄漏";
  return {status:{state:"idle",label:"额度 " + i.quotaAccounts.length + " · 应用 " + i.localApps.length}};
}
function action(i) { return refresh(i); }
"#)?;
    let mut host = fixture.host()?;
    assert_eq!(shown(&host), "额度 0 · 应用 0");
    let mut state = crate::quota_ui::State::default();
    for id in ["allowed", "other"] {
        state.config.accounts.push(Account { id:id.into(), alias:id.into(), provider:Provider::NewApi,
            source:PathBuf::new(), slot:Some("private-test-slot".into()), enabled:true, pinned:false });
    }
    host.update_quota_shares(&state, true);
    host.set_quota_share(ID, "allowed", true)?;
    host.set_launch_app(ID, Some(&std::env::current_exe()?), None)?;
    settle(&mut host);
    assert_eq!(shown(&host), "额度 1 · 应用 1");
    assert!(host.launch_granted_app(ID, "C:\\Windows\\explorer.exe").is_err());
    host.revoke_removed_quota_account("allowed");
    let key = host.records[ID].launch_apps.keys().next().unwrap().clone();
    host.set_launch_app(ID, None, Some(&key))?;
    settle(&mut host);
    assert_eq!(shown(&host), "额度 0 · 应用 0");
    assert!(host.launch_granted_app(ID, &key).is_err());
    Ok(())
}
