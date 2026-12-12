use std::collections::HashSet;

use super::{agent, calendar_data, discover_collections, ical_lines, report_resource_refs, report_status_error, Config, DavClient, Failure};

/// 来自 CalDAV 的只读记录。截止时间独立于本机待办提醒。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub title: String,
    pub due: Option<String>,
    pub completed: bool,
}

pub struct TaskBatch {
    pub tasks: Vec<Task>,
    pub warning: String,
    pub partial: bool,
}

const CALDAV: &str = "urn:ietf:params:xml:ns:caldav";
const QUERY: &str = r#"<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
<d:prop><c:calendar-data/></d:prop>
<c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VTODO"/></c:comp-filter></c:filter>
</c:calendar-query>"#;

pub(super) fn fetch(config: &Config, password: &str) -> Result<TaskBatch, Failure> {
    let agent = agent()?;
    let mut client = DavClient::new(&agent, config, password)?;
    let (collections, discovery) = discover_collections(&mut client, task_collections, crate::tr!(
        "此 CalDAV 账号未找到支持待办的清单",
        "No task lists were found for this CalDAV account"
    ))?;
    let mut tasks = Vec::new();
    let mut seen = HashSet::new();
    let mut first_error = None;
    let mut failed = discovery.failed;
    let mut invalid = 0;
    let mut read = 0;

    for collection in &collections {
        match read_collection(&mut client, collection) {
            Ok((xml, partial)) => {
                read += 1;
                failed += usize::from(partial);
                for data in calendar_data(&xml) {
                    invalid += append_tasks(&data, &mut seen, &mut tasks);
                }
            }
            Err(error) => {
                failed += 1;
                first_error.get_or_insert(error);
            }
        }
    }
    if read == 0 {
        return Err(first_error.unwrap());
    }
    let mut issues = Vec::new();
    if failed > 0 {
        issues.push(crate::tr!("{} 处读取失败", "Reads failed: {}"; failed));
    }
    if invalid > 0 {
        issues.push(crate::tr!("{} 条待办无法解析", "Unreadable tasks: {}"; invalid));
    }
    if discovery.limited {
        issues.push(crate::tr!("清单数量超过读取上限", "Task list limit reached").to_owned());
    }
    let warning = issues.join("；");
    if invalid > 0 && tasks.is_empty() {
        return Err(Failure::text(warning));
    }
    tasks.sort_by(|a, b| a.completed.cmp(&b.completed)
        .then_with(|| a.due.is_none().cmp(&b.due.is_none()))
        .then_with(|| a.due.cmp(&b.due)));
    Ok(TaskBatch { tasks, warning, partial: failed > 0 || invalid > 0 || discovery.limited })
}

fn task_collections(xml: &str, base: &str) -> Vec<String> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return Vec::new(); };
    let Ok(base) = url::Url::parse(base) else { return Vec::new(); };
    doc.root_element().children().filter(|node| node.has_tag_name(("DAV:", "response"))).filter_map(|response| {
        let successful_props = response.children().filter(|node| node.has_tag_name(("DAV:", "propstat")))
            .filter(|propstat| propstat.children().find(|node| node.has_tag_name(("DAV:", "status")))
                .and_then(|node| node.text()).and_then(|status| status.split_whitespace().nth(1))
                .is_none_or(|code| code.starts_with('2')))
            .flat_map(|propstat| propstat.children().filter(|node| node.has_tag_name(("DAV:", "prop"))))
            .flat_map(|prop| prop.children());
        let props: Vec<_> = response.children().chain(successful_props).collect();
        let is_calendar = props.iter().any(|node| node.has_tag_name(("DAV:", "resourcetype"))
            && node.children().any(|kind| kind.has_tag_name((CALDAV, "calendar"))));
        // 属性缺省时允许所有组件。有明确列表时只查询支持 VTODO 的清单。
        let supports_tasks = props.iter().find(|node| node.has_tag_name((CALDAV, "supported-calendar-component-set")))
            .is_none_or(|set| set.children().any(|component| component.has_tag_name((CALDAV, "comp"))
                && component.attribute("name").is_some_and(|name| name.eq_ignore_ascii_case("VTODO"))));
        if !is_calendar || !supports_tasks { return None; }
        let href = response.children().find(|node| node.has_tag_name(("DAV:", "href")))?.text()?.trim();
        base.join(href).ok().map(|url| url.to_string())
    }).collect()
}

