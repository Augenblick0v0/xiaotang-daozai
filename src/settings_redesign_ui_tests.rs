use super::*;

#[cfg(windows)]
#[test]
fn settings_hidden_icons_stays_available_when_the_island_passes_through_clicks() {
    use crate::wechat::HiddenIconsError;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static OPENS: AtomicUsize = AtomicUsize::new(0);
    fn open() -> Result<(), HiddenIconsError> {
        OPENS.fetch_add(1, Ordering::SeqCst);
        Err(HiddenIconsError::ButtonUnavailable)
    }

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = H::new();
    h.app.settings.minimal = true;
    for _ in 0..90 { side_frame_with(&mut h, None); }
    assert!(side_frame_with(&mut h, None).click_through);

    h.app.open_settings();
    h.ctx.set_embed_viewports(false);
    h.ctx.data_mut(|data| data.insert_temp(egui::Id::new("windows-hidden-icons-test-action"),
        open as fn() -> Result<(), HiddenIconsError>));
    let output = std::sync::Arc::new(Mutex::new(None));
    let input = std::sync::Arc::new(Mutex::new(Vec::new()));
    let captured = output.clone();
    let next_input = input.clone();
    egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
        let id = viewport.ids.this;
        let raw = egui::RawInput {
            viewport_id: id,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 450.0))),
            viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
            events: std::mem::take(&mut *next_input.lock().unwrap()),
            ..Default::default()
        };
        *captured.lock().unwrap() = Some(ctx.run(raw, |ctx| (viewport.viewport_ui_cb)(ctx)));
    });
    let frame = |h: &mut H| {
        let _ = h.ctx.run(Default::default(), |ctx| h.app.settings_ui(ctx, false));
        output.lock().unwrap().take().unwrap()
    };
    let _ = frame(&mut h);
    let first = frame(&mut h);
    let title = crate::tr!("系统托盘", "System tray");
    assert!(first.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == title)));
    assert!(!h.app.settings.show_tray_shortcut);
    let toggle = crate::tr!("在岛上显示托盘按钮", "Show tray button on the island");
    let row_y = first.shapes.iter().find_map(|shape| match &shape.shape {
        egui::Shape::Text(t) if t.galley.text() == toggle => Some(t.visual_bounding_rect().center().y),
        _ => None,
    }).expect("设置页应显示托盘入口的开关");
    let switch = first.shapes.iter().find_map(|shape| match &shape.shape {
        egui::Shape::Rect(r) if (r.rect.size()-egui::vec2(34.0,20.0)).length()<0.1
            && (r.rect.center().y-row_y).abs()<8.0 => Some(r.rect.center()),
        _ => None,
    }).expect("托盘开关应与标题对齐");
    let label = crate::tr!("显示隐藏的图标", "Show hidden icons");
    let pos = first.shapes.iter().find_map(|shape| match &shape.shape {
        egui::Shape::Text(t) if t.galley.text() == label
            && shape.clip_rect.contains_rect(t.visual_bounding_rect()) => Some(t.visual_bounding_rect().center()),
        _ => None,
    }).expect("设置首页应显示隐藏图标按钮");
    let click = |h: &mut H, pos| {
        for pressed in [true, false] {
            *input.lock().unwrap() = vec![egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }];
            let _ = frame(h);
        }
    };
    for expected in [true, false] {
        click(&mut h, switch);
        assert_eq!(h.app.settings.show_tray_shortcut, expected);
        assert_eq!(crate::model::Settings::load().show_tray_shortcut, expected);
    }
    click(&mut h, pos);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let hint = crate::tr!("找不到隐藏图标按钮。可能没有隐藏图标，或 Windows 已关闭此菜单。", "The hidden icons button could not be found. There may be no hidden icons, or Windows may have disabled the menu.");
    loop {
        let result = frame(&mut h);
        if result.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == hint)) { break; }
        assert!(std::time::Instant::now() < until, "设置窗口应显示原生入口返回的提示");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(OPENS.load(Ordering::SeqCst), 1);
    assert!(h.app.settings.minimal);
}

