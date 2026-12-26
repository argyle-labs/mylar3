use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use plugin_toolkit::media::{self, Poll};
use plugin_toolkit::prelude::*;
use plugin_toolkit::time::{self, Deadline, Polled, Probe};

use crate::api::{ComicIssues, FoundComic, IssueState, Mylar, Scalar};
use crate::issues::{self, IssueInclude};

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    #[orca(description = "ComicVine volume id, which Mylar uses as the series' ComicID.")]
    pub(crate) comic_id: String,
    pub(crate) name: Option<String>,
    pub(crate) year: Option<String>,
    pub(crate) publisher: Option<String>,
    pub(crate) issue_count: Option<u32>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchReport {
    pub(crate) name: String,
    pub(crate) query: String,
    pub(crate) candidates: Vec<Candidate>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QueuedIssue {
    pub(crate) issue_id: String,
    pub(crate) issue_number: Option<String>,
    pub(crate) previous_status: Option<String>,
    #[orca(description = "Mylar marked the issue Wanted and a search was requested.")]
    pub(crate) search_requested: bool,
    pub(crate) error: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AddRow {
    pub(crate) comic_id: String,
    #[serde(flatten)]
    pub(crate) listing: Listing,
    pub(crate) series: Option<String>,
    pub(crate) issues: Vec<QueuedIssue>,
    #[orca(
        description = "Unowned issues found; on a dry run, unknown (`None`) for a series not yet added."
    )]
    pub(crate) wantable: Option<usize>,
    #[orca(description = "Issues this run queues (or, on a dry run, would queue).")]
    pub(crate) selected: Option<usize>,
    #[orca(
        description = "Unowned issues left unqueued by the run limit; re-run `media.unit.want` to queue them."
    )]
    pub(crate) remaining: Option<usize>,
    #[orca(
        description = "The issue list was still growing when read, so `remaining` undercounts."
    )]
    pub(crate) remaining_partial: bool,
    #[orca(description = "ComicVine's issue count for the series.")]
    pub(crate) expected: Option<usize>,
    #[orca(description = "Issues Mylar listed when the count was read.")]
    pub(crate) loaded: Option<usize>,
    #[orca(
        description = "`expected - loaded` once the count settled below it (e.g. a missing or merged ComicVine issue); informational, not an error."
    )]
    pub(crate) shortfall: Option<usize>,
    pub(crate) error: Option<String>,
    #[orca(
        description = "Work left for a re-run: not attempted past `max_new`, want deferred, import still loading, or run deadline reached."
    )]
    pub(crate) pending: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Listing {
    #[orca(
        description = "Already on the watchlist, so not added again; `want` still queues its unowned issues."
    )]
    pub(crate) already_listed: bool,
    pub(crate) added: bool,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AddReport {
    pub(crate) name: String,
    pub(crate) dry_run: bool,
    pub(crate) want: bool,
    pub(crate) added: usize,
    pub(crate) already_listed: usize,
    pub(crate) queued: usize,
    #[orca(description = "Series rows with an error: add refused, never listed or no issues.")]
    pub(crate) series_failed: usize,
    #[orca(description = "Issues Mylar's queueIssue refused.")]
    pub(crate) issues_failed: usize,
    #[orca(
        description = "Issues this run queues (or, on a dry run, would queue), at most `limit`."
    )]
    pub(crate) selected: usize,
    #[orca(description = "Known unowned issues left for a later run.")]
    pub(crate) remaining: usize,
    #[orca(description = "Series whose counts are unknown until added (dry run only).")]
    pub(crate) unknown: usize,
    #[orca(description = "Series rows with work left for a re-run (`pending`).")]
    pub(crate) pending: usize,
    #[orca(description = "Series whose settled issue count is below ComicVine's (`shortfall`).")]
    pub(crate) short: usize,
    pub(crate) series: Vec<AddRow>,
}