fn read_collection(client: &mut DavClient<'_>, collection: &str) -> Result<(String, bool), Failure> {
    let provider = client.cfg.provider;
    let (mut xml, url) = client.read("REPORT", collection, "1", QUERY)?;
    if calendar_data(&xml).iter().all(|body| body.trim().is_empty()) {
        if let Some(code @ (401 | 403)) = report_status_error(&xml) {
            return Err(Failure::dav_resource(provider, code));
        }
        let refs = report_resource_refs(&xml, &url)?;
        if !refs.is_empty() {
            let body = format!(r#"<c:calendar-multiget xmlns:d="DAV:" xmlns:c="{CALDAV}"><d:prop><c:calendar-data/></d:prop>{refs}</c:calendar-multiget>"#);
            xml = client.read("REPORT", &url, "1", &body)?.0;
            if calendar_data(&xml).iter().all(|body| body.trim().is_empty()) && report_status_error(&xml).is_none() {
                return Err(Failure::text(crate::tr!("服务器未返回待办内容", "The server returned no task content")));
            }
        }
    }
    let error = report_status_error(&xml);
    if let Some(code) = error {
        if calendar_data(&xml).iter().all(|body| body.trim().is_empty()) {
            return Err(Failure::dav_resource(provider, code));
        }
    }
    Ok((xml, error.is_some()))
}

fn append_tasks(data: &str, seen: &mut HashSet<(String, String)>, tasks: &mut Vec<Task>) -> usize {
    let lines = ical_lines(data);
    let mut started = false;
    let mut nested = 0usize;
    let mut fields = Vec::new();
    let mut invalid = 0;
    for line in &lines {
        match line.as_str() {
            "BEGIN:VTODO" => { started = true; nested = 0; fields.clear(); }
            "END:VTODO" if started => {
                started = false;
                let value = |name| fields.iter().find(|(key, _, _)| *key == name).map(|(_, _, value)| *value);
                if value("STATUS") == Some("CANCELLED") { continue; }
                let Some(uid) = value("UID").filter(|uid| !uid.is_empty()) else { invalid += 1; continue; };
                if !seen.insert((uid.to_owned(), value("RECURRENCE-ID").unwrap_or("").to_owned())) { continue; }
                let title = value("SUMMARY").map(crate::mail::ics_text).filter(|title| !title.is_empty())
                    .unwrap_or_else(|| crate::tr!("未命名待办", "Untitled task").to_owned());
                let due = fields.iter().find(|(key, _, _)| *key == "DUE").and_then(|(_, tz, due)| {
                    if due.len() == 8 {
                        return chrono::NaiveDate::parse_from_str(due, "%Y%m%d").ok().map(|date| date.to_string());
                    }
                    crate::mail::ics_datetime(due, *tz).map(|at| at.format("%Y-%m-%d %H:%M").to_string())
                });
                let completed = value("STATUS") == Some("COMPLETED") || value("COMPLETED").is_some()
                    || value("PERCENT-COMPLETE") == Some("100");
                tasks.push(Task { title, due, completed });
            }
            _ if started && line.starts_with("BEGIN:") => nested += 1,
            _ if started && line.starts_with("END:") => nested = nested.saturating_sub(1),
            _ if started && nested == 0 => {
                if let Some((head, value)) = line.split_once(':') {
                    let mut parts = head.split(';');
                    let key = parts.next().unwrap_or("");
                    let tz = parts.find_map(|part| part.strip_prefix("TZID=").map(|zone| zone.trim_matches('"')));
                    fields.push((key, tz, value.trim()));
                }
            }
            _ => {}
        }
    }
    invalid + usize::from(started)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::{compatibility_tests::read_request, Provider};
    use std::{io::Write, net::TcpListener, time::{Duration, Instant}};

    #[test]
    fn caldav_tasks_discover_task_collections_and_read_without_a_date_filter() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}/dav/", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let root = r#"<d:response><d:href>/dav/</d:href><d:propstat><d:prop>
                <c:calendar-home-set><d:href>/home/</d:href></c:calendar-home-set></d:prop>
                <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#;
            let collection = |href, component| format!(r#"<d:response><d:href>{href}</d:href><d:propstat><d:prop>
                <d:resourcetype><d:collection/><c:calendar/></d:resourcetype>
                <c:supported-calendar-component-set><c:comp name="{component}"/></c:supported-calendar-component-set>
                </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#);
            let home = collection("/home/events/", "VEVENT") + &collection("/home/tasks/", "VTODO");
            let refs = r#"<d:response><d:href>/home/tasks/sample.ics</d:href><d:status>HTTP/1.1 200 OK</d:status></d:response>"#;
            let report = format!(r#"<d:response><d:href>/home/tasks/sample.ics</d:href><d:propstat><d:prop>
                <c:calendar-data><![CDATA[BEGIN:VCALENDAR
BEGIN:VTODO
UID:recorder
SUMMARY:整理素材\,报名表
BEGIN:VALARM
SUMMARY:忽略闹钟内容
END:VALARM
END:VTODO
BEGIN:VTODO
UID:sent
SUMMARY:已提交
DUE;VALUE=DATE:20261211
STATUS:COMPLETED
END:VTODO
BEGIN:VTODO
UID:withdrawn
SUMMARY:已取消事项
STATUS:CANCELLED
END:VTODO
END:VCALENDAR]]></c:calendar-data>
                </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#);
            let steps = [
                ("PROPFIND /dav/", root),
                ("PROPFIND /home/", &home),
                ("REPORT /home/tasks/", refs),
                ("REPORT /home/tasks/", &report),
            ];
            for (index, (request_line, response)) in steps.into_iter().enumerate() {
                let deadline = Instant::now() + Duration::from_secs(3);
                let mut socket = loop {
                    if let Ok((socket, _)) = listener.accept() { break socket; }
                    assert!(Instant::now() < deadline, "未收到 {request_line}");
                    std::thread::sleep(Duration::from_millis(2));
                };
                let request = read_request(&mut socket);
                assert!(request.starts_with(request_line), "{} != {request_line}", request.lines().next().unwrap());
                if index == 2 {
                    assert!(request.contains("name=\"VTODO\""));
                    assert!(!request.contains("time-range"));
                }
                if index == 3 { assert!(request.contains("<d:href>/home/tasks/sample.ics</d:href>")); }
                let body = format!(r#"<d:multistatus xmlns:d="DAV:" xmlns:c="{CALDAV}">{response}</d:multistatus>"#);
                write!(socket, "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let config = Config { provider: Provider::Custom, username: "mock-account".into(),
            href: Some(format!("{base}events/")), server: Some(base) };
        let service = crate::calendar::Service::start();
        service.test_tasks(1, config.clone(), "mock-password".into());
        let event = service.ev.recv_timeout(Duration::from_secs(5)).unwrap();
        worker.join().unwrap();
        let crate::calendar::Event::TasksTested { id: 1, config: tested, result } = event else { panic!("未返回待办连接结果"); };
        assert_eq!(tested, config);
        let batch = result.unwrap();
        assert!(batch.warning.is_empty());
        assert_eq!(batch.tasks, [
            Task { title: "整理素材,报名表".into(), due: None, completed: false },
            Task { title: "已提交".into(), due: Some("2026-12-11".into()), completed: true },
        ]);
    }

    #[test]
    fn caldav_tasks_handle_missing_capability_and_ignore_explicit_event_lists() {
        let xml = r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
            <d:response><d:href>/unknown/</d:href><d:propstat><d:prop>
                <d:resourcetype><c:calendar/></d:resourcetype>
            </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
            <d:propstat><d:prop><c:supported-calendar-component-set/></d:prop>
            <d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>
            <d:response><d:href>/events/</d:href><d:propstat><d:prop>
                <d:resourcetype><c:calendar/></d:resourcetype>
                <c:supported-calendar-component-set><c:comp name="VEVENT"/></c:supported-calendar-component-set>
            </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
        </d:multistatus>"#;
        assert_eq!(task_collections(xml, "https://example.invalid/dav/"), ["https://example.invalid/unknown/"]);
    }
}
