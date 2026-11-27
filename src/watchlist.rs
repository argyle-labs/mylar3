use std::collections::BTreeSet;
use std::time::Duration;

use plugin_toolkit::prelude::*;
use plugin_toolkit::serde_json::Value;
use plugin_toolkit::time;

use crate::api::{ComicIssues, FoundComic, IssueState, Mylar};
use crate::issues::{self, Include};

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
    /// Already on the watchlist, so not added again; `want` still queues its unowned issues.
    pub already_listed: bool,
    pub added: bool,
    pub series: Option<String>,
    pub issues: Vec<QueuedIssue>,
    /// Unowned issues found; on a dry run, unknown (`None`) for a series not yet added.
    pub wantable: Option<usize>,
    /// Issues this run queues (or, on a dry run, would queue).
    pub selected: Option<usize>,
    /// Unowned issues left unqueued by the run limit; re-run `series.add` to queue them.
    pub remaining: Option<usize>,
    /// The issue list was still growing when read, so `remaining` undercounts.
    pub remaining_partial: bool,
    /// ComicVine's issue count for the series.
    pub expected: Option<usize>,
    /// Issues Mylar listed when the count was read.
    pub loaded: Option<usize>,
    /// `expected - loaded` once the count settled below it (e.g. a missing or merged ComicVine issue); informational, not an error.
    pub shortfall: Option<usize>,
    pub error: Option<String>,
    /// Work left for a re-run: not attempted past `max_new`, want deferred, import still loading, or run deadline reached.
    pub pending: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddReport {
    pub name: String,
    pub dry_run: bool,
    pub want: bool,
    pub added: usize,
    pub already_listed: usize,
    pub queued: usize,
    /// Series rows with an error: add refused, never listed or no issues.
    pub series_failed: usize,
    /// Issues Mylar's queueIssue refused.
    pub issues_failed: usize,
    /// Issues this run queues (or, on a dry run, would queue), at most `limit`.
    pub selected: usize,
    /// Known unowned issues left for a later run.
    pub remaining: usize,
    /// Series whose counts are unknown until added (dry run only).
    pub unknown: usize,
    /// Series rows with work left for a re-run (`pending`).
    pub pending: usize,
    /// Series whose settled issue count is below ComicVine's (`shortfall`).
    pub short: usize,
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

/// Accepts a bare ComicVine id (`12345`), the volume form (`4050-12345`), or a ComicVine
/// volume URL (`https://comicvine.gamespot.com/invincible/4050-17993/`); the scheme is
/// case-insensitive and optional for the `comicvine.gamespot.com` host.
pub fn comic_ids(ids: &[String]) -> Result<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in split_all(ids)? {
        let id = raw.trim();
        if id.is_empty() {
            continue;
        }
        let id = if is_url(id) { volume_from_url(id)? } else { id };
        let id = id.strip_prefix("4050-").unwrap_or(id).trim();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            bail!("'{}' is not a ComicVine volume id", raw.trim());
        }
        let id = canonical(id);
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    if out.is_empty() {
        bail!("give at least one ComicVine id");
    }
    Ok(out)
}

fn is_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let host = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"));
    if host.is_some() {
        return true;
    }
    let host = lower.strip_prefix("www.").unwrap_or(&lower);
    host.starts_with("comicvine.gamespot.com/") || host == "comicvine.gamespot.com"
}

fn split_all(ids: &[String]) -> Result<Vec<&str>> {
    let mut out = Vec::new();
    for s in ids {
        out.extend(split_ids(s)?);
    }
    Ok(out)
}