fn text(v: Option<&Scalar>) -> Option<String> {
    match v? {
        Scalar::Text(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Scalar::Number(n) => Some(n.to_string()),
        Scalar::Text(_) | Scalar::Other(_) => None,
    }
}

pub(crate) fn candidate(c: FoundComic) -> Option<Candidate> {
    Some(Candidate {
        comic_id: text(c.comicid.as_ref())?,
        issue_count: text(c.issues.as_ref()).and_then(|n| n.parse().ok()),
        year: text(c.comicyear.as_ref()),
        name: c.name,
        publisher: c.publisher,
    })
}

pub(crate) async fn search(name: &str, m: &Mylar, query: &str) -> Result<SearchReport> {
    let query = query.trim();
    if query.is_empty() {
        bail!("query is empty");
    }
    let found = m.find_comic(query).await?;
    Ok(SearchReport {
        name: name.to_owned(),
        query: query.to_owned(),
        candidates: found.into_iter().filter_map(candidate).collect(),
    })
}

fn bare(id: String) -> String {
    id.strip_prefix("4050-").map(str::to_owned).unwrap_or(id)
}

pub(crate) fn comic_ids(ids: &[String]) -> Result<Vec<String>> {
    Ok(media::comicvine_volume_ids(ids)?
        .into_iter()
        .map(bare)
        .collect())
}

pub(crate) fn canonical(id: &str) -> Option<String> {
    media::comicvine_volume_id(id).ok().map(bare)
}

pub(crate) const IMPORT_POLL: Poll = Poll {
    interval: Duration::from_secs(5),
    attempts: 60,
};

fn total(comic: &ComicIssues) -> Option<usize> {
    comic.comic.first()?.total_issues
}

pub(crate) const DEFAULT_DEADLINE_SECS: u64 = 20 * 60;
pub(crate) const MAX_DEADLINE_SECS: u64 = 50 * 60;

pub(crate) fn run_deadline(secs: u64) -> Duration {
    Duration::from_secs(secs.clamp(1, MAX_DEADLINE_SECS))
}

const DEADLINE_HIT: &str =
    "incomplete: run deadline reached; re-run media.unit.want with the same comicvine ids to continue";

async fn imported(
    m: &Mylar,
    comic_id: &str,
    poll: Poll,
    deadline: &Deadline,
) -> Result<Option<(ComicIssues, bool)>> {
    let last = &Mutex::new(None);
    let polled = time::poll_until(
        poll.interval,
        poll.attempts,
        deadline,
        move |_| async move {
            let comic = m.comic(comic_id).await?;
            let n = comic.issues.len();
            let prev = last
                .lock()
                .map_err(|_| anyhow!("issue count poll lock poisoned"))?
                .replace(n);
            let settled = n > 0 && (total(&comic).is_some_and(|t| n >= t) || prev == Some(n));
            plugin_toolkit::anyhow::Ok(if settled {
                Probe::Settled(comic)
            } else {
                Probe::Pending(comic)
            })
        },
    )
    .await?;
    Ok(match polled {
        Polled::Settled(c) => Some((c, true)),
        Polled::Exhausted(c) => Some((c, false)),
        Polled::Expired(_) => None,
    })
}

async fn listed(m: &Mylar, comic_id: &str, poll: Poll, deadline: &Deadline) -> Result<bool> {
    let polled = time::poll_until(poll.interval, poll.attempts, deadline, |_| async {
        let on = m
            .index()
            .await?
            .iter()
            .any(|s| s.id.as_deref().and_then(canonical).as_deref() == Some(comic_id));
        plugin_toolkit::anyhow::Ok(if on {
            Probe::Settled(())
        } else {
            Probe::Pending(())
        })
    })
    .await?;
    match polled {
        Polled::Settled(()) => Ok(true),
        Polled::Expired(()) => Ok(false),
        Polled::Exhausted(()) => {
            bail!("Mylar accepted addComic but the series never appeared on the watchlist")
        }
    }
}

pub(crate) struct WantBudget {
    limit: usize,
    pace: Duration,
    used: usize,
}

impl WantBudget {
    pub(crate) const fn new(limit: usize, pace: Duration) -> Self {
        Self {
            limit,
            pace,
            used: 0,
        }
    }

    fn take(&self, wantable: usize) -> usize {
        wantable.min(self.limit.saturating_sub(self.used))
    }
}

fn unowned(
    comic: &ComicIssues,
    include: IssueInclude,
) -> impl Iterator<Item = (&IssueState, String)> {
    comic.issues.iter().filter_map(move |i| {
        if !issues::wantable(i.status.as_deref(), include) {
            return None;
        }
        Some((i, i.id.clone()?))
    })
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AddMode {
    pub(crate) want: bool,
    pub(crate) execute: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct AddRun<'a> {
    pub(crate) m: &'a Mylar,
    pub(crate) mode: AddMode,
    pub(crate) poll: Poll,
    pub(crate) include: IssueInclude,
    pub(crate) max_new: usize,
    pub(crate) deadline: &'a Deadline,
}

async fn want_issues(
    comic: ComicIssues,
    settled: bool,
    run: &AddRun<'_>,
    budget: &mut WantBudget,
    row: &mut AddRow,
) -> Result<()> {
    let AddRun {
        m,
        include,
        deadline,
        ..
    } = *run;
    row.series = comic.comic.first().and_then(|c| c.name.clone());
    let loaded = comic.issues.len();
    let expected = total(&comic);
    row.expected = expected;
    row.loaded = Some(loaded);
    row.remaining_partial = !settled;
    let picked: Vec<_> = unowned(&comic, include).collect();
    let selected = budget.take(picked.len());
    row.wantable = Some(picked.len());
    row.selected = Some(selected);
    row.remaining = Some(picked.len() - selected);
    for (queued, (i, issue_id)) in picked.into_iter().take(selected).enumerate() {
        if deadline.reached() {
            row.selected = Some(queued);
            row.remaining = Some(row.wantable.unwrap_or(0) - queued);
            row.pending = Some(DEADLINE_HIT.into());
            return Ok(());
        }
        if budget.used > 0 && !budget.pace.is_zero() {
            time::sleep(budget.pace).await;
        }
        budget.used += 1;
        let status = i.status.as_deref().map(str::trim);
        let result = m.queue_issue(&issue_id).await;
        row.issues.push(QueuedIssue {
            issue_id,
            issue_number: i.number.clone(),
            previous_status: status.map(str::to_owned),
            search_requested: result.is_ok(),
            error: result.err().map(|e| format!("{e:#}")),
        });
    }
    if loaded > 0 && !settled {
        let of = expected.map_or_else(|| "an unknown number of".into(), |t| t.to_string());
        row.pending = Some(format!(
            "incomplete: {loaded} of {of} issues loaded and still rising; once its ComicVine \
             refresh finishes, re-run media.unit.want with the same comicvine id to queue the rest"
        ));
        return Ok(());
    }
    if loaded > 0 {
        row.shortfall = expected.filter(|&t| t > loaded).map(|t| t - loaded);
    }
    if loaded == 0 {
        bail!(
            "Mylar lists no issues to want yet; once its ComicVine refresh finishes, re-run \
             media.unit.want with the same comicvine id to queue them"
        );
    }
    Ok(())
}

pub(crate) async fn add(
    name: &str,
    ids: &[String],
    run: AddRun<'_>,
    mut budget: WantBudget,
) -> Result<AddReport> {
    let AddRun {
        m,
        mode,
        include,
        max_new,
        deadline,
        ..
    } = run;
    let AddMode { want, execute } = mode;
    let ids = comic_ids(ids)?;
    if budget.limit == 0 {
        bail!("limit must be at least 1");
    }
    let on_list: BTreeSet<String> = m
        .index()
        .await?
        .into_iter()
        .filter_map(|s| s.id.as_deref().and_then(canonical))
        .collect();
    let mut rows = Vec::new();
    let mut new = 0;
    for id in ids {
        let mut row = AddRow {
            listing: Listing {
                already_listed: on_list.contains(&id),
                added: false,
            },
            comic_id: id,
            series: None,
            issues: Vec::new(),
            wantable: None,
            selected: None,
            remaining: None,
            remaining_partial: false,
            expected: None,
            loaded: None,
            shortfall: None,
            error: None,
            pending: None,
        };
        if execute {
            if !row.listing.already_listed && new >= max_new {
                row.pending = Some(format!(
                    "not attempted: max_new {max_new} new series per run reached; re-run \
                     media.unit.want with the same comicvine ids to add it"
                ));
            } else if deadline.reached() {
                row.pending = Some(DEADLINE_HIT.into());
            } else {
                add_and_want(&run, &mut budget, &mut row).await;
            }
            if !row.listing.already_listed && row.pending.as_deref() != Some(DEADLINE_HIT) {
                new += 1;
            }
        } else if want && row.listing.already_listed {
            match m.comic(&row.comic_id).await {
                Ok(comic) => {
                    row.series = comic.comic.first().and_then(|c| c.name.clone());
                    let wantable = unowned(&comic, include).count();
                    let selected = budget.take(wantable);
                    budget.used += selected;
                    row.wantable = Some(wantable);
                    row.selected = Some(selected);
                    row.remaining = Some(wantable - selected);
                }
                Err(e) => row.error = Some(format!("{e:#}")),
            }
        }
        rows.push(row);
    }
    Ok(build(name, rows, mode))
}

async fn add_and_want(run: &AddRun<'_>, budget: &mut WantBudget, row: &mut AddRow) {
    let AddRun {
        m,
        mode,
        poll,
        deadline,
        ..
    } = *run;
    if !row.listing.already_listed {
        let confirmed = match m.add_comic(&row.comic_id).await {
            Ok(()) => listed(m, &row.comic_id, poll, deadline).await,
            Err(e) => Err(e),
        };
        match confirmed {
            Ok(true) => row.listing.added = true,
            Ok(false) => {
                row.pending = Some(DEADLINE_HIT.into());
                return;
            }
            Err(e) => {
                row.error = Some(format!("{e:#}"));
                return;
            }
        }
    }
    if !mode.want {
        return;
    }
    if row.listing.added && budget.take(1) == 0 {
        row.pending = Some(
            "want deferred: this run's search limit is used up; re-run media.unit.want with \
             the same id to queue its issues"
                .into(),
        );
        return;
    }
    let read = if row.listing.already_listed {
        m.comic(&row.comic_id).await.map(|c| Some((c, true)))
    } else {
        imported(m, &row.comic_id, poll, deadline).await
    };
    let result = match read {
        Ok(Some((comic, settled))) => want_issues(comic, settled, run, budget, row).await,
        Ok(None) => {
            row.pending = Some(DEADLINE_HIT.into());
            Ok(())
        }
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        row.error = Some(format!("{e:#}"));
    }
}

pub(crate) fn build(name: &str, series: Vec<AddRow>, mode: AddMode) -> AddReport {
    let AddMode { want, execute } = mode;
    let issues = || series.iter().flat_map(|s| &s.issues);
    AddReport {
        name: name.to_owned(),
        dry_run: !execute,
        want,
        added: series.iter().filter(|s| s.listing.added).count(),
        already_listed: series.iter().filter(|s| s.listing.already_listed).count(),
        queued: issues().filter(|i| i.search_requested).count(),
        series_failed: series.iter().filter(|s| s.error.is_some()).count(),
        issues_failed: issues().filter(|i| i.error.is_some()).count(),
        selected: series.iter().filter_map(|s| s.selected).sum(),
        remaining: series.iter().filter_map(|s| s.remaining).sum(),
        unknown: series
            .iter()
            .filter(|s| want && s.wantable.is_none() && s.error.is_none())
            .count(),
        pending: series.iter().filter(|s| s.pending.is_some()).count(),
        short: series.iter().filter(|s| s.shortfall.is_some()).count(),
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

    fn reply(server: &MockServer, cmd: &str, id: Option<&str>, body: ResponseTemplate) {
        let mut mock = Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", cmd));
        if let Some(id) = id {
            mock = mock.and(query_param("id", id));
        }
        mock.respond_with(body).mount(server);
    }

    fn index_then(
        server: &MockServer,
        before: impl Serialize + Send,
        after: impl Serialize + Send,
    ) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getIndex"))
            .respond_with(ok(before))
            .up_to_n_times(1)
            .mount(server);
        reply(server, "getIndex", None, ok(after));
    }

    fn ok(data: impl Serialize) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"success": true, "data": data}))
    }

    const FAST: Poll = Poll {
        interval: Duration::ZERO,
        attempts: 5,
    };

    const SLOW: Poll = Poll {
        interval: Duration::from_secs(5),
        attempts: 5,
    };

    fn never() -> Deadline {
        Deadline::after(Duration::from_hours(1))
    }

    fn queue_ok(server: &MockServer) {
        reply(
            server,
            "queueIssue",
            None,
            ResponseTemplate::new(200).set_body_string("OK"),
        );
    }

    struct Opts {
        want: bool,
        execute: bool,
        poll: Poll,
        include: IssueInclude,
        max_new: usize,
        deadline: Deadline,
        limit: usize,
        pace: Duration,
    }

    impl Default for Opts {
        fn default() -> Self {
            Self {
                want: true,
                execute: true,
                poll: FAST,
                include: IssueInclude::default(),
                max_new: 5,
                deadline: never(),
                limit: 100,
                pace: Duration::ZERO,
            }
        }
    }

    async fn run_add(m: &Mylar, ids: &[&str], o: Opts) -> Result<AddReport> {
        let ids: Vec<String> = ids.iter().map(|&id| id.into()).collect();
        let run = AddRun {
            m,
            mode: AddMode {
                want: o.want,
                execute: o.execute,
            },
            poll: o.poll,
            include: o.include,
            max_new: o.max_new,
            deadline: &o.deadline,
        };
        add("m", &ids, run, WantBudget::new(o.limit, o.pace)).await
    }

    fn cmds(reqs: &[crate::mock::MockRequest]) -> Vec<String> {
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
    fn add_detects_a_listed_id_with_leading_zeros() {
        crate::mock::run(async {
            let server = MockServer::start();
            reply(&server, "getIndex", None, ok(json!([{"id": "002"}])));
            let r = run_add(
                &client(&server),
                &["2"],
                Opts {
                    want: false,
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.already_listed), (0, 1));
            let sent = cmds(&server.received_requests());
            assert!(!sent.iter().any(|c| c == "addComic"), "{sent:?}");
        });
    }

    #[test]
    fn search_maps_candidates() {
        crate::mock::run(async {
            let server = MockServer::start();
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
                .mount(&server);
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
        });
    }

    #[test]
    fn search_transport_failure_hints_unreachable_or_busy() {
        crate::mock::run(async {
            let m = Mylar::new("http://unreachable.invalid", "KEY", None);
            let err = search("m", &m, "Saga").await.unwrap_err().to_string();
            assert!(err.contains("or unreachable"), "{err}");
            assert!(err.contains("search queue may be busy"), "{err}");
            assert!(!err.contains("KEY"), "{err}");
        });
    }

    #[test]
    fn add_skips_watchlist_ids_and_wants_unowned_issues() {
        crate::mock::run(async {
            let server = MockServer::start();
            index_then(
                &server,
                json!([{"id": "1", "name": "Saga"}]),
                json!([{"id": "1", "name": "Saga"}, {"id": "2"}]),
            );
            reply(&server, "addComic", Some("2"), ok(json!("added")));
            reply(
                &server,
                "getComic",
                Some("1"),
                ok(json!({"issues": [{"id": "10", "number": "1", "status": "Downloaded"}]})),
            );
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
            );
            reply(
                &server,
                "queueIssue",
                Some("20"),
                ResponseTemplate::new(200).set_body_string("OK"),
            );
            reply(
                &server,
                "queueIssue",
                Some("22"),
                ResponseTemplate::new(200).set_body_string("nope"),
            );
            let r = run_add(&client(&server), &["1", "2"], Opts::default())
                .await
                .unwrap();
            assert_eq!(
                (
                    r.added,
                    r.already_listed,
                    r.queued,
                    r.series_failed,
                    r.issues_failed
                ),
                (1, 1, 1, 0, 1)
            );
            assert!(r.series[0].listing.already_listed && !r.series[0].listing.added);
            let s = &r.series[1];
            assert_eq!(s.series.as_deref(), Some("Invincible"));
            let ids: Vec<&str> = s.issues.iter().map(|i| i.issue_id.as_str()).collect();
            assert_eq!(ids, vec!["20", "22"]);
            assert!(s.issues[1].error.is_some());
            let sent = cmds(&server.received_requests());
            assert_eq!(sent.iter().filter(|c| *c == "addComic").count(), 1);
        });
    }

    #[test]
    fn add_without_want_queues_nothing() {
        crate::mock::run(async {
            let server = MockServer::start();
            index_then(&server, json!([]), json!([{"id": "2"}]));
            reply(&server, "addComic", Some("2"), ok(json!("added")));
            let r = run_add(
                &client(&server),
                &["2"],
                Opts {
                    want: false,
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(
                (r.added, r.queued, r.series_failed, r.issues_failed),
                (1, 0, 0, 0)
            );
            let sent = cmds(&server.received_requests());
            assert_eq!(sent, vec!["getIndex", "addComic", "getIndex"]);
        });
    }

    #[test]
    fn add_reports_a_series_with_no_issues_yet() {
        crate::mock::run(async {
            let server = MockServer::start();
            index_then(&server, json!([]), json!([{"id": "2"}]));
            reply(&server, "addComic", Some("2"), ok(json!("added")));
            reply(&server, "getComic", Some("2"), ok(json!({"issues": []})));
            let r = run_add(&client(&server), &["2"], Opts::default())
                .await
                .unwrap();
            assert_eq!((r.added, r.series_failed, r.issues_failed), (1, 1, 0));
            let err = r.series[0].error.as_deref().unwrap();
            assert!(err.contains("re-run media.unit.want"), "{err}");
        });
    }

    #[test]
    fn add_that_never_reaches_the_watchlist_is_a_row_error() {
        crate::mock::run(async {
            let server = MockServer::start();
            reply(&server, "getIndex", None, ok(json!([])));
            reply(&server, "addComic", Some("2"), ok(json!("added")));
            let r = run_add(&client(&server), &["2"], Opts::default())
                .await
                .unwrap();
            assert_eq!((r.added, r.series_failed, r.issues_failed), (0, 1, 0));
            let err = r.series[0].error.as_deref().unwrap();
            assert!(err.contains("never appeared on the watchlist"), "{err}");
            let sent = cmds(&server.received_requests());
            assert!(!sent.iter().any(|c| c == "getComic"), "{sent:?}");
            assert_eq!(sent.iter().filter(|c| *c == "getIndex").count(), 1 + 5);
        });
    }

    #[test]
    fn add_rerun_wants_unowned_issues_of_a_listed_series() {
        crate::mock::run(async {
            let server = MockServer::start();
            reply(&server, "getIndex", None, ok(json!([{"id": "2"}])));
            reply(&server, "getComic", None, issues(3, Some(3)));
            queue_ok(&server);
            let r = run_add(&client(&server), &["2"], Opts::default())
                .await
                .unwrap();
            assert_eq!(
                (
                    r.added,
                    r.already_listed,
                    r.queued,
                    r.series_failed,
                    r.issues_failed
                ),
                (0, 1, 3, 0, 0)
            );
            let sent = cmds(&server.received_requests());
            assert!(!sent.iter().any(|c| c == "addComic"), "{sent:?}");
        });
    }

    #[test]
    fn add_paces_between_queues_across_series_but_not_before_the_first() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            reply(
                &server,
                "getIndex",
                None,
                ok(json!([{"id": "2"}, {"id": "3"}])),
            );
            reply(&server, "getComic", Some("2"), issues(2, Some(2)));
            reply(&server, "getComic", Some("3"), issues(1, Some(1)));
            queue_ok(&server);
            let pace = Duration::from_secs(30);
            let start = tokio::time::Instant::now();
            let r = run_add(
                &client(&server),
                &["2", "3"],
                Opts {
                    pace,
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(r.queued, 3);
            assert_eq!(start.elapsed(), pace * 2);
        });
    }

    #[test]
    fn add_without_want_sends_nothing_for_a_listed_series() {
        crate::mock::run(async {
            let server = MockServer::start();
            reply(&server, "getIndex", None, ok(json!([{"id": "2"}])));
            let r = run_add(
                &client(&server),
                &["2"],
                Opts {
                    want: false,
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.already_listed, r.queued), (0, 1, 0));
            let sent = cmds(&server.received_requests());
            assert_eq!(sent, vec!["getIndex"]);
        });
    }

    #[test]
    fn add_refusal_is_a_row_error() {
        crate::mock::run(async {
            let server = MockServer::start();
            reply(&server, "getIndex", None, ok(json!([])));
            reply(
                &server,
                "addComic",
                Some("2"),
                ResponseTemplate::new(200)
                    .set_body_json(json!({"success": false, "error": {"message": "bad id"}})),
            );
            let r = run_add(&client(&server), &["2"], Opts::default())
                .await
                .unwrap();
            assert_eq!((r.added, r.series_failed, r.issues_failed), (0, 1, 0));
            assert!(r.series[0].error.as_deref().unwrap().contains("bad id"));
        });
    }

    #[test]
    fn build_counts_series_and_issue_failures_apart() {
        let issue = |id: &str, error: Option<&str>| QueuedIssue {
            issue_id: id.into(),
            issue_number: None,
            previous_status: None,
            search_requested: error.is_none(),
            error: error.map(Into::into),
        };
        let row = |id: &str, issues: Vec<QueuedIssue>, error: Option<&str>| AddRow {
            comic_id: id.into(),
            listing: Listing {
                already_listed: false,
                added: true,
            },
            series: None,
            issues,
            wantable: None,
            selected: None,
            remaining: None,
            remaining_partial: false,
            expected: None,
            loaded: None,
            shortfall: None,
            error: error.map(Into::into),
            pending: None,
        };
        let r = build(
            "m",
            vec![
                row("1", vec![], Some("bad id")),
                row(
                    "2",
                    vec![
                        issue("a", Some("nope")),
                        issue("b", Some("nope")),
                        issue("c", None),
                    ],
                    None,
                ),
            ],
            AddMode {
                want: true,
                execute: true,
            },
        );
        assert_eq!((r.series_failed, r.issues_failed, r.queued), (1, 2, 1));
    }

    fn issues(n: usize, total: Option<u32>) -> ResponseTemplate {
        let list: Vec<_> = (0..n)
            .map(|i| json!({"id": format!("i{i}"), "number": i.to_string(), "status": "Skipped"}))
            .collect();
        ok(json!({
            "comic": [{"id": "2", "name": "Detective Comics", "totalIssues": total}],
            "issues": list
        }))
    }

    fn get_comic_once(server: &MockServer, body: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getComic"))
            .respond_with(body)
            .up_to_n_times(1)
            .mount(server);
    }

    fn added(server: &MockServer) {
        index_then(server, json!([]), json!([{"id": "2"}]));
        reply(server, "addComic", Some("2"), ok(json!("added")));
        queue_ok(server);
    }

    #[test]
    fn add_waits_for_a_partial_import_to_complete() {
        crate::mock::run(async {
            let server = MockServer::start();
            added(&server);
            get_comic_once(&server, issues(0, None));
            get_comic_once(&server, issues(2, Some(5)));
            get_comic_once(&server, issues(4, Some(5)));
            reply(&server, "getComic", None, issues(5, Some(5)));
            let r = run_add(&client(&server), &["2"], Opts::default())
                .await
                .unwrap();
            assert_eq!(
                (r.added, r.queued, r.series_failed, r.issues_failed),
                (1, 5, 0, 0)
            );
            let sent = cmds(&server.received_requests());
            assert_eq!(sent.iter().filter(|c| *c == "getComic").count(), 4);
        });
    }

    #[test]
    fn add_reports_a_settled_short_import_as_complete_with_a_shortfall() {
        crate::mock::run(async {
            let server = MockServer::start();
            added(&server);
            reply(&server, "getComic", None, issues(3, Some(10)));
            let r = run_add(&client(&server), &["2"], Opts::default())
                .await
                .unwrap();
            assert_eq!(
                (r.added, r.queued, r.series_failed, r.pending, r.short),
                (1, 3, 0, 0, 1)
            );
            let s = &r.series[0];
            assert_eq!(
                (s.expected, s.loaded, s.shortfall, s.remaining_partial),
                (Some(10), Some(3), Some(7), false)
            );
            let sent = cmds(&server.received_requests());
            assert_eq!(sent.iter().filter(|c| *c == "getComic").count(), 2);
        });
    }

    #[test]
    fn add_reports_an_import_still_rising_at_budget_end_as_pending() {
        crate::mock::run(async {
            let server = MockServer::start();
            added(&server);
            for n in 1..=usize::try_from(FAST.attempts).unwrap() {
                get_comic_once(&server, issues(n, None));
            }
            let r = run_add(&client(&server), &["2"], Opts::default())
                .await
                .unwrap();
            assert_eq!(
                (r.series_failed, r.issues_failed, r.pending, r.short),
                (0, 0, 1, 0)
            );
            let s = &r.series[0];
            let p = s.pending.as_deref().unwrap();
            assert!(
                p.contains("incomplete: 5 of an unknown number of issues loaded"),
                "{p}"
            );
            assert!(s.remaining_partial);
            assert_eq!(s.shortfall, None);
            let sent = cmds(&server.received_requests());
            assert_eq!(
                sent.iter().filter(|c| *c == "getComic").count(),
                usize::try_from(FAST.attempts).unwrap()
            );
        });
    }

    #[test]
    fn dry_run_reads_the_watchlist_only() {
        crate::mock::run(async {
            let server = MockServer::start();
            reply(&server, "getIndex", None, ok(json!([{"id": "1"}])));
            reply(&server, "getComic", Some("1"), issues(3, Some(3)));
            let r = run_add(
                &client(&server),
                &["1", "2"],
                Opts {
                    execute: false,
                    limit: 2,
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert!(r.dry_run);
            assert_eq!((r.added, r.already_listed), (0, 1));
            assert_eq!((r.selected, r.remaining, r.unknown), (2, 1, 1));
            assert_eq!(r.series[1].wantable, None);
            let sent = cmds(&server.received_requests());
            assert_eq!(sent, vec!["getIndex", "getComic"]);
        });
    }

    #[test]
    fn add_limit_spans_ids_and_reports_remaining() {
        crate::mock::run(async {
            let server = MockServer::start();
            reply(
                &server,
                "getIndex",
                None,
                ok(json!([{"id": "1"}, {"id": "2"}, {"id": "3"}])),
            );
            for id in ["1", "2", "3"] {
                reply(&server, "getComic", Some(id), issues(3, Some(3)));
            }
            queue_ok(&server);
            let r = run_add(
                &client(&server),
                &["1", "2", "3"],
                Opts {
                    limit: 4,
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(
                (
                    r.queued,
                    r.selected,
                    r.remaining,
                    r.series_failed,
                    r.issues_failed
                ),
                (4, 4, 5, 0, 0)
            );
            let left: Vec<_> = r.series.iter().map(|s| s.remaining).collect();
            assert_eq!(left, vec![Some(0), Some(2), Some(3)]);
            let sent = cmds(&server.received_requests());
            assert_eq!(sent.iter().filter(|c| *c == "queueIssue").count(), 4);
        });
    }

    #[test]
    fn add_rejects_a_zero_limit() {
        crate::mock::run(async {
            let m = Mylar::new("http://127.0.0.1:1", "KEY", None);
            let err = run_add(
                &m,
                &["1"],
                Opts {
                    limit: 0,
                    ..Opts::default()
                },
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(err.contains("limit"), "{err}");
        });
    }

    async fn queued_by_status(include: IssueInclude) -> Vec<String> {
        let server = MockServer::start();
        reply(&server, "getIndex", None, ok(json!([{"id": "2"}])));
        reply(
            &server,
            "getComic",
            Some("2"),
            ok(json!({
                "comic": [{"id": "2", "totalIssues": 6}],
                "issues": [
                    {"id": "20", "number": "1", "status": "Wanted"},
                    {"id": "21", "number": "2", "status": "Skipped"},
                    {"id": "22", "number": "3", "status": "Failed"},
                    {"id": "23", "number": "4", "status": "Snatched"},
                    {"id": "24", "number": "5", "status": "Ignored"},
                    {"id": "25", "number": "6", "status": "Downloaded"}
                ]
            })),
        );
        queue_ok(&server);
        let r = run_add(
            &client(&server),
            &["2"],
            Opts {
                include,
                ..Opts::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(r.series[0].expected, Some(6));
        r.series[0]
            .issues
            .iter()
            .map(|i| i.issue_id.clone())
            .collect()
    }

    #[test]
    fn add_skips_snatched_and_ignored_by_default() {
        crate::mock::run(async {
            assert_eq!(
                queued_by_status(IssueInclude::default()).await,
                vec!["20", "21", "22"]
            );
        });
    }

    #[test]
    fn add_include_snatched_queues_snatched() {
        crate::mock::run(async {
            let include = IssueInclude {
                snatched: true,
                ignored: false,
            };
            assert_eq!(
                queued_by_status(include).await,
                vec!["20", "21", "22", "23"]
            );
        });
    }

    #[test]
    fn add_include_ignored_queues_ignored() {
        crate::mock::run(async {
            let include = IssueInclude {
                snatched: false,
                ignored: true,
            };
            assert_eq!(
                queued_by_status(include).await,
                vec!["20", "21", "22", "24"]
            );
        });
    }

    #[test]
    fn deadline_stops_polling_and_reports_the_rest_incomplete() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            reply(&server, "getIndex", None, ok(json!([])));
            reply(&server, "addComic", None, ok(json!("added")));
            let r = run_add(
                &client(&server),
                &["2", "3"],
                Opts {
                    poll: SLOW,
                    deadline: Deadline::after(Duration::from_secs(7)),
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.series_failed, r.pending), (0, 0, 2));
            for s in &r.series {
                let p = s.pending.as_deref().unwrap();
                assert!(p.contains("run deadline reached; re-run"), "{p}");
            }
            let sent = cmds(&server.received_requests());
            assert_eq!(sent, vec!["getIndex", "addComic", "getIndex", "getIndex"]);
        });
    }

    #[test]
    fn deadline_during_import_wait_defers_without_failing() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            added(&server);
            reply(&server, "getComic", None, issues(0, None));
            let r = run_add(
                &client(&server),
                &["2"],
                Opts {
                    poll: SLOW,
                    deadline: Deadline::after(Duration::from_secs(7)),
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.series_failed, r.pending), (1, 0, 1));
            let sent = cmds(&server.received_requests());
            assert_eq!(sent.iter().filter(|c| *c == "getComic").count(), 2);
        });
    }

    #[test]
    fn exhausted_budget_skips_the_import_wait() {
        crate::mock::run(async {
            let server = MockServer::start();
            index_then(
                &server,
                json!([{"id": "1"}]),
                json!([{"id": "1"}, {"id": "2"}]),
            );
            reply(&server, "addComic", Some("2"), ok(json!("added")));
            reply(&server, "getComic", Some("1"), issues(3, Some(3)));
            queue_ok(&server);
            let r = run_add(
                &client(&server),
                &["1", "2"],
                Opts {
                    limit: 3,
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(
                (r.added, r.queued, r.series_failed, r.pending),
                (1, 3, 0, 1)
            );
            let p = r.series[1].pending.as_deref().unwrap();
            assert!(p.contains("want deferred"), "{p}");
            let sent = cmds(&server.received_requests());
            assert_eq!(sent.iter().filter(|c| *c == "getComic").count(), 1);
        });
    }

    #[test]
    fn max_new_caps_attempted_adds() {
        crate::mock::run(async {
            let server = MockServer::start();
            index_then(&server, json!([]), json!([{"id": "2"}, {"id": "3"}]));
            reply(&server, "addComic", None, ok(json!("added")));
            let r = run_add(
                &client(&server),
                &["2", "3", "4"],
                Opts {
                    want: false,
                    max_new: 2,
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.pending, r.series_failed), (2, 1, 0));
            let p = r.series[2].pending.as_deref().unwrap();
            assert!(p.contains("not attempted: max_new 2"), "{p}");
            let sent = cmds(&server.received_requests());
            assert_eq!(sent.iter().filter(|c| *c == "addComic").count(), 2);
        });
    }

    #[test]
    fn listed_series_is_read_once() {
        crate::mock::run(async {
            let server = MockServer::start();
            reply(&server, "getIndex", None, ok(json!([{"id": "2"}])));
            reply(&server, "getComic", None, issues(2, None));
            queue_ok(&server);
            let r = run_add(
                &client(&server),
                &["2"],
                Opts {
                    poll: Poll {
                        interval: Duration::from_hours(1),
                        attempts: 5,
                    },
                    ..Opts::default()
                },
            )
            .await
            .unwrap();
            assert_eq!((r.queued, r.series_failed), (2, 0));
            let sent = cmds(&server.received_requests());
            assert_eq!(
                sent,
                vec!["getIndex", "getComic", "queueIssue", "queueIssue"]
            );
        });
    }

    #[test]
    fn add_settled_one_short_of_comicvine_is_complete_with_shortfall_one() {
        crate::mock::run(async {
            let server = MockServer::start();
            added(&server);
            get_comic_once(&server, issues(9, Some(12)));
            reply(&server, "getComic", None, issues(11, Some(12)));
            let r = run_add(&client(&server), &["2"], Opts::default())
                .await
                .unwrap();
            assert_eq!(
                (r.queued, r.series_failed, r.pending, r.short),
                (11, 0, 0, 1)
            );
            let s = &r.series[0];
            assert_eq!(
                (s.expected, s.loaded, s.shortfall, s.error.as_deref()),
                (Some(12), Some(11), Some(1), None)
            );
        });
    }

    #[test]
    fn listed_series_short_read_is_complete_with_shortfall() {
        crate::mock::run(async {
            let server = MockServer::start();
            reply(&server, "getIndex", None, ok(json!([{"id": "2"}])));
            reply(&server, "getComic", None, issues(11, Some(12)));
            queue_ok(&server);
            let r = run_add(&client(&server), &["2"], Opts::default())
                .await
                .unwrap();
            assert_eq!(
                (r.queued, r.series_failed, r.pending, r.short),
                (11, 0, 0, 1)
            );
            let s = &r.series[0];
            assert_eq!(
                (s.loaded, s.shortfall, s.remaining_partial),
                (Some(11), Some(1), false)
            );
        });
    }
}