#[cfg(windows)]
#[test]
fn island_hidden_icons_keeps_clear_of_other_header_controls() {
    use crate::model::{Dock, IslandShape, Skin};
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rect = |h: &H, name| h.ctx.read_response(egui::Id::new(("card", true, name))).map(|r| r.interact_rect);
    for (dock, shape) in [(Dock::Top, IslandShape::Notch), (Dock::Left, IslandShape::Pill), (Dock::Right, IslandShape::Notch)] {
        let mut h = H::new();
        h.app.settings.dock = dock;
        h.app.settings.island_shape = shape;
        h.app.show_page(crate::app::SHELF_PAGE);
        for _ in 0..48 { frame_control_draw(&mut h, None, vec![]); }
        assert!(rect(&h, "page-settings").is_some());
        assert!(rect(&h, "system-tray").is_none());

        h.app.settings.show_tray_shortcut = true;
        for playing in [false, true] {
            if playing {
                h.media = crate::smtc::NowPlaying { title: "测试曲目".into(), artist: "测试歌手".into(),
                    playing: true, ..Default::default() };
            }
            for skin in [Skin::Classic, Skin::Cream, Skin::GlassLight, Skin::GlassDark, Skin::Fluid] {
                h.app.settings.skin = skin;
                for _ in 0..4 { frame_control_draw(&mut h, None, vec![]); }
                let tray = rect(&h, "system-tray").unwrap_or_else(|| panic!("{dock:?} {skin:?} 未显示托盘按钮"));
                assert!((tray.size()-egui::vec2(26.0,28.0)).length()<0.1);
                for name in ["page-settings", "hold-open", "shelf-add", "header-music"] {
                    if let Some(control) = rect(&h, name) {
                        assert!(!tray.intersects(control), "{dock:?} {skin:?} 托盘和 {name} 的点击区重叠");
                    }
                }
            }
        }
        h.app.settings.show_tray_shortcut = false;
        for _ in 0..3 { frame_control_draw(&mut h, None, vec![]); }
        assert!(rect(&h, "system-tray").is_none());
    }
}

