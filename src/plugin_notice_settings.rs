use crate::app::App;
use crate::extras::{settings_card, settings_control_row, settings_hint, settings_label};
use crate::plugin_notice::{Bridge, Decision, Event};
use eframe::egui;

#[derive(Default)]
pub(crate) struct NoticeHost {
    bridge: Option<Bridge>,
    source_id: String,
    source_name: String,
    message: String,
    screen_locked: bool,
}

impl App {
    pub fn start_plugin_notices(&mut self, ctx: &egui::Context) {
        match Bridge::start(&crate::model::config_dir(), ctx.clone()) {
            Ok(bridge) => {
                bridge.display(
                    self.settings.notifications,
                    self.settings.notification_preview,
                );
                self.plugin_notice_host.bridge = Some(bridge);
            }
            Err(error) => self.plugin_notice_host.message = error,
        }
    }

    pub fn poll_plugin_notices(&mut self) {
        if let Some(bridge) = self
            .plugin_notice_host
            .bridge
            .as_ref()
            .filter(|bridge| !bridge.sources().is_empty())
        {
            bridge.display(
                self.settings.notifications,
                self.settings.notification_preview && !self.plugin_notice_host.screen_locked,
            );
            for event in bridge.drain() {
                self.receive_plugin_notice(event);
            }
        }
    }

    pub fn request_plugin_notice_open(&mut self, source: &str, id: &str, session: &str) {
        if !self.settings.notifications {
            return;
        }
        let sent = self
            .plugin_notice_host
            .bridge
            .as_ref()
            .is_some_and(|bridge| bridge.open_session(source, id, session).is_ok());
        if !sent {
            self.receive_plugin_notice(Event::Opened {
                source: source.to_owned(),
                id: id.to_owned(),
                ok: false,
            });
        }
    }

    pub(crate) fn set_plugin_notice_screen_locked(&mut self, locked: bool) {
        if self.plugin_notice_host.screen_locked == locked {
            return;
        }
        self.plugin_notice_host.screen_locked = locked;
        if let Some(bridge) = &self.plugin_notice_host.bridge {
            bridge.display(self.settings.notifications, self.settings.notification_preview && !locked);
        }
    }

    pub(crate) fn submit_plugin_notice_decision(&mut self, source: &str, id: &str, decision: Decision) -> bool {
        self.settings.notifications && self.settings.notification_preview
            && !self.plugin_notice_host.screen_locked
            && self.plugin_notice_host.bridge.as_ref().is_some_and(|bridge| bridge.decide(source, id, decision))
    }

    pub(crate) fn plugin_notice_settings(&mut self, ui: &mut egui::Ui) {
        let host = &mut self.plugin_notice_host;
        settings_label(ui, crate::tr!("本机通知来源", "Local notification sources"));
        let mut revoke = None;
        settings_card(ui, |ui| {
            let Some(bridge) = &mut host.bridge else {
                settings_hint(
                    ui,
                    if host.message.is_empty() {
                        crate::tr!("本机接入尚未启动", "Local connection has not started")
                    } else {
                        &host.message
                    },
                );
                return;
            };
            settings_hint(
                ui,
                crate::tr!(
                    "接入端可更新状态并接收你在岛上确认的操作。显示通知正文后，可处理接入端发来的审批和提问。",
                    "Connected apps can update their status and receive actions you confirm on the island. Enable notification previews to handle approval requests and questions."
                ),
            );
            for source in bridge.sources() {
                ui.push_id(&source.id, |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(crate::tr!("撤销授权", "Revoke access")).clicked() {
                            revoke = Some(source.id.clone());
                        }
                        if ui.button(crate::tr!("复制凭据路径", "Copy credentials path")).clicked() {
                            let path = bridge.connection_file(&source.id);
                            ui.ctx().copy_text(path.to_string_lossy().into_owned());
                            host.message = crate::tr!("已复制凭据文件路径", "Credentials path copied").into();
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(&source.name).truncate())
                                .on_hover_text(&source.id);
                        });
                    });
                });
                ui.separator();
            }
            settings_control_row(ui, crate::tr!("来源 ID", "Source ID"), 104.0, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut host.source_id)
                        .char_limit(64)
                        .hint_text(crate::tr!("由接入端提供，例如 author.tool", "Source ID, e.g. author.tool")),
                )
            });
            settings_control_row(ui, crate::tr!("显示名称", "Display name"), 104.0, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut host.source_name)
                        .char_limit(40)
                        .hint_text(crate::tr!("显示在岛上提醒中", "Name shown in island notifications")),
                )
            });
            let ready = !host.source_id.trim().is_empty() && !host.source_name.trim().is_empty();
            if ui
                .add_enabled(ready, egui::Button::new(crate::tr!("授权来源", "Authorize source")))
                .clicked()
            {
                host.message =
                    match bridge.authorize(host.source_id.trim(), host.source_name.trim()) {
                        Ok(()) => {
                            host.source_id.clear();
                            host.source_name.clear();
                            crate::tr!("已授权。将凭据文件路径交给接入端。", "Access granted. Share the credentials file path with the connected app.").into()
                        }
                        Err(error) => error,
                    };
            }
            if let Some(id) = revoke.take() {
                host.message = match bridge.revoke(&id) {
                    Ok(()) => {
                        revoke = Some(id);
                        crate::tr!("已撤销授权", "Access revoked").into()
                    }
                    Err(error) => error,
                };
            }
            if !host.message.is_empty() {
                settings_hint(ui, &host.message);
            }
        });
        if let Some(id) = revoke {
            self.remove_plugin_notice_source(&id);
        }
        if let Some(bridge) = &self.plugin_notice_host.bridge {
            bridge.display(
                self.settings.notifications,
                self.settings.notification_preview && !self.plugin_notice_host.screen_locked,
            );
        }
    }
}