// Commas are legal in a URL query or fragment, so once a URL reaches `?`/`#` only
// another URL ends it. A trailing comma item that looks like an id is ambiguous
// (`?ref=a,2`), so it is rejected rather than silently swallowed.
fn split_ids(s: &str) -> Result<Vec<&str>> {
    let mut out: Vec<&str> = Vec::new();
    let mut start = 0;
    for (i, _) in s.match_indices(',') {
        let cur = s[start..i].trim_start();
        let rest = s[i + 1..].trim_start();
        if is_url(cur) && cur.contains(['?', '#']) && !is_url(rest) {
            continue;
        }
        out.push(&s[start..i]);
        start = i + 1;
    }
    out.push(&s[start..]);
    for tok in &out {
        let tok = tok.trim();
        let Some(q) = tok.find(['?', '#']) else {
            continue;
        };
        if !is_url(tok) {
            continue;
        }
        if let Some((_, tail)) = tok[q..].rsplit_once(',') {
            let tail = tail.trim();
            let digits = tail.strip_prefix("4050-").unwrap_or(tail);
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                bail!(
                    "'{tok}' is ambiguous: '{tail}' could be part of the URL or a separate id; \
                     pass '{tail}' with its own --id or before the URL"
                );
            }
        }
    }
    Ok(out)
}

fn volume_from_url(url: &str) -> Result<&str> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    match path.split('/').find(|seg| seg.starts_with("4050-")) {
        Some(seg) => Ok(seg),
        None => bail!("'{url}' is not a ComicVine volume URL; give a volume (4050-) URL or id"),
    }
}

fn canonical(id: &str) -> String {
    match id.trim_start_matches('0') {
        "" => "0".to_string(),
        id => id.to_string(),
    }
}

/// How long `add` waits for Mylar's background ComicVine import to fill in a series.
#[derive(Debug, Clone, Copy)]
pub struct Poll {
    pub interval: Duration,
    pub attempts: u32,
}

pub const IMPORT_POLL: Poll = Poll {
    interval: Duration::from_secs(5),
    attempts: 60,
};

fn total(comic: &ComicIssues) -> Option<usize> {
    comic.comic.first()?.total_issues
}

/// Default overall `series.add` run time; orca kills an invoke at `ORCA_PLUGIN_MAX_INVOKE_SECS` (3600s by default) and the report is lost.
pub const DEFAULT_DEADLINE_SECS: u64 = 20 * 60;
pub const MAX_DEADLINE_SECS: u64 = 50 * 60;

pub fn run_deadline(secs: u64) -> Duration {
    Duration::from_secs(secs.clamp(1, MAX_DEADLINE_SECS))
}

/// The run deadline, injectable because `time::Deadline` reads the real clock.
pub trait Expiry: Sync {
    fn expired(&self) -> bool;
}

impl Expiry for time::Deadline {
    fn expired(&self) -> bool {
        self.reached()
    }
}

const DEADLINE_HIT: &str =
    "incomplete: run deadline reached; re-run mylar3.series.add with the same ids to continue";

/// `addComic` returns before the import finishes, so a single read can see a partial list.
/// Returns the last read and whether the issue count settled within the poll budget,
/// or `None` once the run deadline is reached.
async fn imported(
    m: &Mylar,
    comic_id: &str,
    poll: Poll,
    deadline: &dyn Expiry,
) -> Result<Option<(ComicIssues, bool)>> {
    let mut last = None;
    let mut attempt = 1;
    loop {
        let comic = m.comic(comic_id).await?;
        let n = comic.issues.len();
        if n > 0 && (total(&comic).is_some_and(|t| n >= t) || last == Some(n)) {
            return Ok(Some((comic, true)));
        }
        if attempt >= poll.attempts {
            return Ok(Some((comic, false)));
        }
        if deadline.expired() {
            return Ok(None);
        }
        last = Some(n);
        attempt += 1;
        time::sleep(poll.interval).await;
    }
}

/// `addComic` only queues the add, so success means nothing until the series shows up in `getIndex`.
/// `Ok(false)` once the run deadline is reached first.
async fn listed(m: &Mylar, comic_id: &str, poll: Poll, deadline: &dyn Expiry) -> Result<bool> {
    for attempt in 1..=poll.attempts {
        if m.index()
            .await?
            .iter()
            .any(|s| s.id.as_deref().map(canonical).as_deref() == Some(comic_id))
        {
            return Ok(true);
        }
        if deadline.expired() {
            return Ok(false);
        }
        if attempt < poll.attempts {
            time::sleep(poll.interval).await;
        }
    }
    bail!("Mylar accepted addComic but the series never appeared on the watchlist")
}