#[cfg(windows)]
#[test]
fn island_hidden_icons_button_opens_through_the_shared_action_and_reports_failure() {
    use crate::wechat::HiddenIconsError;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static OPENS: AtomicUsize = AtomicUsize::new(0);
    fn open() -> Result<(), HiddenIconsError> {
        OPENS.fetch_add(1, Ordering::SeqCst);
        Err(HiddenIconsError::TaskbarUnavailable)
    }

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = H::new();
    h.app.settings.show_tray_shortcut = true;
    h.ctx.data_mut(|data| data.insert_temp(egui::Id::new("windows-hidden-icons-test-action"),
        open as fn() -> Result<(), HiddenIconsError>));
    let id = egui::Id::new(("card", true, "system-tray"));
    for _ in 0..6 { frame_control_draw(&mut h, None, vec![]); }
    assert!(h.ctx.read_response(id).is_none(), "收起时不显示入口");
    h.app.show_page(crate::app::MUSIC_PAGE);
    for _ in 0..48 { frame_control_draw(&mut h, None, vec![]); }
    let pos = h.ctx.read_response(id).expect("展开后应显示托盘按钮").interact_rect.center();
    for pressed in [true, false] {
        frame_control_draw(&mut h, Some(pos), vec![egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
    }

    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let hint = crate::tr!("暂时无法打开托盘，请重试", "Could not open the tray. Try again.");
    loop {
        frame_control_draw(&mut h, Some(pos), vec![]);
        if h.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == hint)) {break;}
        assert!(std::time::Instant::now() < until, "岛上应显示打开失败的提示");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(OPENS.load(Ordering::SeqCst), 1);
}

#[cfg(windows)]
#[test]
fn click_through_settings_can_toggle_interaction_and_save_the_key() {
    use crate::model::Settings;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let mut h = H::new();
    let path = crate::model::config_dir().join("settings.txt");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "pet=0\n").unwrap();
    assert_eq!(Settings::load().mouse_passthrough_key.name(), "Alt");
    std::fs::write(&path, "mouse_passthrough_key=unknown\n").unwrap();
    assert_eq!(Settings::load().mouse_passthrough_key.name(), "Alt");

    h.app.settings_tab = 0;
    h.app.open_settings();
    h.ctx.set_embed_viewports(false);
    let output = std::sync::Arc::new(Mutex::new(None));
    let capture = output.clone();
    let events = std::sync::Arc::new(Mutex::new(Vec::new()));
    let input = events.clone();
    egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
        let id = viewport.ids.this;
        let raw = egui::RawInput {
            viewport_id: id,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 450.0))),
            viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
            events: std::mem::take(&mut *input.lock().unwrap()),
            ..Default::default()
        };
        *capture.lock().unwrap() = Some(ctx.run(raw, |ctx| (viewport.viewport_ui_cb)(ctx)));
    });
    let frame = |h: &mut H| {
        let _ = h.ctx.run(Default::default(), |ctx| h.app.settings_ui(ctx, false));
        output.lock().unwrap().take().unwrap()
    };
    let visible_label = |frame: &egui::FullOutput, text: &str| {
        frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.text() == text
                && shape.clip_rect.contains_rect(t.visual_bounding_rect()) => Some(t.visual_bounding_rect().center()),
            _ => None,
        })
    };
    let label = |frame: &egui::FullOutput, text: &str| {
        visible_label(frame, text).unwrap_or_else(|| panic!("通用设置里找不到 {text}"))
    };
    let click = |h: &mut H, pos| {
        for pressed in [true, false] {
            *events.lock().unwrap() = vec![egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }];
            let _ = frame(h);
        }
        frame(h)
    };
    let toggle = |frame: &egui::FullOutput| {
        let title = label(frame, crate::tr!("鼠标穿透", "Mouse click-through"));
        frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Rect(r) if (r.rect.width() - crate::extras::SETTINGS_SWITCH_W).abs() < 0.5
                && (r.rect.height() - 20.0).abs() < 0.5
                && r.rect.center().x > title.x && (r.rect.center().y - title.y).abs() < 24.0
                && shape.clip_rect.contains_rect(r.rect) => Some(r.rect.center()),
            _ => None,
        }).expect("鼠标穿透开关应出现在通用设置")
    };
    let _ = frame(&mut h);
    let mut general = frame(&mut h);
    for _ in 0..16 {
        let title = crate::tr!("鼠标穿透", "Mouse click-through");
        if visible_label(&general, title).is_some_and(|pos| pos.y < 330.0) { break; }
        *events.lock().unwrap() = vec![
            egui::Event::PointerMoved(egui::pos2(480.0, 300.0)),
            egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -85.0), modifiers: egui::Modifiers::NONE },
        ];
        general = frame(&mut h);
    }
    general = frame(&mut h);
    assert!(h.app.active_mouse_passthrough_key().is_none());
    let enabled = click(&mut h, toggle(&general));
    assert_eq!(h.app.active_mouse_passthrough_key().map(|key| key.name()), Some("Alt"));
    let choices = click(&mut h, label(&enabled, "Alt"));
    let changed = click(&mut h, label(&choices, "Ctrl"));
    assert_eq!(h.app.active_mouse_passthrough_key().map(|key| key.name()), Some("Ctrl"));

    let restarted = App::new(&egui::Context::default(), Options { fetch_lyrics: false, pet_idle: 1e9 });
    assert!(restarted.active_mouse_passthrough_key().is_none());
    assert_eq!(restarted.settings.mouse_passthrough_key.name(), "Ctrl");
    let _ = click(&mut h, toggle(&changed));
    assert!(h.app.active_mouse_passthrough_key().is_none());
}

