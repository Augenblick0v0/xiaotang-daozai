//! 将 Windows 凭据项的变更与本地授权记录一起提交。
use super::*;
use source_https::{Network, delete_secret, load_secret, save_secret, secret_key};

pub(super) type Changes = BTreeMap<String, Option<String>>;

pub(super) fn cleared(network: Option<&Network>) -> Changes {
    network.into_iter().flat_map(Network::credential_slots)
        .map(|(slot, _)| (slot.to_owned(), None)).collect()
}

pub(super) fn cleared_record(record: &Record) -> Changes {
    let mut changes = cleared(record.network());
    if matches!(record.source_grant, Some(SourceGrant::LoopbackActions { bearer: true, .. })) {
        changes.insert(source_write::SECRET_SLOT.to_owned(), None);
    }
    changes
}

fn write(key: &str, value: Option<&str>) -> std::io::Result<()> {
    match value {
        Some(value) => save_secret(key, value),
        None => delete_secret(key),
    }
}

pub(super) fn with_changes(id: &str, changes: &Changes, commit: impl FnOnce() -> Result<()>) -> Result<()> {
    let mut previous = Vec::new();
    let result = (|| {
        for (slot, value) in changes {
            let key = secret_key(id, slot);
            let old = load_secret(&key)?;
            if old != *value {
                write(&key, value.as_deref())?;
                previous.push((key, old));
            }
        }
        commit()
    })();
    if let Err(error) = result {
        let mut restore_error = None;
        for (key, value) in previous.into_iter().rev() {
            if let Err(err) = write(&key, value.as_deref()) {
                restore_error = Some(err);
            }
        }
        if let Some(err) = restore_error {
            return Err(fail(&format!("{error}。恢复原凭据时出错：{err}")));
        }
        return Err(error);
    }
    Ok(())
}

impl LocalPlugins {
    pub(super) fn set_source_grant(&mut self, id: &str, grant: Option<SourceGrant>) -> Result<()> {
        self.set_source_secrets(id, grant, Changes::new())
    }

    #[cfg(test)]
    pub(super) fn set_source_grant_with_secret(&mut self, id: &str, grant: Option<SourceGrant>, secret: Option<&str>) -> Result<()> {
        let changes = secret.into_iter().map(|value| (String::new(), Some(value.to_owned()))).collect();
        self.set_source_secrets(id, grant, changes)
    }

    pub(super) fn set_source_secrets(&mut self, id: &str, grant: Option<SourceGrant>, mut changes: Changes) -> Result<()> {
        let mut record = self.installed(id)?;
        let kind = record.source_kind().ok_or_else(|| fail("此插件未声明数据源"))?;
        if grant.as_ref().is_some_and(|grant| grant.kind() != kind) {
            return Err(fail("数据源类型与插件申请不一致"));
        }
        let scope_changed = record.source_grant != grant;
        if grant.is_none() {
            changes = cleared_record(&record);
        } else if let Some(SourceGrant::LoopbackActions { url, sources, bearer }) = &grant {
            let manifest = &record.package.as_ref().unwrap().manifest;
            if sources != &manifest.write_sources || *bearer != manifest.loopback_bearer || source_read::loopback_url(url).is_none() {
                return Err(fail("本机动作授权与插件声明不一致"));
            }
            if *bearer {
                if changes.len() != 1 || !changes.get(source_write::SECRET_SLOT).and_then(Option::as_deref)
                    .is_some_and(source_write::valid_token)
                {
                    return Err(fail("请输入有效的本机配对凭据"));
                }
            } else if !changes.is_empty() {
                return Err(fail("此本机动作未声明凭据"));
            }
        } else if kind == SourceKind::Https {
            let network = record.network().filter(|network| network.accepts(grant.as_ref().unwrap()))
                .ok_or_else(|| fail("授权范围与插件的 HTTPS 数据源声明不一致"))?;
            if network.credential.is_some() && changes.get("").and_then(Option::as_ref).is_none() {
                let same_destination = matches!(&grant, Some(SourceGrant::Https { url } | SourceGrant::HttpsPost { url })
                    if network.same_user_destination(record.source_grant(), url));
                if !same_destination || changes.contains_key("") || load_secret(id)?.is_none() {
                    return Err(fail("请输入数据源密钥"));
                }
            }
            for (slot, value) in &changes {
                let (_, credential) = network.credential_slots().find(|(name, _)| *name == slot.as_str())
                    .ok_or_else(|| fail("此插件未声明该数据源凭据"))?;
                if let Some(value) = value {
                    credential.header_value(value)?;
                }
            }
            if record.source_grant().is_none() {
                // 首次授权以本次填写为准，防止意外继承凭据管理器中的残留值。
                for (slot, _) in network.credential_slots() {
                    changes.entry(slot.to_owned()).or_insert(None);
                }
            }
        } else if !changes.is_empty() {
            return Err(fail("此数据源不支持网络凭据"));
        }
        with_changes(id, &changes, || {
            if scope_changed {
                record.source_grant = grant;
                self.put(id, record)?;
            }
            Ok(())
        })?;
        if scope_changed {
            self.forget_view(id);
        } else if !changes.is_empty() {
            let previous = self.source_fetch.remove(id);
            self.forget_view(id);
            if let (Some(mut fetch), Some(network)) = (previous, self.records[id].network()) {
                fetch.invalidate_credentials(network, changes.keys().map(String::as_str));
                self.source_fetch.insert(id.to_owned(), fetch);
            }
        }
        Ok(())
    }

    pub(super) fn put_source_update(&mut self, id: &str, mut record: Record) -> Result<()> {
        let previous_record = self.records.get(id);
        let previous = previous_record.and_then(Record::network);
        let same_scope = match (previous, record.network()) {
            (Some(before), Some(after)) => before.same_authorization(after),
            (None, None) => true,
            _ => false,
        };
        if !same_scope || record.source_grant().is_none() {
            record.source_grant = None;
            let changes = previous_record.map(cleared_record).unwrap_or_default();
            return with_changes(id, &changes, || self.put(id, record));
        }
        self.put(id, record)
    }
}