/// Caps and paces `queueIssue` calls across every id in one `add` run.
pub struct Budget {
    limit: usize,
    pace: Duration,
    used: usize,
}

impl Budget {
    pub fn new(limit: usize, pace: Duration) -> Self {
        Budget {
            limit,
            pace,
            used: 0,
        }
    }

    fn take(&self, wantable: usize) -> usize {
        wantable.min(self.limit.saturating_sub(self.used))
    }
}

fn unowned(comic: &ComicIssues, include: Include) -> impl Iterator<Item = (&IssueState, String)> {
    comic.issues.iter().filter_map(move |i| {
        if !issues::wantable(i.status.as_deref(), include) {
            return None;
        }
        Some((i, i.id.clone()?))
    })
}

async fn want_issues(
    comic: ComicIssues,
    settled: bool,
    m: &Mylar,
    budget: &mut Budget,
    include: Include,
    deadline: &dyn Expiry,
    row: &mut AddRow,
) -> Result<()> {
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
        if deadline.expired() {
            row.selected = Some(queued);
            row.remaining = Some(row.wantable.unwrap_or(0) - queued);
            row.pending = Some(DEADLINE_HIT.into());
            return Ok(());
        }
        // Each queueIssue is an indexer search; back-to-back calls trip indexer rate limits.
        if budget.used > 0 && !budget.pace.is_zero() {
            time::sleep(budget.pace).await;
        }
        budget.used += 1;
        let status = i.status.as_deref().map(str::trim);
        let result = m.queue_issue(&issue_id).await;
        row.issues.push(QueuedIssue {
            issue_id,
            issue_number: i.number.clone(),
            previous_status: status.map(str::to_string),
            search_requested: result.is_ok(),
            error: result.err().map(|e| format!("{e:#}")),
        });
    }
    if loaded > 0 && !settled {
        let of = expected.map_or_else(|| "an unknown number of".into(), |t| t.to_string());
        row.pending = Some(format!(
            "incomplete: {loaded} of {of} issues loaded and still rising; once its ComicVine \
             refresh finishes, re-run mylar3.series.add with the same id to queue the rest"
        ));
        return Ok(());
    }
    if loaded > 0 {
        row.shortfall = expected.filter(|&t| t > loaded).map(|t| t - loaded);
    }
    if loaded == 0 {
        bail!(
            "Mylar lists no issues to want yet; once its ComicVine refresh finishes, re-run \
             mylar3.series.add with the same id to queue them"
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn add(
    name: &str,
    m: &Mylar,
    ids: &[String],
    want: bool,
    execute: bool,
    poll: Poll,
    mut budget: Budget,
    include: Include,
    max_new: usize,
    deadline: &dyn Expiry,
) -> Result<AddReport> {
    let ids = comic_ids(ids)?;
    if budget.limit == 0 {
        bail!("limit must be at least 1");
    }
    let on_list: BTreeSet<String> = m
        .index()
        .await?
        .into_iter()
        .filter_map(|s| s.id.as_deref().map(canonical))
        .collect();
    let mut rows = Vec::new();
    let mut new = 0;
    for id in ids {
        let mut row = AddRow {
            already_listed: on_list.contains(&id),
            comic_id: id,
            added: false,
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
            if !row.already_listed && new >= max_new {
                row.pending = Some(format!(
                    "not attempted: max_new {max_new} new series per run reached; re-run \
                     mylar3.series.add with the same ids to add it"
                ));
            } else if deadline.expired() {
                row.pending = Some(DEADLINE_HIT.into());
            } else {
                add_and_want(m, poll, &mut budget, include, want, deadline, &mut row).await;
            }
            if !row.already_listed && row.pending.as_deref() != Some(DEADLINE_HIT) {
                new += 1;
            }
        } else if want && row.already_listed {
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
    Ok(build(name, rows, want, execute))
}

async fn add_and_want(
    m: &Mylar,
    poll: Poll,
    budget: &mut Budget,
    include: Include,
    want: bool,
    deadline: &dyn Expiry,
    row: &mut AddRow,
) {
    if !row.already_listed {
        let confirmed = match m.add_comic(&row.comic_id).await {
            Ok(()) => listed(m, &row.comic_id, poll, deadline).await,
            Err(e) => Err(e),
        };
        match confirmed {
            Ok(true) => row.added = true,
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
    if !want {
        return;
    }
    if row.added && budget.take(1) == 0 {
        row.pending = Some(
            "want deferred: this run's search limit is used up; re-run mylar3.series.add with \
             the same id to queue its issues"
                .into(),
        );
        return;
    }
    // A listed series was imported on an earlier run, so one read is the whole list.
    let read = if row.already_listed {
        m.comic(&row.comic_id).await.map(|c| Some((c, true)))
    } else {
        imported(m, &row.comic_id, poll, deadline).await
    };
    let result = match read {
        Ok(Some((comic, settled))) => {
            want_issues(comic, settled, m, budget, include, deadline, row).await
        }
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

pub fn build(name: &str, series: Vec<AddRow>, want: bool, execute: bool) -> AddReport {
    let issues = || series.iter().flat_map(|s| &s.issues);
    AddReport {
        name: name.to_string(),
        dry_run: !execute,
        want,
        added: series.iter().filter(|s| s.added).count(),
        already_listed: series.iter().filter(|s| s.already_listed).count(),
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
    use std::sync::atomic::{AtomicUsize, Ordering};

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

    /// The watchlist before `addComic`, then with the added series on it.
    async fn index_then(server: &MockServer, before: Value, after: Value) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getIndex"))
            .respond_with(ok(before))
            .up_to_n_times(1)
            .mount(server)
            .await;
        reply(server, "getIndex", None, ok(after)).await;
    }

    fn ok(data: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"success": true, "data": data}))
    }

    const FAST: Poll = Poll {
        interval: Duration::ZERO,
        attempts: 5,
    };

    /// Reports unexpired for the first `after` checks, expired from then on.
    struct Checks {
        after: usize,
        seen: AtomicUsize,
    }

    impl Expiry for Checks {
        fn expired(&self) -> bool {
            self.seen.fetch_add(1, Ordering::SeqCst) >= self.after
        }
    }

    fn expires_after(after: usize) -> Checks {
        Checks {
            after,
            seen: AtomicUsize::new(0),
        }
    }

    static NEVER: Checks = Checks {
        after: usize::MAX,
        seen: AtomicUsize::new(0),
    };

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
    fn ids_accept_comicvine_volume_urls() {
        let ids = comic_ids(&[
            "https://comicvine.gamespot.com/invincible/4050-17993/".into(),
            "http://comicvine.gamespot.com/saga/4050-48771".into(),
            "https://comicvine.gamespot.com/x/4050-0042/?utm_source=a&b=4000-1".into(),
        ])
        .unwrap();
        assert_eq!(ids, vec!["17993", "48771", "42"]);
    }

    #[test]
    fn ids_keep_commas_inside_a_url_query() {
        let ids = comic_ids(&[
            "678,https://comicvine.gamespot.com/x/4050-17993/?a=1,b,https://comicvine.gamespot.com/y/4050-48771/#c,d".into(),
            "9".into(),
        ])
        .unwrap();
        assert_eq!(ids, vec!["678", "17993", "48771", "9"]);
        assert_eq!(comic_ids(&["1,2,3".into()]).unwrap(), vec!["1", "2", "3"]);
        let ids = comic_ids(&["https://comicvine.gamespot.com/x/4050-17993/,5".into()]).unwrap();
        assert_eq!(ids, vec!["17993", "5"]);
        let ids = comic_ids(&[
            "https://comicvine.gamespot.com/x/4050-1/?a=1,b,https://comicvine.gamespot.com/y/4050-9/".into(),
        ])
        .unwrap();
        assert_eq!(ids, vec!["1", "9"]);
    }

    #[test]
    fn ids_reject_an_id_swallowed_by_a_url_query() {
        for input in [
            "https://comicvine.gamespot.com/x/4050-1/?ref=a,2",
            "https://comicvine.gamespot.com/x/4050-1/#frag,4050-5",
        ] {
            let err = comic_ids(&[input.into()]).unwrap_err().to_string();
            assert!(err.contains(input), "{err}");
            assert!(err.contains("--id"), "{err}");
        }
    }

    #[test]
    fn ids_reject_non_volume_urls() {
        let err = comic_ids(&["https://comicvine.gamespot.com/invincible-1/4000-33017/".into()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("volume (4050-) URL or id"), "{err}");
        assert!(
            comic_ids(&["https://comicvine.gamespot.com/mark-grayson/4005-11/".into()]).is_err()
        );
    }

    #[test]
    fn ids_accept_any_case_and_schemeless_urls() {
        let ids = comic_ids(&[
            "HTTPS://comicvine.gamespot.com/x/4050-1/".into(),
            "comicvine.gamespot.com/x/4050-2/".into(),
            "WWW.ComicVine.gamespot.com/x/4050-3".into(),
        ])
        .unwrap();
        assert_eq!(ids, vec!["1", "2", "3"]);
        let ids = comic_ids(&[
            "comicvine.gamespot.com/x/4050-4/?a=1,b,www.comicvine.gamespot.com/y/4050-5/".into(),
        ])
        .unwrap();
        assert_eq!(ids, vec!["4", "5"]);
        assert!(comic_ids(&["comicvine.gamespot.com/x/4050-1/?ref=a,2".into()]).is_err());
        let err = comic_ids(&["comicvine.gamespot.com/x/4000-5/".into()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("volume (4050-) URL or id"), "{err}");
    }

    #[test]
    fn ids_reject_a_bare_volume_prefix() {
        let err = comic_ids(&["4050-".into()]).unwrap_err().to_string();
        assert!(err.contains("'4050-'"), "{err}");
        assert!(comic_ids(&["4050- ".into(), "1".into()]).is_err());
    }

    #[test]
    fn ids_dedupe_on_canonical_form() {
        let ids = comic_ids(&["012345, 12345".into(), "4050-0012345".into()]).unwrap();
        assert_eq!(ids, vec!["12345"]);
        assert_eq!(comic_ids(&["000".into()]).unwrap(), vec!["0"]);
    }

    #[test]
    fn add_detects_a_listed_id_with_leading_zeros() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([{"id": "002"}]))).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                false,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.already_listed), (0, 1));
            let sent = cmds(&server.received_requests().await.unwrap());
            assert!(!sent.iter().any(|c| c == "addComic"), "{sent:?}");
        })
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
    fn search_transport_failure_hints_unreachable_or_busy() {
        crate::mock::run(async {
            let m = Mylar::new("http://unreachable.invalid", "KEY", None);
            let err = search("m", &m, "Saga").await.unwrap_err().to_string();
            assert!(err.contains("or unreachable"), "{err}");
            assert!(err.contains("search queue may be busy"), "{err}");
            assert!(!err.contains("KEY"), "{err}");
        })
    }

    #[test]
    fn add_skips_watchlist_ids_and_wants_unowned_issues() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            index_then(
                &server,
                json!([{"id": "1", "name": "Saga"}]),
                json!([{"id": "1", "name": "Saga"}, {"id": "2"}]),
            )
            .await;
            reply(&server, "addComic", Some("2"), ok(json!("added"))).await;
            reply(
                &server,
                "getComic",
                Some("1"),
                ok(json!({"issues": [{"id": "10", "number": "1", "status": "Downloaded"}]})),
            )
            .await;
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
            let r = add(
                "m",
                &client(&server),
                &["1".into(), "2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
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
            assert!(r.series[0].already_listed && !r.series[0].added);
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
            index_then(&server, json!([]), json!([{"id": "2"}])).await;
            reply(&server, "addComic", Some("2"), ok(json!("added"))).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                false,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!(
                (r.added, r.queued, r.series_failed, r.issues_failed),
                (1, 0, 0, 0)
            );
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent, vec!["getIndex", "addComic", "getIndex"]);
        })
    }

    #[test]
    fn add_reports_a_series_with_no_issues_yet() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            index_then(&server, json!([]), json!([{"id": "2"}])).await;
            reply(&server, "addComic", Some("2"), ok(json!("added"))).await;
            reply(&server, "getComic", Some("2"), ok(json!({"issues": []}))).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.series_failed, r.issues_failed), (1, 1, 0));
            let err = r.series[0].error.as_deref().unwrap();
            assert!(err.contains("re-run mylar3.series.add"), "{err}");
        })
    }

    #[test]
    fn add_that_never_reaches_the_watchlist_is_a_row_error() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([]))).await;
            reply(&server, "addComic", Some("2"), ok(json!("added"))).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.series_failed, r.issues_failed), (0, 1, 0));
            let err = r.series[0].error.as_deref().unwrap();
            assert!(err.contains("never appeared on the watchlist"), "{err}");
            let sent = cmds(&server.received_requests().await.unwrap());
            assert!(!sent.iter().any(|c| c == "getComic"), "{sent:?}");
            assert_eq!(sent.iter().filter(|c| *c == "getIndex").count(), 1 + 5);
        })
    }

    #[test]
    fn add_rerun_wants_unowned_issues_of_a_listed_series() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([{"id": "2"}]))).await;
            reply(&server, "getComic", None, issues(3, Some(3))).await;
            reply(
                &server,
                "queueIssue",
                None,
                ResponseTemplate::new(200).set_body_string("OK"),
            )
            .await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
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
            let sent = cmds(&server.received_requests().await.unwrap());
            assert!(!sent.iter().any(|c| c == "addComic"), "{sent:?}");
        })
    }

    #[test]
    fn add_paces_between_queues_across_series_but_not_before_the_first() {
        crate::mock::run_paused(async {
            let server = MockServer::start().await;
            reply(
                &server,
                "getIndex",
                None,
                ok(json!([{"id": "2"}, {"id": "3"}])),
            )
            .await;
            reply(&server, "getComic", Some("2"), issues(2, Some(2))).await;
            reply(&server, "getComic", Some("3"), issues(1, Some(1))).await;
            reply(
                &server,
                "queueIssue",
                None,
                ResponseTemplate::new(200).set_body_string("OK"),
            )
            .await;
            let pace = Duration::from_secs(30);
            let start = tokio::time::Instant::now();
            let r = add(
                "m",
                &client(&server),
                &["2".into(), "3".into()],
                true,
                true,
                FAST,
                Budget::new(100, pace),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!(r.queued, 3);
            assert_eq!(start.elapsed(), pace * 2);
        })
    }

    #[test]
    fn add_without_want_sends_nothing_for_a_listed_series() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([{"id": "2"}]))).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                false,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.already_listed, r.queued), (0, 1, 0));
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent, vec!["getIndex"]);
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
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.series_failed, r.issues_failed), (0, 1, 0));
            assert!(r.series[0].error.as_deref().unwrap().contains("bad id"));
        })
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
            already_listed: false,
            added: true,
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
            true,
            true,
        );
        assert_eq!((r.series_failed, r.issues_failed, r.queued), (1, 2, 1));
    }

    fn issues(n: usize, total: Option<u32>) -> ResponseTemplate {
        let list: Vec<Value> = (0..n)
            .map(|i| json!({"id": format!("i{i}"), "number": i.to_string(), "status": "Skipped"}))
            .collect();
        ok(json!({
            "comic": [{"id": "2", "name": "Detective Comics", "totalIssues": total}],
            "issues": list
        }))
    }

    async fn get_comic_once(server: &MockServer, body: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getComic"))
            .respond_with(body)
            .up_to_n_times(1)
            .mount(server)
            .await;
    }

    async fn added(server: &MockServer) {
        index_then(server, json!([]), json!([{"id": "2"}])).await;
        reply(server, "addComic", Some("2"), ok(json!("added"))).await;
        reply(
            server,
            "queueIssue",
            None,
            ResponseTemplate::new(200).set_body_string("OK"),
        )
        .await;
    }

    #[test]
    fn add_waits_for_a_partial_import_to_complete() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            added(&server).await;
            get_comic_once(&server, issues(0, None)).await;
            get_comic_once(&server, issues(2, Some(5))).await;
            get_comic_once(&server, issues(4, Some(5))).await;
            reply(&server, "getComic", None, issues(5, Some(5))).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!(
                (r.added, r.queued, r.series_failed, r.issues_failed),
                (1, 5, 0, 0)
            );
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent.iter().filter(|c| *c == "getComic").count(), 4);
        })
    }

    #[test]
    fn add_reports_a_settled_short_import_as_complete_with_a_shortfall() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            added(&server).await;
            reply(&server, "getComic", None, issues(3, Some(10))).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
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
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent.iter().filter(|c| *c == "getComic").count(), 2);
        })
    }

    #[test]
    fn add_reports_an_import_still_rising_at_budget_end_as_pending() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            added(&server).await;
            for n in 1..=FAST.attempts as usize {
                get_comic_once(&server, issues(n, None)).await;
            }
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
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
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(
                sent.iter().filter(|c| *c == "getComic").count(),
                FAST.attempts as usize
            );
        })
    }

    #[test]
    fn dry_run_reads_the_watchlist_only() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([{"id": "1"}]))).await;
            reply(&server, "getComic", Some("1"), issues(3, Some(3))).await;
            let r = add(
                "m",
                &client(&server),
                &["1".into(), "2".into()],
                true,
                false,
                FAST,
                Budget::new(2, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert!(r.dry_run);
            assert_eq!((r.added, r.already_listed), (0, 1));
            assert_eq!((r.selected, r.remaining, r.unknown), (2, 1, 1));
            assert_eq!(r.series[1].wantable, None);
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent, vec!["getIndex", "getComic"]);
        })
    }

    #[test]
    fn add_limit_spans_ids_and_reports_remaining() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(
                &server,
                "getIndex",
                None,
                ok(json!([{"id": "1"}, {"id": "2"}, {"id": "3"}])),
            )
            .await;
            for id in ["1", "2", "3"] {
                reply(&server, "getComic", Some(id), issues(3, Some(3))).await;
            }
            reply(
                &server,
                "queueIssue",
                None,
                ResponseTemplate::new(200).set_body_string("OK"),
            )
            .await;
            let r = add(
                "m",
                &client(&server),
                &["1".into(), "2".into(), "3".into()],
                true,
                true,
                FAST,
                Budget::new(4, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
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
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent.iter().filter(|c| *c == "queueIssue").count(), 4);
        })
    }

    #[test]
    fn add_rejects_a_zero_limit() {
        crate::mock::run(async {
            let m = Mylar::new("http://127.0.0.1:1", "KEY", None);
            let err = add(
                "m",
                &m,
                &["1".into()],
                true,
                true,
                FAST,
                Budget::new(0, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(err.contains("limit"), "{err}");
        })
    }

    async fn queued_by_status(include: Include) -> Vec<String> {
        let server = MockServer::start().await;
        reply(&server, "getIndex", None, ok(json!([{"id": "2"}]))).await;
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
        )
        .await;
        reply(
            &server,
            "queueIssue",
            None,
            ResponseTemplate::new(200).set_body_string("OK"),
        )
        .await;
        let r = add(
            "m",
            &client(&server),
            &["2".into()],
            true,
            true,
            FAST,
            Budget::new(100, Duration::ZERO),
            include,
            5,
            &NEVER,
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
                queued_by_status(Include::default()).await,
                vec!["20", "21", "22"]
            );
        })
    }

    #[test]
    fn add_include_snatched_queues_snatched() {
        crate::mock::run(async {
            let include = Include {
                snatched: true,
                ignored: false,
            };
            assert_eq!(
                queued_by_status(include).await,
                vec!["20", "21", "22", "23"]
            );
        })
    }

    #[test]
    fn add_include_ignored_queues_ignored() {
        crate::mock::run(async {
            let include = Include {
                snatched: false,
                ignored: true,
            };
            assert_eq!(
                queued_by_status(include).await,
                vec!["20", "21", "22", "24"]
            );
        })
    }

    #[test]
    fn deadline_stops_polling_and_reports_the_rest_incomplete() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([]))).await;
            reply(&server, "addComic", None, ok(json!("added"))).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into(), "3".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &expires_after(2),
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.series_failed, r.pending), (0, 0, 2));
            for s in &r.series {
                let p = s.pending.as_deref().unwrap();
                assert!(p.contains("run deadline reached; re-run"), "{p}");
            }
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent, vec!["getIndex", "addComic", "getIndex", "getIndex"]);
        })
    }

    #[test]
    fn deadline_during_import_wait_defers_without_failing() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            added(&server).await;
            reply(&server, "getComic", None, issues(0, None)).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &expires_after(2),
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.series_failed, r.pending), (1, 0, 1));
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent.iter().filter(|c| *c == "getComic").count(), 2);
        })
    }

    #[test]
    fn exhausted_budget_skips_the_import_wait() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            index_then(
                &server,
                json!([{"id": "1"}]),
                json!([{"id": "1"}, {"id": "2"}]),
            )
            .await;
            reply(&server, "addComic", Some("2"), ok(json!("added"))).await;
            reply(&server, "getComic", Some("1"), issues(3, Some(3))).await;
            reply(
                &server,
                "queueIssue",
                None,
                ResponseTemplate::new(200).set_body_string("OK"),
            )
            .await;
            let r = add(
                "m",
                &client(&server),
                &["1".into(), "2".into()],
                true,
                true,
                FAST,
                Budget::new(3, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!(
                (r.added, r.queued, r.series_failed, r.pending),
                (1, 3, 0, 1)
            );
            let p = r.series[1].pending.as_deref().unwrap();
            assert!(p.contains("want deferred"), "{p}");
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent.iter().filter(|c| *c == "getComic").count(), 1);
        })
    }

    #[test]
    fn max_new_caps_attempted_adds() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            index_then(&server, json!([]), json!([{"id": "2"}, {"id": "3"}])).await;
            reply(&server, "addComic", None, ok(json!("added"))).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into(), "3".into(), "4".into()],
                false,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                2,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!((r.added, r.pending, r.series_failed), (2, 1, 0));
            let p = r.series[2].pending.as_deref().unwrap();
            assert!(p.contains("not attempted: max_new 2"), "{p}");
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(sent.iter().filter(|c| *c == "addComic").count(), 2);
        })
    }

    #[test]
    fn listed_series_is_read_once() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([{"id": "2"}]))).await;
            reply(&server, "getComic", None, issues(2, None)).await;
            reply(
                &server,
                "queueIssue",
                None,
                ResponseTemplate::new(200).set_body_string("OK"),
            )
            .await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                Poll {
                    interval: Duration::from_secs(3600),
                    attempts: 5,
                },
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
            .await
            .unwrap();
            assert_eq!((r.queued, r.series_failed), (2, 0));
            let sent = cmds(&server.received_requests().await.unwrap());
            assert_eq!(
                sent,
                vec!["getIndex", "getComic", "queueIssue", "queueIssue"]
            );
        })
    }

    #[test]
    fn add_settled_one_short_of_comicvine_is_complete_with_shortfall_one() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            added(&server).await;
            get_comic_once(&server, issues(9, Some(12))).await;
            reply(&server, "getComic", None, issues(11, Some(12))).await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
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
        })
    }

    #[test]
    fn listed_series_short_read_is_complete_with_shortfall() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            reply(&server, "getIndex", None, ok(json!([{"id": "2"}]))).await;
            reply(&server, "getComic", None, issues(11, Some(12))).await;
            reply(
                &server,
                "queueIssue",
                None,
                ResponseTemplate::new(200).set_body_string("OK"),
            )
            .await;
            let r = add(
                "m",
                &client(&server),
                &["2".into()],
                true,
                true,
                FAST,
                Budget::new(100, Duration::ZERO),
                Include::default(),
                5,
                &NEVER,
            )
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
        })
    }
}