#[test]
fn interface_language_switches_and_survives_restart() {
    use crate::locale::Language;
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = H::new();
    let path = crate::model::config_dir().join("settings.txt");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "pet=0\n").unwrap();
    assert_eq!(crate::model::Settings::load().language, Language::Chinese);
    std::fs::write(&path, "language=unknown\n").unwrap();
    assert_eq!(crate::model::Settings::load().language, Language::Chinese);

    h.app.alert("待办到时间了", "阅读邮件", crate::app::TODO_PAGE, false);
    let reminder = h.app.history.front().unwrap().clone();
    let external = crate::extras::Alert {
        source: crate::extras::AlertSource::External("test.app".into()),
        ..reminder.clone()
    };
    assert_eq!(reminder.display_title(), "待办到时间了");
    h.app.open_settings();
    h.ctx.set_embed_viewports(false);
    let output = std::sync::Arc::new(Mutex::new(None));
    let capture = output.clone();
    let events = std::sync::Arc::new(Mutex::new(Vec::new()));
    let input = events.clone();
    egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
        let id = viewport.ids.this;
        let raw = egui::RawInput {
            viewport_id: id,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 450.0))),
            viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
            events: std::mem::take(&mut *input.lock().unwrap()),
            ..Default::default()
        };
        *capture.lock().unwrap() = Some(ctx.run(raw, |ctx| (viewport.viewport_ui_cb)(ctx)));
    });
    let frame = |h: &mut H| {
        let _ = h.ctx.run(Default::default(), |ctx| h.app.settings_ui(ctx, false));
        output.lock().unwrap().take().unwrap()
    };
    let label = |frame: &egui::FullOutput, text: &str| {
        frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.text() == text
                && shape.clip_rect.contains_rect(t.visual_bounding_rect()) => Some(t.visual_bounding_rect().center()),
            _ => None,
        })
    };
    let _ = frame(&mut h);
    let chinese = frame(&mut h);
    assert!(label(&chinese, "界面语言").is_some());
    let click = |h: &mut H, pos| {
        for pressed in [true, false] {
            *events.lock().unwrap() = vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE },
            ];
            let _ = frame(h);
        }
        frame(h)
    };
    let english = click(&mut h, label(&chinese, "English").unwrap());
    assert!(label(&english, "Language").is_some());
    assert!(label(&english, "General").is_some());
    assert_eq!(h.app.navigation_page_name(crate::app::MUSIC_PAGE), "Music");
    assert_eq!(reminder.display_title(), "Task Due");
    assert_eq!(reminder.display_body(), "阅读邮件");
    assert_eq!(external.display_title(), "待办到时间了");
    assert_eq!(external.display_body(), "阅读邮件");
    assert_eq!(crate::model::Settings::load().language, Language::English);
    let restarted = App::new(&egui::Context::default(), Options { fetch_lyrics: false, pet_idle: 1e9 });
    assert_eq!(restarted.navigation_page_name(crate::app::MUSIC_PAGE), "Music");

    let chinese = click(&mut h, label(&english, "简体中文").unwrap());
    assert!(label(&chinese, "界面语言").is_some());
    assert_eq!(reminder.display_title(), "待办到时间了");
    assert_eq!(crate::model::Settings::load().language, Language::Chinese);
}

/// 旧版「新邮件提醒」关着的用户：升级后邮箱模块关闭，内部开关恢复为开，不会突然开始收信。
#[test]
fn merged_mail_switch_migrates_old_off_to_module_off(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();h.frame(vec![]);
    h.app.settings.visible_pages[crate::app::MAIL_PAGE]=true;h.app.settings.mail_enabled=false;
    assert!(!h.app.mail_active());
    h.app.migrate_merged_switches();
    assert!(!h.app.settings.visible_pages[crate::app::MAIL_PAGE],"旧的新邮件提醒关闭，迁移为邮箱模块关闭");
    assert!(h.app.settings.mail_enabled,"内部开关恢复为开，以后只由模块开关控制");
    assert!(!h.app.mail_active(),"迁移前后都不收信");
    assert!(crate::model::Settings::load().mail_enabled,"迁移结果要保存");
    h.app.set_page_visible(crate::app::MAIL_PAGE,true);
    assert!(h.app.mail_active(),"重新打开模块即恢复收信，不再需要第二个开关");
}

#[test]
fn merged_quota_switch_migrates_old_off_to_module_off(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();h.frame(vec![]);
    h.app.settings.visible_pages[crate::app::QUOTA_PAGE]=true;h.app.quota.config.enabled=false;
    h.app.migrate_merged_switches();
    assert!(!h.app.settings.visible_pages[crate::app::QUOTA_PAGE]);
    assert!(h.app.quota.config.enabled);
    assert!(!h.app.quota_active());
}

