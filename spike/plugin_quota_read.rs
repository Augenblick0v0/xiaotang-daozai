//! 仅共享用户逐个授权的宿主额度快照。

use super::*;

#[derive(PartialEq)]
pub(super) struct Share {
    pub(super) id: String,
    pub(super) name: String,
    value: Value,
}

impl Share {
    fn from_account(account: &crate::quota::Account, state: &crate::quota_ui::State, active: bool) -> Self {
        let row = state.rows.get(&account.id);
        let snapshot = row.and_then(|row| row.as_ref().ok());
        let reason = if !active || !account.enabled { Some("paused") }
            else if row.is_some_and(|row| row.is_err()) { Some("unavailable") }
            else if snapshot.is_none() { Some("pending") }
            else if state.stale.contains_key(&account.id) { Some("stale") }
            else { None };
        let name = if account.alias.trim().is_empty() { account.provider.display_name() }
            else { account.alias.as_str() }.chars().take(80).collect::<String>();
        let safe_snapshot = snapshot.map(|snapshot| {
            let mut value = json!({
                "plan": snapshot.plan.chars().take(80).collect::<String>(),
                "windows": snapshot.windows.iter().take(32).collect::<Vec<_>>(),
                "extra": snapshot.extra.iter().take(32).collect::<Vec<_>>(),
                "at": snapshot.at,
                "relay": snapshot.relay.as_ref().map(|relay| json!({
                    "amounts": relay.amounts.iter().take(32).collect::<Vec<_>>(),
                    "expiresAt": relay.expires_at,
                })),
            });
            if let Some(details) = snapshot.antigravity.as_ref().filter(|details| !details.groups.is_empty()) {
                let groups: Vec<_> = details.groups.iter().scan(32, |budget, group| {
                    if *budget == 0 { return None; }
                    let count = group.windows.len().min(*budget);
                    *budget -= count;
                    Some(json!({"id": group.id, "name": group.name, "windows": &group.windows[..count]}))
                }).collect();
                value["groups"] = json!(groups);
            }
            value
        });
        let value = json!({
            "name": name, "provider": account.provider.name(), "snapshot": safe_snapshot,
            "stale": reason.is_some(), "reason": reason,
        });
        Self { id: account.id.clone(), name, value }
    }
}

impl LocalPlugins {
    pub(crate) fn update_quota_shares(&mut self, state: &crate::quota_ui::State, active: bool) {
        if self.quota_shares_updated.is_some_and(|(at, was_active)| was_active == active && at.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.quota_shares_updated = Some((Instant::now(), active));
        if !self.records.values().any(|record| record.package.as_ref()
            .is_some_and(|package| package.manifest.has_capability("quota.read")))
        {
            self.quota_accounts.clear();
            return;
        }
        let shares: Vec<_> = state.config.accounts.iter().map(|account| Share::from_account(account, state, active)).collect();
        if shares != self.quota_accounts {
            self.next.retain(|id, _| self.records.get(id).is_none_or(|record| record.quota_accounts.is_empty()));
            self.quota_accounts = shares;
        }
    }

    pub(super) fn shared_quota(&self, record: &Record) -> Option<Vec<Value>> {
        record.package.as_ref()?.manifest.has_capability("quota.read").then(|| {
            self.quota_accounts.iter().filter(|share| record.quota_accounts.contains(&share.id))
                .map(|share| share.value.clone()).collect()
        })
    }

    pub(super) fn set_quota_share(&mut self, plugin: &str, account: &str, allow: bool) -> Result<()> {
        let mut record = self.installed(plugin)?;
        if !record.package.as_ref().unwrap().manifest.has_capability("quota.read")
            || allow && !self.quota_accounts.iter().any(|share| share.id == account)
        {
            return Err(fail("请核对插件能力与 AI 额度账号"));
        }
        let changed = if allow { record.quota_accounts.insert(account.to_owned()) }
            else { record.quota_accounts.remove(account) };
        if changed {
            self.put(plugin, record)?;
            self.forget_view(plugin);
        }
        Ok(())
    }

    pub(crate) fn revoke_removed_quota_account(&mut self, account: &str) {
        self.quota_accounts.retain(|share| share.id != account);
        let grants: Vec<_> = self.records.iter().filter(|(_, record)| record.quota_accounts.contains(account))
            .map(|(id, _)| id.clone()).collect();
        for plugin in grants {
            if let Err(error) = self.set_quota_share(&plugin, account, false) {
                self.notice = error.to_string();
            }
        }
    }
}

#[cfg(test)]
#[test]
fn quota_share_contains_only_safe_snapshot_fields_when_paused() {
    use crate::quota::{Account, Provider, Snapshot};
    let account = Account { id: "internal-id".into(), provider: Provider::NewApi, alias: "自己的账号".into(),
        source: "private-path".into(), slot: Some("internal-slot".into()), enabled: true, pinned: false };
    let mut state = crate::quota_ui::State::default();
    state.rows.insert(account.id.clone(), Ok(Snapshot { at: 42, plan: "测试套餐".into(), ..Default::default() }));
    state.stale.insert(account.id.clone(), "private failure detail".into());
    let share = Share::from_account(&account, &state, false);
    assert_eq!(share.value, json!({
        "name":"自己的账号","provider":"New API","stale":true,"reason":"paused",
        "snapshot":{"plan":"测试套餐","windows":[],"extra":[],"at":42,"relay":null}
    }));
}

#[cfg(test)]
#[test]
fn quota_share_exposes_antigravity_groups_with_window_states() {
    use crate::quota::{
        antigravity::{Details, UsageGroup, UsageWindow},
        Account, Provider, Snapshot,
    };
    let account = Account { provider: Provider::Antigravity, id: "internal-id".into(), enabled: true,
        alias: String::new(), source: "private-path".into(), slot: None, pinned: false };
    let window = UsageWindow { id: "3p-5h".into(), label: "Claude 5 小时".into(), seconds: Some(18_000),
        reset: Some(1_900_000_000), remaining_pct: None, remaining_amount: None, disabled: true };
    let mut state = crate::quota_ui::State::default();
    state.rows.insert(account.id.clone(), Ok(Snapshot {
        antigravity: Some(Details { groups: vec![UsageGroup { id: Some("third_party".into()),
            name: Some("Claude models".into()), windows: vec![window] }], ..Default::default() }),
        ..Default::default()
    }));
    let share = Share::from_account(&account, &state, true);
    assert_eq!(share.value["snapshot"]["groups"][0], json!({
        "id":"third_party", "name":"Claude models", "windows":[{
            "id":"3p-5h", "label":"Claude 5 小时", "seconds":18000, "reset":1900000000,
            "remaining_pct":null, "remaining_amount":null, "disabled":true
        }]
    }));
}
