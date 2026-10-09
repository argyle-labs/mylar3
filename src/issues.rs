//! `mylar3.series.search` (resolve a series to its ComicVine volume id) and
//! `mylar3.issues.want` (queue specific issues of a series for download).

use std::time::Duration;

use plugin_toolkit::prelude::*;
use plugin_toolkit::serde_json;
use plugin_toolkit::time::{sleep, Deadline};

use crate::api::{Candidate, ComicDetail, Mylar};

/// Issue statuses `issues.want` leaves alone: already queued, grabbed or on disk.
const HELD: &[&str] = &["Wanted", "Snatched", "Downloaded"];

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesCandidate {
    /// ComicVine volume id, the `comic_id` `mylar3.issues.want` takes.
    pub comic_id: String,
    pub name: Option<String>,
    pub start_year: Option<String>,
    pub issue_count: Option<u32>,
    pub publisher: Option<String>,
    /// Mylar already tracks this series.
    pub in_library: bool,
    pub url: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesSearch {
    pub name: String,
    pub query: String,
    /// Mylar's order: newest start year first, then most issues.
    pub candidates: Vec<SeriesCandidate>,
}

fn candidate(c: Candidate) -> SeriesCandidate {
    let issue_count = c.issues.and_then(|v| match v {
        serde_json::Value::String(s) => s.trim().parse().ok(),
        v => v.as_u64().and_then(|n| u32::try_from(n).ok()),
    });
    SeriesCandidate {
        comic_id: c.comicid,
        name: c.name,
        start_year: c.comicyear,
        issue_count,
        publisher: c.publisher,
        in_library: c.haveit.is_some_and(|h| h.is_object()),
        url: c.url,
    }
}

pub async fn search(name: &str, m: &Mylar, query: &str) -> Result<SeriesSearch> {
    if query.trim().is_empty() {
        bail!("query must not be empty");
    }
    let candidates = m.find_comic(query).await?;
    Ok(SeriesSearch {
        name: name.to_string(),
        query: query.to_string(),
        candidates: candidates.into_iter().map(candidate).collect(),
    })
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueOutcome {
    /// The number as requested.
    pub requested: String,
    /// Mylar's `IssueID`; `None` when no single issue matched.
    pub issue_id: Option<String>,
    /// The number as Mylar stores it.
    pub number: Option<String>,
    pub status: Option<String>,
    pub reason: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuesWant {
    pub name: String,
    pub comic_id: String,
    pub comic_name: Option<String>,
    /// The series is not in Mylar, so `addComic` is planned (dry run) or ran.
    pub add: bool,
    pub added: bool,
    /// Requested numbers that resolve only once `addComic` has imported the
    /// series (dry run).
    pub pending: Vec<String>,
    /// Issues to mark Wanted (dry run), or marked and confirmed Wanted or
    /// further on a re-read.
    pub queued: Vec<IssueOutcome>,
    /// Matched issues left alone, with the reason.
    pub skipped: Vec<IssueOutcome>,
    /// Requested numbers the series has no issue for.
    pub not_found: Vec<String>,
    pub failed: Vec<IssueOutcome>,
    /// `forceSearch` ran after marking.
    pub searched: bool,
    pub search_error: Option<String>,
    pub dry_run: bool,
}

/// How long `issues.want` waits for Mylar to import a series it just added.
#[derive(Debug, Clone, Copy)]
pub struct Wait {
    pub interval: Duration,
    pub timeout: Duration,
}

pub const DEFAULT_WAIT: Wait = Wait {
    interval: Duration::from_secs(3),
    timeout: Duration::from_secs(180),
};

/// Issue-number key: a plain decimal loses leading zeros and trailing
/// fractional zeros (`001` and `1.0` are `1`; `605.1` stays); anything else
/// (`1AU`, `-1`, `½`) compares as written, case-insensitively.
pub fn normalize(number: &str) -> String {
    let s = number.trim().to_lowercase();
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    if int.is_empty() || !digits(int) || !digits(frac) {
        return s;
    }
    let int = match int.trim_start_matches('0') {
        "" => "0",
        i => i,
    };
    match frac.trim_end_matches('0') {
        "" => int.to_string(),
        f => format!("{int}.{f}"),
    }
}

#[derive(Debug, Default)]
struct Plan {
    queue: Vec<IssueOutcome>,
    skipped: Vec<IssueOutcome>,
    not_found: Vec<String>,
}

fn held(status: Option<&str>) -> bool {
    status.is_some_and(|s| HELD.iter().any(|h| h.eq_ignore_ascii_case(s)))
}

/// Requested numbers, first spelling kept per normalized number.
fn dedup(requested: &[String]) -> Vec<&String> {
    let mut seen = std::collections::BTreeSet::new();
    requested
        .iter()
        .filter(|r| seen.insert(normalize(r)))
        .collect()
}

fn resolve(detail: &ComicDetail, requested: &[String]) -> Plan {
    let mut plan = Plan::default();
    for req in dedup(requested) {
        let key = normalize(req);
        let hits: Vec<_> = detail
            .issues
            .iter()
            .filter(|i| i.number.as_deref().is_some_and(|n| normalize(n) == key))
            .collect();
        let outcome = |reason: Option<String>| IssueOutcome {
            requested: req.clone(),
            issue_id: (hits.len() == 1).then(|| hits[0].id.clone()),
            number: (hits.len() == 1).then(|| hits[0].number.clone()).flatten(),
            status: (hits.len() == 1).then(|| hits[0].status.clone()).flatten(),
            reason,
        };
        match hits.as_slice() {
            [] => plan.not_found.push(req.clone()),
            [one] if held(one.status.as_deref()) => plan.skipped.push(outcome(Some(format!(
                "already {}",
                one.status.as_deref().unwrap_or_default()
            )))),
            [_] => plan.queue.push(outcome(None)),
            many => {
                let ids: Vec<&str> = many.iter().map(|i| i.id.as_str()).collect();
                plan.skipped.push(outcome(Some(format!(
                    "ambiguous: issues [{}] all number {req}",
                    ids.join(", ")
                ))))
            }
        }
    }
    plan
}

/// The series row exists, is not mid-import, and has issues.
fn imported(d: &ComicDetail) -> bool {
    d.comic
        .first()
        .is_some_and(|c| c.status.as_deref() != Some("Loading"))
        && !d.issues.is_empty()
}

async fn wait_imported(m: &Mylar, comic_id: &str, wait: Wait) -> Result<ComicDetail> {
    let deadline = Deadline::after(wait.timeout);
    loop {
        let d = m.comic(comic_id).await?;
        if imported(&d) {
            return Ok(d);
        }
        if deadline.reached() {
            bail!(
                "Mylar has not finished importing ComicVine volume {comic_id} after {}s \
                 (addComic imports in the background); nothing queued, re-run once the \
                 series lists its issues",
                wait.timeout.as_secs()
            );
        }
        sleep(wait.interval).await;
    }
}

/// Plan which requested issues to queue; with `execute`, add the series if
/// needed, mark them Wanted, confirm each on a re-read, then run one search.
pub async fn want(
    name: &str,
    m: &Mylar,
    comic_id: &str,
    issues: &[String],
    add_if_missing: bool,
    execute: bool,
    wait: Wait,
) -> Result<IssuesWant> {
    // Mylar splices the id into getComic's SQL unescaped.
    if comic_id.is_empty() || !comic_id.bytes().all(|b| b.is_ascii_digit()) {
        bail!("comic_id must be a numeric ComicVine volume id, got '{comic_id}'");
    }
    if issues.is_empty() || issues.iter().any(|i| i.trim().is_empty()) {
        bail!("issues must list at least one non-blank issue number");
    }
    let mut detail = m
        .comic(comic_id)
        .await
        .context("read the series from Mylar to plan issues.want")?;
    let present = !detail.comic.is_empty();
    if !present && !add_if_missing {
        bail!("ComicVine volume {comic_id} is not in Mylar and add_if_missing is off");
    }
    let mut report = IssuesWant {
        name: name.to_string(),
        comic_id: comic_id.to_string(),
        comic_name: detail.comic.first().and_then(|c| c.name.clone()),
        add: !present,
        added: false,
        pending: Vec::new(),
        queued: Vec::new(),
        skipped: Vec::new(),
        not_found: Vec::new(),
        failed: Vec::new(),
        searched: false,
        search_error: None,
        dry_run: !execute,
    };
    if !execute && !present {
        report.pending = dedup(issues).into_iter().cloned().collect();
        return Ok(report);
    }
    if execute {
        if !present {
            m.add_comic(comic_id).await?;
            report.added = true;
        }
        let loading = detail.comic.first().and_then(|c| c.status.as_deref()) == Some("Loading");
        if report.added || loading {
            detail = wait_imported(m, comic_id, wait).await?;
            report.comic_name = detail.comic.first().and_then(|c| c.name.clone());
        }
    }
    let plan = resolve(&detail, issues);
    report.skipped = plan.skipped;
    report.not_found = plan.not_found;
    if !execute || plan.queue.is_empty() {
        report.queued = plan.queue;
        return Ok(report);
    }
    let ids: Vec<&str> = plan
        .queue
        .iter()
        .filter_map(|i| i.issue_id.as_deref())
        .collect();
    // A reply lost in transit may still have landed; the re-read decides.
    let err = m.mark_wanted(&ids).await.err().map(|e| format!("{e:#}"));
    let after = m.comic(comic_id).await.with_context(|| {
        format!(
            "marked [{}] Wanted; re-read to verify failed",
            ids.join(", ")
        )
    })?;
    for mut item in plan.queue {
        let now = after
            .issues
            .iter()
            .find(|i| Some(i.id.as_str()) == item.issue_id.as_deref())
            .and_then(|i| i.status.clone());
        if held(now.as_deref()) {
            item.status = now;
            report.queued.push(item);
        } else {
            item.reason = Some(err.clone().unwrap_or_else(|| {
                format!(
                    "Mylar accepted the mark but the issue is {}",
                    now.as_deref().unwrap_or("missing")
                )
            }));
            item.status = now;
            report.failed.push(item);
        }
    }
    if !report.queued.is_empty() {
        // The issues are Wanted either way, so a failed search only delays the
        // grab until Mylar's next scheduled search.
        match m.force_search().await {
            Ok(()) => report.searched = true,
            Err(e) => report.search_error = Some(format!("{e:#}")),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_toolkit::serde_json::{json, Value};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const FAST: Wait = Wait {
        interval: Duration::from_millis(10),
        timeout: Duration::from_millis(200),
    };

    fn detail(status: &str, issues: &[(&str, &str, &str)]) -> Value {
        let comic = if status.is_empty() {
            json!([])
        } else {
            json!([{"id": "4050", "name": "Saga", "status": status}])
        };
        let issues: Vec<Value> = issues
            .iter()
            .map(|(id, n, s)| json!({"id": id, "number": n, "status": s, "comicName": "Saga"}))
            .collect();
        json!({"success": true, "data": {"comic": comic, "issues": issues, "annuals": []}})
    }

    /// Serve `reads` as successive `getComic` replies; the last repeats.
    async fn server(reads: &[Value]) -> MockServer {
        let server = MockServer::start().await;
        for (i, body) in reads.iter().enumerate() {
            let mock = Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "getComic"))
                .and(query_param("id", "4050"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body));
            if i + 1 < reads.len() {
                mock.up_to_n_times(1).mount(&server).await;
            } else {
                mock.mount(&server).await;
            }
        }
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "addComic"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true, "data": "Successfully queued up addding id: 4050"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/markissues"))
            .and(query_param("action", "Wanted"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "success"})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "forceSearch"))
            .respond_with(ResponseTemplate::new(200).set_body_string("OK"))
            .mount(&server)
            .await;
        server
    }

    fn mylar(server: &MockServer) -> Mylar {
        Mylar::new(&server.uri(), "KEY", None)
    }

    /// `addComic`, `markissues` and `forceSearch` calls, in order, as
    /// `cmd:ids`.
    async fn writes(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter_map(|r| {
                let q: Vec<(String, String)> = r.url.query_pairs().into_owned().collect();
                let all = |k: &str| -> Vec<String> {
                    q.iter()
                        .filter(|(qk, _)| qk == k)
                        .map(|(_, v)| v.clone())
                        .collect()
                };
                let cmd = match r.url.path() {
                    "/markissues" => "markissues".to_string(),
                    _ => all("cmd").pop()?,
                };
                let ids = match cmd.as_str() {
                    "addComic" => all("id"),
                    "markissues" => all("issueids[]"),
                    "forceSearch" => vec![],
                    _ => return None,
                };
                Some(format!("{cmd}:{}", ids.join(",")))
            })
            .collect()
    }

    fn nums(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }

    fn ids(v: &[IssueOutcome]) -> Vec<&str> {
        v.iter().filter_map(|i| i.issue_id.as_deref()).collect()
    }

    fn req(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn saga(status_22: &str) -> Value {
        detail(
            "Active",
            &[
                ("101", "001", "Skipped"),
                ("122", "22", status_22),
                ("160", "605", "Downloaded"),
                ("161", "605.1", "Skipped"),
                ("130", "30", "Snatched"),
            ],
        )
    }

    #[test]
    fn normalize_ignores_padding_but_not_fractions() {
        for (a, b) in [
            ("1", "001"),
            ("1", "1.0"),
            ("1", " 1.00 "),
            ("0", "000"),
            ("1au", "1AU"),
        ] {
            assert_eq!(normalize(a), normalize(b), "{a} vs {b}");
        }
        for (a, b) in [
            ("605", "605.1"),
            ("605.1", "605.10.1"),
            ("-1", "1"),
            ("1", "1a"),
        ] {
            assert_ne!(normalize(a), normalize(b), "{a} vs {b}");
        }
        assert_eq!(normalize("605.10"), "605.1");
    }

    #[tokio::test]
    async fn search_maps_find_comic_candidates() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "findComic"))
            .and(query_param("name", "saga"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"name": "Saga", "comicyear": "2012", "comicid": "4050", "issues": "66",
                 "publisher": "Image", "url": "https://comicvine.gamespot.com/saga/4050-4050/",
                 "haveit": {"comicid": "4050", "status": "Active"}},
                {"name": "Saga of the Swamp Thing", "comicyear": "1982", "comicid": "3021",
                 "issues": "64", "publisher": null, "haveit": "No"}
            ])))
            .mount(&server)
            .await;
        let r = search("m", &mylar(&server), "saga").await.unwrap();
        assert_eq!(r.candidates.len(), 2);
        let c = &r.candidates[0];
        assert_eq!(c.comic_id, "4050");
        assert_eq!(c.start_year.as_deref(), Some("2012"));
        assert_eq!(c.issue_count, Some(66));
        assert_eq!(c.publisher.as_deref(), Some("Image"));
        assert!(c.in_library);
        assert!(!r.candidates[1].in_library);
        assert_eq!(r.candidates[1].publisher, None);
    }

    #[tokio::test]
    async fn dry_run_plans_with_normalized_numbers_and_writes_nothing() {
        let server = server(&[saga("Wanted")]).await;
        let r = want(
            "m",
            &mylar(&server),
            "4050",
            &req(&["1", "1.0", "22", "605.1", "30", "99"]),
            true,
            false,
            FAST,
        )
        .await
        .unwrap();
        assert!(r.dry_run && !r.add && !r.added);
        assert_eq!(r.comic_name.as_deref(), Some("Saga"));
        assert_eq!(ids(&r.queued), ["101", "161"]);
        assert_eq!(r.queued[0].number.as_deref(), Some("001"));
        assert_eq!(r.queued[0].status.as_deref(), Some("Skipped"));
        assert_eq!(ids(&r.skipped), ["122", "130"]);
        assert_eq!(r.skipped[0].reason.as_deref(), Some("already Wanted"));
        assert_eq!(r.skipped[1].reason.as_deref(), Some("already Snatched"));
        assert_eq!(nums(&r.not_found), ["99"]);
        assert!(writes(&server).await.is_empty());
    }

    #[tokio::test]
    async fn dry_run_plans_the_add_when_the_series_is_missing() {
        let server = server(&[detail("", &[])]).await;
        let r = want(
            "m",
            &mylar(&server),
            "4050",
            &req(&["1", "01"]),
            true,
            false,
            FAST,
        )
        .await
        .unwrap();
        assert!(r.add && !r.added && r.queued.is_empty());
        assert_eq!(nums(&r.pending), ["1"]);
        assert!(writes(&server).await.is_empty());
    }

    #[tokio::test]
    async fn missing_series_without_add_if_missing_is_refused() {
        let server = server(&[detail("", &[])]).await;
        for execute in [false, true] {
            let err = want(
                "m",
                &mylar(&server),
                "4050",
                &req(&["1"]),
                false,
                execute,
                FAST,
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(err.contains("add_if_missing"), "{err}");
        }
        assert!(writes(&server).await.is_empty());
    }

    #[tokio::test]
    async fn execute_adds_waits_for_import_then_queues_and_verifies() {
        let imported = detail(
            "Active",
            &[("101", "1", "Skipped"), ("102", "2", "Skipped")],
        );
        let after = detail("Active", &[("101", "1", "Wanted"), ("102", "2", "Skipped")]);
        let server = server(&[
            detail("", &[]),
            detail("Loading", &[]),
            detail("Loading", &[("101", "1", "Skipped")]),
            imported,
            after,
        ])
        .await;
        let r = want(
            "m",
            &mylar(&server),
            "4050",
            &req(&["1", "7"]),
            true,
            true,
            FAST,
        )
        .await
        .unwrap();
        assert!(r.added && !r.dry_run);
        assert_eq!(ids(&r.queued), ["101"]);
        assert_eq!(r.queued[0].status.as_deref(), Some("Wanted"));
        assert_eq!(nums(&r.not_found), ["7"]);
        assert!(r.failed.is_empty());
        assert!(r.searched && r.search_error.is_none());
        assert_eq!(
            writes(&server).await,
            ["addComic:4050", "markissues:101", "forceSearch:"]
        );
    }

    #[tokio::test]
    async fn execute_reports_an_issue_that_never_reaches_wanted() {
        let server = server(&[saga("Skipped"), saga("Skipped")]).await;
        let r = want(
            "m",
            &mylar(&server),
            "4050",
            &req(&["22"]),
            true,
            true,
            FAST,
        )
        .await
        .unwrap();
        assert!(!r.added && r.queued.is_empty());
        assert_eq!(ids(&r.failed), ["122"]);
        let reason = r.failed[0].reason.as_deref().unwrap();
        assert!(reason.contains("is Skipped"), "{reason}");
        assert!(!r.searched);
        assert_eq!(writes(&server).await, ["markissues:122"]);
    }

    #[tokio::test]
    async fn execute_marks_all_in_one_call_and_trusts_the_re_read() {
        let server = MockServer::start().await;
        let after = detail(
            "Active",
            &[("101", "001", "Wanted"), ("161", "605.1", "Snatched")],
        );
        for (i, body) in [saga("Wanted"), after].iter().enumerate() {
            let mock = Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "getComic"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body));
            if i == 0 {
                mock.up_to_n_times(1).mount(&server).await;
            } else {
                mock.mount(&server).await;
            }
        }
        // A login page instead of the JSON ack; the re-read still shows the mark.
        Mock::given(method("GET"))
            .and(path("/markissues"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>login</html>"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "forceSearch"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let r = want(
            "m",
            &mylar(&server),
            "4050",
            &req(&["1", "605.1"]),
            true,
            true,
            FAST,
        )
        .await
        .unwrap();
        assert_eq!(ids(&r.queued), ["101", "161"]);
        assert_eq!(r.queued[1].status.as_deref(), Some("Snatched"));
        assert!(!r.searched && r.search_error.is_some());
        assert_eq!(
            writes(&server).await,
            ["markissues:101,161", "forceSearch:"]
        );
    }

    #[tokio::test]
    async fn import_timeout_queues_nothing() {
        let server = server(&[detail("", &[]), detail("Loading", &[])]).await;
        let err = want("m", &mylar(&server), "4050", &req(&["1"]), true, true, FAST)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("has not finished importing"), "{err}");
        assert_eq!(writes(&server).await, ["addComic:4050"]);
    }

    #[tokio::test]
    async fn rejects_bad_input_before_calling_mylar() {
        let server = server(&[saga("Skipped")]).await;
        let m = mylar(&server);
        for (id, issues) in [
            ("4050\" OR 1=1", req(&["1"])),
            ("", req(&["1"])),
            ("4050", req(&[])),
            ("4050", req(&[" "])),
        ] {
            assert!(want("m", &m, id, &issues, true, true, FAST).await.is_err());
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