/// 已经开着的用户不受影响。
#[test]
fn merged_switches_keep_enabled_users_unchanged(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();h.frame(vec![]);
    let pages=h.app.settings.visible_pages;
    h.app.settings.mail_enabled=true;h.app.quota.config.enabled=true;
    h.app.migrate_merged_switches();
    assert_eq!(h.app.settings.visible_pages,pages);
    assert!(h.app.settings.mail_enabled && h.app.quota.config.enabled);
}

/// 只剩邮箱一个页面时模块关不掉：保持原来的“页面在、不收信”，不改变行为。
#[test]
fn merged_mail_switch_keeps_last_page_behavior(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();h.frame(vec![]);
    h.app.settings.visible_pages=[false;14];h.app.settings.visible_pages[crate::app::MAIL_PAGE]=true;
    h.app.settings.mail_enabled=false;
    h.app.migrate_merged_switches();
    assert!(h.app.settings.visible_pages[crate::app::MAIL_PAGE]);
    assert!(!h.app.settings.mail_enabled,"关不掉模块时保留旧的内部开关");
    assert!(!h.app.mail_active());
}

/// 旧的分页序号（岛上入口、更新提示等按序号跳转）仍能打开合并后的页面，每个序号只属于一个侧栏项。
#[test]
fn settings_old_tab_numbers_open_merged_pages(){
    use crate::extras::settings_tab_group_for_tests as group;
    assert_eq!(group(2),"专注与健康");assert_eq!(group(3),"专注与健康");
    assert_eq!(group(4),"待办与置物");assert_eq!(group(5),"待办与置物");
    assert_eq!(group(6),"消息提醒");assert_eq!(group(7),"邮箱");assert_eq!(group(8),"日程");
    assert_eq!(group(0),"通用");assert_eq!(group(13),"外观");assert_eq!(group(14),"位置");
    assert_eq!(group(10),"页面管理");assert_eq!(group(9),"关于");
}

/// 每个分页都能正常绘制（含功能关闭时的提示），不会因为挪动布局而崩溃。
#[test]
fn settings_every_tab_renders_with_modules_on_and_off(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    for on in [true,false] {
        let mut h=H::new();h.app.open_settings();h.ctx.set_embed_viewports(true);
        if !on {for page in 0..crate::app::PAGE_NAMES.len() {if page!=crate::app::MUSIC_PAGE {h.app.settings.visible_pages[page]=false;}}}
        if on {h.app.set_page_visible(crate::app::PERFORMANCE_PAGE,true);}
        for tab in (0..=16).chain([19,20,21]) {
            h.app.settings_tab=tab;
            for _ in 0..2 {let _=h.ctx.run(egui::RawInput::default(),|ctx|h.app.settings_ui(ctx,false));}
            assert_eq!(h.app.settings_tab,tab,"绘制分页 {tab} 不应自行跳转");
        }
    }
}

/// 设置窗口拉到最小（600×450）时，侧栏 15 项都在可见区内，「关于」不会被挤出去。
#[test]
fn settings_sidebar_keeps_about_visible_at_minimum_height(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    let mut h=H::new();h.app.open_settings();h.ctx.set_embed_viewports(false);
    let output=std::sync::Arc::new(Mutex::new(None));let capture=output.clone();
    egui::Context::set_immediate_viewport_renderer(move|ctx,mut viewport|{
        let id=viewport.ids.this;
        let raw=egui::RawInput{viewport_id:id,screen_rect:Some(Rect::from_min_size(Pos2::ZERO,egui::vec2(600.0,450.0))),
            viewports:std::iter::once((id,egui::ViewportInfo::default())).collect(),..Default::default()};
        *capture.lock().unwrap()=Some(ctx.run(raw,|ctx|(viewport.viewport_ui_cb)(ctx)));
    });
    for _ in 0..3 {let _=h.ctx.run(Default::default(),|ctx|h.app.settings_ui(ctx,false));}
    let frame=output.lock().unwrap().take().unwrap();
    for label in ["通用","天气","关于"] {
        let rect=frame.shapes.iter().find_map(|s|match &s.shape{egui::Shape::Text(t) if t.galley.text()==label && t.pos.x<180.0=>Some(t.visual_bounding_rect()),_=>None})
            .unwrap_or_else(||panic!("侧栏缺少 {label}"));
        assert!(rect.bottom()<=450.0,"{label} 超出窗口底部：{rect:?}");
    }
}

