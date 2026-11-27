use std::collections::BTreeSet;

use plugin_toolkit::prelude::*;
use plugin_toolkit::serde_json::Value;

use crate::api::{FoundComic, Mylar};

const HAVE: &[&str] = &["Downloaded", "Archived"];

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// ComicVine volume id, which Mylar uses as the series' ComicID.
    pub comic_id: String,
    pub name: Option<String>,
    pub year: Option<String>,
    pub publisher: Option<String>,
    pub issue_count: Option<u32>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchReport {
    pub name: String,
    pub query: String,
    pub candidates: Vec<Candidate>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedIssue {
    pub issue_id: String,
    pub issue_number: Option<String>,
    pub previous_status: Option<String>,
    /// Mylar marked the issue Wanted and a search was requested.
    pub search_requested: bool,
    pub error: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddRow {
    pub comic_id: String,
    /// Already on the watchlist, so not added again.
    pub skipped: bool,
    pub added: bool,
    pub series: Option<String>,
    pub issues: Vec<QueuedIssue>,
    pub error: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddReport {
    pub name: String,
    pub dry_run: bool,
    pub want: bool,
    pub added: usize,
    pub skipped: usize,
    pub queued: usize,
    pub failed: usize,
    pub series: Vec<AddRow>,
}

fn text(v: &Option<Value>) -> Option<String> {
    match v.as_ref()? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn candidate(c: FoundComic) -> Option<Candidate> {
    Some(Candidate {
        comic_id: text(&c.comicid)?,
        issue_count: text(&c.issues).and_then(|n| n.parse().ok()),
        year: text(&c.comicyear),
        name: c.name,
        publisher: c.publisher,
    })
}

pub async fn search(name: &str, m: &Mylar, query: &str) -> Result<SearchReport> {
    let query = query.trim();
    if query.is_empty() {
        bail!("query is empty");
    }
    let found = m.find_comic(query).await?;
    Ok(SearchReport {
        name: name.to_string(),
        query: query.to_string(),
        candidates: found.into_iter().filter_map(candidate).collect(),
    })
}

/// Accepts a bare ComicVine id or the `4050-` volume form ComicVine URLs carry.
pub fn comic_ids(ids: &[String]) -> Result<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in ids.iter().flat_map(|s| s.split(',')) {
        let id = raw.trim();
        if id.is_empty() {
            continue;
        }
        let id = id.strip_prefix("4050-").unwrap_or(id);
        if !id.bytes().all(|b| b.is_ascii_digit()) {
            bail!("'{raw}' is not a ComicVine volume id");
        }
        if seen.insert(id.to_string()) {
            out.push(id.to_string());
        }
    }
    if out.is_empty() {
        bail!("give at least one ComicVine id");
    }
    Ok(out)
}

async fn want_issues(m: &Mylar, comic_id: &str, row: &mut AddRow) -> Result<()> {
    let comic = m.comic(comic_id).await?;
    row.series = comic.comic.first().and_then(|c| c.name.clone());
    for i in comic.issues {
        let Some(issue_id) = i.id.clone() else {
            continue;
        };
        let status = i.status.as_deref().map(str::trim);
        if status.is_some_and(|s| HAVE.contains(&s)) {
            continue;
        }
        let result = m.queue_issue(&issue_id).await;
        row.issues.push(QueuedIssue {
            issue_id,
            issue_number: i.number,
            previous_status: status.map(str::to_string),
            search_requested: result.is_ok(),
            error: result.err().map(|e| format!("{e:#}")),
        });
    }
    if row.issues.is_empty() {
        bail!(
            "added, but Mylar lists no issues to want yet; queue them with mylar3.issue.queue once \
             its ComicVine refresh finishes"
        );
    }
    Ok(())
}

pub async fn add(
    name: &str,
    m: &Mylar,
    ids: &[String],
    want: bool,
    execute: bool,
) -> Result<AddReport> {
    let ids = comic_ids(ids)?;
    let on_list: BTreeSet<String> = m.index().await?.into_iter().filter_map(|s| s.id).collect();
    let mut rows = Vec::new();
    for id in ids {
        let mut row = AddRow {
            skipped: on_list.contains(&id),
            comic_id: id,
            added: false,
            series: None,
            issues: Vec::new(),
            error: None,
        };
        if !row.skipped && execute {
            match m.add_comic(&row.comic_id).await {
                Ok(()) => {
                    row.added = true;
                    if want {
                        let id = row.comic_id.clone();
                        if let Err(e) = want_issues(m, &id, &mut row).await {
                            row.error = Some(format!("{e:#}"));
                        }
                    }
                }
                Err(e) => row.error = Some(format!("{e:#}")),
            }
        }
        rows.push(row);
    }
    Ok(build(name, rows, want, execute))
}

pub fn build(name: &str, series: Vec<AddRow>, want: bool, execute: bool) -> AddReport {
    let issues = || series.iter().flat_map(|s| &s.issues);
    AddReport {
        name: name.to_string(),
        dry_run: !execute,
        want,
        added: series.iter().filter(|s| s.added).count(),
        skipped: series.iter().filter(|s| s.skipped).count(),
        queued: issues().filter(|i| i.search_requested).count(),
        failed: series.iter().filter(|s| s.error.is_some()).count()
            + issues().filter(|i| i.error.is_some()).count(),
        series,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::matchers::{method, path, query_param};
    use crate::mock::{Mock, MockServer, ResponseTemplate};
    use plugin_toolkit::serde_json::json;

    fn client(server: &MockServer) -> Mylar {
        Mylar::new(&server.uri(), "KEY", None)
    }

    async fn reply(server: &MockServer, cmd: &str, id: Option<&str>, body: ResponseTemplate) {
        let mut mock = Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", cmd));
        if let Some(id) = id {
            mock = mock.and(query_param("id", id));
        }
        mock.respond_with(body).mount(server).await;
    }

    fn ok(data: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"success": true, "data": data}))
    }

    fn cmds(reqs: &[crate::mock::Request]) -> Vec<String> {
        reqs.iter()
            .filter_map(|r| {
                r.url
                    .query_pairs()
                    .find(|(k, _)| k == "cmd")
                    .map(|(_, v)| v.into_owned())
            })
            .collect()
    }

    #[test]
    fn ids_accept_volume_form_and_dedupe() {
        let ids = comic_ids(&["4050-12345, 678".into(), "12345".into()]).unwrap();
        assert_eq!(ids, vec!["12345", "678"]);
        assert!(comic_ids(&["Saga".into()]).is_err());
        assert!(comic_ids(&[" ".into()]).is_err());
    }

    #[test]
    fn search_maps_candidates() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "findComic"))
                .and(query_param("name", "Secret Wars"))
                .respond_with(ok(json!([
                    {"comicid": "84935", "name": "Secret Wars", "comicyear": "2015",
                     "publisher": "Marvel", "issues": 10},
                    {"comicid": 1, "name": "Secret Wars", "comicyear": 1984, "issues": "12"},
                    {"name": "no id"}
                ])))
                .mount(&server)
                .await;
            let r = search("m", &client(&server), " Secret Wars ")
                .await
                .unwrap();
            assert_eq!(r.query, "Secret Wars");
            assert_eq!(r.candidates.len(), 2);
            assert_eq!(
                r.candidates[0],
                Candidate {
                    comic_id: "84935".into(),
                    name: Some("Secret Wars".into()),
                    year: Some("2015".into()),
                    publisher: Some("Marvel".into()),
                    issue_count: Some(10),
                }
            );
            assert_eq!(r.candidates[1].comic_id, "1");
            assert_eq!(r.candidates[1].year.as_deref(), Some("1984"));
            assert_eq!(r.candidates[1].issue_count, Some(12));
        })
    }

    #[test]
    fn search_failure_names_the_busy_queue() {
        crate::mock::run(async {
            let m = Mylar::new("http://unreachable.invalid", "KEY", None);
            let err = search("m", &m, "Saga").await.unwrap_err().to_string();
            assert!(err.contains("search queue"), "{err}");
            assert!(!err.contains("KEY"), "{err}");
        })
    }

    #[test]
    fn add_skips_watchlist_ids_and_wants_unowned_issues() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(
                &server,
                "getIndex",
                None,
                ok(json!([{"id": "1", "name": "Saga"}])),
            )
            .await;
            reply(&server, "addComic", Some("2"), ok(json!("added"))).await;
            reply(
                &server,
                "getComic",
                Some("2"),
                ok(json!({
                    "comic": [{"id": "2", "name": "Invincible"}],
                    "issues": [
                        {"id": "20", "number": "1", "status": "Skipped"},
                        {"id": "21", "number": "2", "status": "Downloaded"},
                        {"id": "22", "number": "3", "status": "Wanted"}
                    ]
                })),
            )
            .await;
            reply(
                &server,
                "queueIssue",
                Some("20"),
                ResponseTemplate::new(200).set_body_string("OK"),
            )
            .await;
            reply(
                &server,
                "queueIssue",
                Some("22"),
                ResponseTemplate::new(200).set_body_string("nope"),
            )
            .await;
            let r = add("m", &client(&server), &["1".into(), "2".into()], true, true)
                .await
                .unwrap();
            assert_eq!((r.added, r.skipped, r.queued, r.failed), (1, 1, 1, 1));
            assert!(r.series[0].skipped && !r.series[0].added);
            let s = &r.series[1];
            assert_eq!(s.series.as_deref(), Some("Invincible"));
            let ids: Vec<&str> = s.issues.iter().map(|i| i.issue_id.as_str()).collect();
            assert_eq!(ids, vec!["20", "22"]);
            assert!(s.issues[1].error.is_some());
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent.iter().filter(|c| *c == "addComic").count(), 1);
        })
    }

    #[test]
    fn add_without_want_queues_nothing() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([]))).await;
            reply(&server, "addComic", Some("2"), ok(json!("added"))).await;
            let r = add("m", &client(&server), &["2".into()], false, true)
                .await
                .unwrap();
            assert_eq!((r.added, r.queued, r.failed), (1, 0, 0));
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent, vec!["getIndex", "addComic"]);
        })
    }

    #[test]
    fn add_reports_a_series_with_no_issues_yet() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([]))).await;
            reply(&server, "addComic", Some("2"), ok(json!("added"))).await;
            reply(&server, "getComic", Some("2"), ok(json!({"issues": []}))).await;
            let r = add("m", &client(&server), &["2".into()], true, true)
                .await
                .unwrap();
            assert_eq!((r.added, r.failed), (1, 1));
            let err = r.series[0].error.as_deref().unwrap();
            assert!(err.contains("mylar3.issue.queue"), "{err}");
        })
    }

    #[test]
    fn add_refusal_is_a_row_error() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([]))).await;
            reply(
                &server,
                "addComic",
                Some("2"),
                ResponseTemplate::new(200)
                    .set_body_json(json!({"success": false, "error": {"message": "bad id"}})),
            )
            .await;
            let r = add("m", &client(&server), &["2".into()], true, true)
                .await
                .unwrap();
            assert_eq!((r.added, r.failed), (0, 1));
            assert!(r.series[0].error.as_deref().unwrap().contains("bad id"));
        })
    }

    #[test]
    fn dry_run_reads_the_watchlist_only() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([{"id": "1"}]))).await;
            let r = add(
                "m",
                &client(&server),
                &["1".into(), "2".into()],
                true,
                false,
            )
            .await
            .unwrap();
            assert!(r.dry_run);
            assert_eq!((r.added, r.skipped), (0, 1));
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent, vec!["getIndex"]);
        })
    }
}
