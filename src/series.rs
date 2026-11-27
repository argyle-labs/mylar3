use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use plugin_toolkit::prelude::*;
use plugin_toolkit::reactor;

use crate::api::{IssueState, Mylar, Series};
use crate::issues;

const HAVE: &[&str] = &["Downloaded", "Archived"];
const SNATCHED: &str = "Snatched";
const IGNORED: &str = "Ignored";
const READ_CONCURRENCY: usize = 4;
const MAX_GAP_RANGES: usize = 50;
const SPARSE_SLACK: i64 = 10;
const SMALL_SERIES: usize = 10;
const SMALL_SERIES_SPAN: i64 = 100;
const MAX_OUTLIERS: usize = 3;
const NO_ID: &str = "Mylar returned this issue without an IssueID; refresh the series in Mylar";
const NO_NUMBER: &str = "Mylar returned this annual without a number, which its annual queue needs; refresh the series in Mylar";

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusCount {
    pub status: String,
    pub count: usize,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingIssue {
    pub issue_id: Option<String>,
    pub issue_number: Option<String>,
    pub status: String,
}

#[orca_struct]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumberRange {
    pub from: i64,
    pub to: i64,
}

#[orca_struct]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gaps {
    /// Runs of whole numbers with no issue row, at most `MAX_GAP_RANGES`.
    pub ranges: Vec<NumberRange>,
    /// Whole numbers missing across every range, including any truncated away.
    pub missing: usize,
    pub truncated: bool,
    /// Numbering spans far more than the issue count, so gaps are not listed.
    pub renumbered_or_sparse: Option<NumberRange>,
    /// Numbers far past the known issue total, left out of the gap ranges.
    pub outliers: Vec<i64>,
}

#[orca_struct]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnnualAudit {
    pub total_annuals: usize,
    pub by_status: Vec<StatusCount>,
    /// Annuals not Downloaded, Archived, Snatched or Ignored.
    pub missing: Vec<MissingIssue>,
    pub in_flight: Vec<MissingIssue>,
    pub ignored: Vec<MissingIssue>,
    /// Missing annuals Mylar returned without an IssueID; `want` cannot queue them.
    pub no_id: usize,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesAudit {
    pub comic_id: String,
    pub series: Option<String>,
    pub total_issues: usize,
    pub by_status: Vec<StatusCount>,
    /// Issues not Downloaded, Archived, Snatched or Ignored.
    pub missing: Vec<MissingIssue>,
    /// Snatched issues still downloading or awaiting post-processing.
    pub in_flight: Vec<MissingIssue>,
    /// Issues the user marked Ignored.
    pub ignored: Vec<MissingIssue>,
    /// Missing issues Mylar returned without an IssueID; `want` cannot queue them.
    pub no_id: usize,
    /// Non-negative whole numbers between the lowest and highest issue with no issue row.
    pub gaps: Gaps,
    /// The series' annuals, numbered apart from its issues, so no gaps are computed.
    pub annuals: AnnualAudit,
    /// No missing issue, numbering gap, renumbered/sparse numbering or missing annual.
    pub complete: bool,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesError {
    pub comic_id: String,
    pub series: Option<String>,
    pub error: String,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditReport {
    pub name: String,
    pub series_checked: usize,
    /// Series with a missing issue, a numbering gap, renumbered/sparse numbering or a missing annual.
    pub incomplete: usize,
    pub missing_issues: usize,
    pub in_flight_issues: usize,
    pub ignored_issues: usize,
    pub no_id_issues: usize,
    pub missing_annuals: usize,
    pub in_flight_annuals: usize,
    pub ignored_annuals: usize,
    pub no_id_annuals: usize,
    pub gaps: usize,
    /// Series whose numbering is too sparse to list gaps.
    pub renumbered_or_sparse: usize,
    /// Regular issues only; each series' `annuals.by_status` counts its annuals.
    pub by_status: Vec<StatusCount>,
    pub series: Vec<SeriesAudit>,
    /// Series whose issues could not be read.
    pub errors: Vec<SeriesError>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnrangedIssue {
    pub comic_id: String,
    pub series: Option<String>,
    pub issue_number: Option<String>,
    pub status: String,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WantRow {
    pub comic_id: String,
    pub series: Option<String>,
    pub issue_id: Option<String>,
    pub issue_number: Option<String>,
    pub annual: bool,
    pub previous_status: String,
    /// Mylar marked the issue Wanted and a search was requested.
    pub search_requested: bool,
    pub error: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WantReport {
    pub name: String,
    pub dry_run: bool,
    pub queued: usize,
    pub failed: usize,
    /// Issues and annuals in scope that could be queued.
    pub wantable: usize,
    /// Issues and annuals this run queues (or, on a dry run, would queue), at most `limit`.
    pub selected: usize,
    /// Wantable issues and annuals left for a later run.
    pub remaining: usize,
    pub issues: Vec<WantRow>,
    /// Wantable issues whose number a `from`/`to` range cannot place; not queued.
    pub unranged: Vec<UnrangedIssue>,
    /// Wantable annuals left out because a `from`/`to` range was given.
    pub annuals_excluded: usize,
    /// Series whose issues could not be read.
    pub errors: Vec<SeriesError>,
}

struct Comic {
    target: Target,
    issues: Vec<IssueState>,
    annuals: Vec<IssueState>,
}

struct Read {
    comics: Vec<Comic>,
    errors: Vec<SeriesError>,
}

type Target = (String, Option<String>, Option<usize>);

fn targets(index: &[Series], series: Option<&str>) -> Result<Vec<Target>> {
    match series {
        Some(s) => {
            let id = issues::match_series(index, s)?;
            let found = index.iter().find(|x| x.id.as_deref() == Some(id.as_str()));
            let name = found.and_then(|x| x.name.clone());
            let total = found.and_then(|x| x.total_issues);
            Ok(vec![(id, name, total)])
        }
        None => Ok(index
            .iter()
            .filter_map(|x| x.id.clone().map(|id| (id, x.name.clone(), x.total_issues)))
            .collect()),
    }
}

async fn read(m: &Mylar, series: Option<&str>) -> Result<Read> {
    read_index(m, &m.index().await?, series).await
}

async fn read_index(m: &Mylar, index: &[Series], series: Option<&str>) -> Result<Read> {
    let targets = targets(index, series)?;
    let mut out = Read {
        comics: Vec::new(),
        errors: Vec::new(),
    };
    for chunk in targets.chunks(READ_CONCURRENCY) {
        let got = reactor::join_all(chunk.iter().map(|(id, _, _)| m.comic(id))).await;
        for ((id, name, total), c) in chunk.iter().zip(got) {
            match c {
                Ok(c) => {
                    let total = c.comic.first().and_then(|x| x.total_issues).or(*total);
                    out.comics.push(Comic {
                        target: (id.clone(), name.clone(), total),
                        issues: c.issues,
                        annuals: c.annuals,
                    })
                }
                Err(e) => out.errors.push(SeriesError {
                    comic_id: id.clone(),
                    series: name.clone(),
                    error: format!("{e:#}"),
                }),
            }
        }
    }
    Ok(out)
}

fn status_of(i: &IssueState) -> String {
    i.status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown")
        .to_string()
}

fn have(i: &IssueState) -> bool {
    HAVE.contains(&status_of(i).as_str())
}

/// Which non-missing statuses `want` also re-queues.
#[derive(Debug, Clone, Copy, Default)]
pub struct Include {
    pub snatched: bool,
    pub ignored: bool,
}

fn wantable(i: &IssueState, include: Include) -> bool {
    match status_of(i).as_str() {
        SNATCHED => include.snatched,
        IGNORED => include.ignored,
        _ => !have(i),
    }
}

fn row(i: &IssueState) -> MissingIssue {
    MissingIssue {
        issue_id: i.id.clone(),
        issue_number: i.number.clone(),
        status: status_of(i),
    }
}

fn with_status(issues: &[IssueState], status: &str) -> Vec<MissingIssue> {
    issues
        .iter()
        .filter(|i| status_of(i) == status)
        .map(row)
        .collect()
}

fn counts<'a>(statuses: impl Iterator<Item = &'a str>) -> Vec<StatusCount> {
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    for s in statuses {
        *by.entry(s).or_default() += 1;
    }
    by.into_iter()
        .map(|(status, count)| StatusCount {
            status: status.to_string(),
            count,
        })
        .collect()
}

pub fn gaps(issues: &[IssueState], total_issues: Option<usize>) -> Gaps {
    let whole: BTreeSet<i64> = issues
        .iter()
        .filter_map(|i| i.number.as_deref()?.trim().parse().ok())
        .filter(|n| *n >= 0)
        .collect();
    let (Some(&lo), Some(&hi)) = (whole.first(), whole.last()) else {
        return Gaps::default();
    };
    // A legacy renumbering (1 then 700) or one bad metadata row spans far
    // more numbers than the series has issues; listing those holes is noise.
    let count = total_issues.unwrap_or(issues.len()).max(whole.len()) as i64;
    let limit = 2 * count + SPARSE_SLACK;
    let mut outliers = Vec::new();
    let mut whole = whole;
    if hi - lo + 1 > limit {
        // A new series with few rows has too little history to call sparse;
        // only a span this wide signals renumbering.
        let small =
            total_issues.is_none() && whole.len() < SMALL_SERIES && hi - lo < SMALL_SERIES_SPAN;
        let past: Vec<i64> = match total_issues {
            Some(_) => whole.range(lo + limit..).copied().collect(),
            None => Vec::new(),
        };
        if !past.is_empty() && past.len() <= MAX_OUTLIERS {
            whole.retain(|n| *n < lo + limit);
            outliers = past;
        } else if !small {
            return Gaps {
                renumbered_or_sparse: Some(NumberRange { from: lo, to: hi }),
                ..Gaps::default()
            };
        }
    }
    let mut out = Gaps {
        outliers,
        ..Gaps::default()
    };
    for (&a, &b) in whole.iter().zip(whole.iter().skip(1)) {
        if b - a < 2 {
            continue;
        }
        out.missing += (b - a - 1) as usize;
        if out.ranges.len() == MAX_GAP_RANGES {
            out.truncated = true;
        } else {
            out.ranges.push(NumberRange {
                from: a + 1,
                to: b - 1,
            });
        }
    }
    out
}

fn missing_of(issues: &[IssueState]) -> Vec<MissingIssue> {
    issues
        .iter()
        .filter(|i| wantable(i, Include::default()))
        .map(row)
        .collect()
}

fn status_counts(issues: &[IssueState]) -> Vec<StatusCount> {
    let statuses: Vec<String> = issues.iter().map(status_of).collect();
    counts(statuses.iter().map(String::as_str))
}

pub fn audit_annuals(annuals: &[IssueState]) -> AnnualAudit {
    let missing = missing_of(annuals);
    AnnualAudit {
        total_annuals: annuals.len(),
        by_status: status_counts(annuals),
        no_id: missing.iter().filter(|m| m.issue_id.is_none()).count(),
        missing,
        in_flight: with_status(annuals, SNATCHED),
        ignored: with_status(annuals, IGNORED),
    }
}

pub fn audit_series(
    comic_id: &str,
    series: Option<String>,
    total_issues: Option<usize>,
    issues: &[IssueState],
    annuals: &[IssueState],
) -> SeriesAudit {
    let missing = missing_of(issues);
    let gaps = gaps(issues, total_issues);
    let annuals = audit_annuals(annuals);
    SeriesAudit {
        comic_id: comic_id.to_string(),
        series,
        total_issues: issues.len(),
        by_status: status_counts(issues),
        complete: missing.is_empty()
            && gaps.missing == 0
            && gaps.renumbered_or_sparse.is_none()
            && annuals.missing.is_empty(),
        no_id: missing.iter().filter(|m| m.issue_id.is_none()).count(),
        missing,
        in_flight: with_status(issues, SNATCHED),
        ignored: with_status(issues, IGNORED),
        gaps,
        annuals,
    }
}

pub async fn audit(name: &str, m: &Mylar, series: Option<&str>) -> Result<AuditReport> {
    audit_index(name, m, &m.index().await?, series).await
}

pub async fn audit_index(
    name: &str,
    m: &Mylar,
    index: &[Series],
    series: Option<&str>,
) -> Result<AuditReport> {
    let read = read_index(m, index, series).await?;
    let audits: Vec<SeriesAudit> = read
        .comics
        .iter()
        .map(|c| {
            let (id, n, total) = &c.target;
            audit_series(id, n.clone(), *total, &c.issues, &c.annuals)
        })
        .collect();
    Ok(build_audit(name, audits, read.errors))
}

pub fn build_audit(name: &str, series: Vec<SeriesAudit>, errors: Vec<SeriesError>) -> AuditReport {
    let mut by: BTreeMap<String, usize> = BTreeMap::new();
    for c in series.iter().flat_map(|s| &s.by_status) {
        *by.entry(c.status.clone()).or_default() += c.count;
    }
    AuditReport {
        name: name.to_string(),
        series_checked: series.len(),
        incomplete: series.iter().filter(|s| !s.complete).count(),
        missing_issues: series.iter().map(|s| s.missing.len()).sum(),
        in_flight_issues: series.iter().map(|s| s.in_flight.len()).sum(),
        ignored_issues: series.iter().map(|s| s.ignored.len()).sum(),
        no_id_issues: series.iter().map(|s| s.no_id).sum(),
        missing_annuals: series.iter().map(|s| s.annuals.missing.len()).sum(),
        in_flight_annuals: series.iter().map(|s| s.annuals.in_flight.len()).sum(),
        ignored_annuals: series.iter().map(|s| s.annuals.ignored.len()).sum(),
        no_id_annuals: series.iter().map(|s| s.annuals.no_id).sum(),
        gaps: series.iter().map(|s| s.gaps.missing).sum(),
        renumbered_or_sparse: series
            .iter()
            .filter(|s| s.gaps.renumbered_or_sparse.is_some())
            .count(),
        by_status: by
            .into_iter()
            .map(|(status, count)| StatusCount { status, count })
            .collect(),
        series,
        errors,
    }
}

// Plain decimals only: f64 parsing also takes "nan", "inf" and "1e3".
fn decimal(s: &str) -> Option<f64> {
    let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
    let ok = match s.strip_prefix('-').unwrap_or(s).split_once('.') {
        Some((whole, frac)) => digits(whole) && digits(frac),
        None => digits(s.strip_prefix('-').unwrap_or(s)),
    };
    ok.then(|| s.parse().ok()).flatten()
}

fn issue_number(i: &IssueState) -> Option<f64> {
    match i.number.as_deref()?.trim() {
        "½" | "1/2" => Some(0.5),
        n => decimal(n),
    }
}

fn parse_bound(v: Option<&str>, what: &str) -> Result<Option<f64>> {
    v.map(|s| decimal(s.trim()).ok_or_else(|| anyhow!("{what} '{s}' is not an issue number")))
        .transpose()
}

pub fn pick(
    issues: &[IssueState],
    from: Option<f64>,
    to: Option<f64>,
    include: Include,
) -> impl Iterator<Item = &IssueState> {
    issues
        .iter()
        .filter(move |i| wantable(i, include))
        .filter(move |i| {
            if from.is_none() && to.is_none() {
                return true;
            }
            let Some(n) = issue_number(i) else {
                return false;
            };
            from.is_none_or(|f| n >= f) && to.is_none_or(|t| n <= t)
        })
}

pub fn unranged(
    issues: &[IssueState],
    from: Option<f64>,
    to: Option<f64>,
    include: Include,
) -> impl Iterator<Item = &IssueState> {
    let ranged = from.is_some() || to.is_some();
    issues
        .iter()
        .filter(move |i| ranged && wantable(i, include) && issue_number(i).is_none())
}

#[allow(clippy::too_many_arguments)]
pub async fn want(
    name: &str,
    m: &Mylar,
    series: Option<&str>,
    all: bool,
    from: Option<&str>,
    to: Option<&str>,
    include: Include,
    limit: usize,
    pace: Duration,
    execute: bool,
) -> Result<WantReport> {
    let series = series.map(str::trim).filter(|s| !s.is_empty());
    match (series, all) {
        (Some(_), true) => bail!("give series or all, not both"),
        (None, false) => bail!("give series (name or ComicID) or all"),
        _ => {}
    }
    let from = parse_bound(from, "from")?;
    let to = parse_bound(to, "to")?;
    if limit == 0 {
        bail!("limit must be at least 1");
    }
    let read = read(m, series).await?;
    let ranged = from.is_some() || to.is_some();
    let mut picked = Vec::new();
    let mut unqueueable = Vec::new();
    let mut annuals_excluded = 0;
    for c in &read.comics {
        let (comic_id, series, _) = &c.target;
        let issues = pick(&c.issues, from, to, include).map(|i| (i, false));
        // Annuals number their own sequence, so a range over the series' issue numbers excludes them.
        let annuals = c.annuals.iter().filter(|i| wantable(i, include));
        if ranged {
            annuals_excluded += annuals.clone().count();
        }
        let annuals = annuals.filter(|_| !ranged).map(|i| (i, true));
        for (i, annual) in issues.chain(annuals) {
            match (i.id.clone(), annual && i.number.is_none()) {
                (Some(_), true) => unqueueable.push((comic_id, series, i, annual, NO_NUMBER)),
                (Some(id), false) => picked.push((comic_id, series, i, annual, id)),
                (None, _) => unqueueable.push((comic_id, series, i, annual, NO_ID)),
            }
        }
    }
    let unranged = read
        .comics
        .iter()
        .flat_map(|c| {
            let (comic_id, series, _) = &c.target;
            unranged(&c.issues, from, to, include).map(move |i| UnrangedIssue {
                comic_id: comic_id.clone(),
                series: series.clone(),
                issue_number: i.number.clone(),
                status: status_of(i),
            })
        })
        .collect();
    let wantable = picked.len();
    let mut rows = Vec::new();
    for (n, (comic_id, series, i, annual, issue_id)) in picked.into_iter().take(limit).enumerate() {
        let (search_requested, error) = match execute {
            true => {
                // Each queue is an indexer search; back-to-back calls trip indexer rate limits.
                if n > 0 && !pace.is_zero() {
                    plugin_toolkit::time::sleep(pace).await;
                }
                let sent = match (annual, i.number.as_deref()) {
                    (true, Some(number)) => {
                        m.queue_annual(comic_id, &issue_id, number, series.as_deref())
                            .await
                    }
                    _ => m.queue_issue(&issue_id).await,
                };
                match sent {
                    Ok(()) => (true, None),
                    Err(e) => (false, Some(format!("{e:#}"))),
                }
            }
            false => (false, None),
        };
        rows.push(WantRow {
            comic_id: comic_id.clone(),
            series: series.clone(),
            issue_id: Some(issue_id),
            issue_number: i.number.clone(),
            annual,
            previous_status: status_of(i),
            search_requested,
            error,
        });
    }
    let selected = rows.len();
    rows.extend(
        unqueueable
            .into_iter()
            .map(|(comic_id, series, i, annual, why)| WantRow {
                comic_id: comic_id.clone(),
                series: series.clone(),
                issue_id: i.id.clone(),
                issue_number: i.number.clone(),
                annual,
                previous_status: status_of(i),
                search_requested: false,
                error: Some(why.to_string()),
            }),
    );
    Ok(WantReport {
        name: name.to_string(),
        dry_run: !execute,
        queued: rows.iter().filter(|r| r.search_requested).count(),
        failed: rows.iter().filter(|r| r.error.is_some()).count(),
        wantable,
        selected,
        remaining: wantable - selected,
        issues: rows,
        unranged,
        annuals_excluded,
        errors: read.errors,
    })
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

    fn issue(id: &str, number: &str, status: &str) -> IssueState {
        IssueState {
            id: Some(id.into()),
            number: Some(number.into()),
            status: Some(status.into()),
        }
    }

    async fn watchlist(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getIndex"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true, "data": [
                    {"id": "100", "name": "Saga", "year": "2012", "status": "Active", "totalIssues": 4},
                    {"id": "200", "name": "Done", "year": "2001", "status": "Ended", "totalIssues": 1},
                    {"id": "300", "name": "Broken"}
                ]
            })))
            .mount(server)
            .await;
        for (id, issues) in [
            (
                "100",
                json!([
                    {"id": "1", "number": "1", "status": "Downloaded", "releaseDate": "2012-03-14"},
                    {"id": "2", "number": "2", "status": "Skipped", "releaseDate": "2012-04-11"},
                    {"id": "4", "number": "4", "status": "Failed", "releaseDate": "2012-06-13"},
                    {"id": "5", "number": "5", "status": "Archived", "releaseDate": "2012-07-11"},
                    {"id": "6", "number": "6", "status": "Snatched"},
                    {"id": "7", "number": "7", "status": "Ignored"}
                ]),
            ),
            (
                "200",
                json!([{"id": "21", "number": "1", "status": "Downloaded"}]),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "getComic"))
                .and(query_param("id", id))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "success": true, "data": {"comic": [{"id": id}], "issues": issues}
                })))
                .mount(server)
                .await;
        }
    }

    async fn queue_ok(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "queueIssue"))
            .respond_with(ResponseTemplate::new(200).set_body_string("OK"))
            .mount(server)
            .await;
    }

    async fn queued(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| {
                r.url
                    .query_pairs()
                    .any(|(k, v)| k == "cmd" && v == "queueIssue")
            })
            .filter_map(|r| {
                r.url
                    .query_pairs()
                    .find(|(k, _)| k == "id")
                    .map(|(_, v)| v.to_string())
            })
            .collect()
    }

    #[test]
    fn gaps_are_missing_whole_numbers_between_the_ends() {
        let issues = [
            issue("a", "1", "Downloaded"),
            issue("b", "3", "Downloaded"),
            issue("c", "3.5", "Downloaded"),
            issue("d", "006", "Downloaded"),
            issue("e", "AU", "Downloaded"),
        ];
        let g = gaps(&issues, None);
        assert_eq!(
            g.ranges,
            vec![
                NumberRange { from: 2, to: 2 },
                NumberRange { from: 4, to: 5 }
            ]
        );
        assert_eq!(
            (g.missing, g.truncated, g.renumbered_or_sparse),
            (3, false, None)
        );
        assert_eq!(gaps(&[issue("x", "AU", "Wanted")], None), Gaps::default());
    }

    fn numbered(numbers: impl IntoIterator<Item = i64>) -> Vec<IssueState> {
        numbers
            .into_iter()
            .map(|n| issue(&n.to_string(), &n.to_string(), "Downloaded"))
            .collect()
    }

    #[test]
    fn legacy_renumbering_is_sparse_not_hundreds_of_gaps() {
        let g = gaps(&numbered([1, 700]), None);
        assert!(g.ranges.is_empty());
        assert_eq!(g.missing, 0);
        assert_eq!(
            g.renumbered_or_sparse,
            Some(NumberRange { from: 1, to: 700 })
        );
    }

    #[test]
    fn an_outlier_row_is_split_out_and_dense_gaps_still_listed() {
        let mut rows = numbered((1..=20).filter(|n| *n != 7));
        rows.push(issue("x", "2019", "Downloaded"));
        let g = gaps(&rows, Some(20));
        assert_eq!(g.renumbered_or_sparse, None);
        assert_eq!(g.ranges, vec![NumberRange { from: 7, to: 7 }]);
        assert_eq!((g.missing, g.outliers), (1, vec![2019]));
        rows.push(issue("y", "1000000", "Downloaded"));
        assert!(gaps(&rows, None).renumbered_or_sparse.is_some());
    }

    #[test]
    fn small_new_series_lists_gaps_and_is_incomplete() {
        let rows = numbered([1, 15]);
        let g = gaps(&rows, None);
        assert_eq!(g.renumbered_or_sparse, None);
        assert_eq!(g.ranges, vec![NumberRange { from: 2, to: 14 }]);
        assert_eq!(g.missing, 13);
        assert!(!audit_series("c", None, None, &rows, &[]).complete);
    }

    #[test]
    fn sparse_series_is_incomplete_and_counted() {
        let a = audit_series("c", None, None, &numbered([1, 700]), &[]);
        assert!(a.gaps.renumbered_or_sparse.is_some());
        assert!(!a.complete);
        let r = build_audit("m", vec![a], vec![]);
        assert_eq!((r.incomplete, r.renumbered_or_sparse), (1, 1));
    }

    #[test]
    fn negative_numbers_are_ignored() {
        let mut rows = numbered([1, 2, 4]);
        rows.push(issue("n", "-1", "Downloaded"));
        let g = gaps(&rows, None);
        assert_eq!(g.ranges, vec![NumberRange { from: 3, to: 3 }]);
        assert_eq!(g.missing, 1);
    }

    #[test]
    fn total_issues_widens_the_sparse_threshold() {
        let rows = numbered([1, 150]);
        assert!(gaps(&rows, None).renumbered_or_sparse.is_some());
        let g = gaps(&rows, Some(150));
        assert_eq!(g.renumbered_or_sparse, None);
        assert_eq!(g.ranges, vec![NumberRange { from: 2, to: 149 }]);
    }

    #[test]
    fn get_comic_total_issues_overrides_the_index() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "getComic"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "success": true, "data": {
                        "comic": [{"id": "100", "totalIssues": 150}],
                        "issues": [
                            {"id": "1", "number": "1", "status": "Downloaded"},
                            {"id": "2", "number": "150", "status": "Downloaded"}
                        ]
                    }
                })))
                .mount(&server)
                .await;
            let m = client(&server);
            for total in [None, Some(2)] {
                let index = [Series {
                    id: Some("100".into()),
                    name: Some("Saga".into()),
                    total_issues: total,
                }];
                let r = audit_index("m", &m, &index, None).await.unwrap();
                let g = &r.series[0].gaps;
                assert_eq!(g.renumbered_or_sparse, None);
                assert_eq!(g.ranges, vec![NumberRange { from: 2, to: 149 }]);
                assert_eq!(g.missing, 148);
            }
        })
    }

    #[test]
    fn gap_ranges_are_capped_and_flag_truncation() {
        let n = MAX_GAP_RANGES as i64 + 5;
        let g = gaps(&numbered((0..=n).map(|i| i * 2)), None);
        assert_eq!(g.ranges.len(), MAX_GAP_RANGES);
        assert!(g.truncated);
        assert_eq!(g.missing, n as usize);
        assert_eq!(g.ranges[0], NumberRange { from: 1, to: 1 });
    }

    #[test]
    fn audit_series_counts_statuses_and_lists_missing() {
        let a = audit_series(
            "100",
            Some("Saga".into()),
            None,
            &[
                issue("1", "1", "Downloaded"),
                issue("2", "2", "Skipped"),
                issue("3", "3", "Archived"),
                issue("4", "4", "Wanted"),
                issue("5", "5", "Ignored"),
                issue("6", "6", "Snatched"),
            ],
            &[],
        );
        assert_eq!(a.total_issues, 6);
        assert!(!a.complete);
        assert_eq!(
            a.missing
                .iter()
                .map(|m| (m.issue_number.as_deref().unwrap(), m.status.as_str()))
                .collect::<Vec<_>>(),
            vec![("2", "Skipped"), ("4", "Wanted")]
        );
        assert_eq!(a.in_flight.len(), 1);
        assert_eq!(a.in_flight[0].issue_id.as_deref(), Some("6"));
        assert_eq!(a.ignored.len(), 1);
        assert_eq!(a.ignored[0].issue_id.as_deref(), Some("5"));
        let held = audit_series(
            "1",
            None,
            None,
            &[
                issue("1", "1", "Downloaded"),
                issue("2", "2", "Snatched"),
                issue("3", "3", "Ignored"),
            ],
            &[],
        );
        assert!(held.complete);
        assert!(held.missing.is_empty());
        assert_eq!(
            a.by_status
                .iter()
                .find(|c| c.status == "Downloaded")
                .unwrap()
                .count,
            1
        );
        let full = audit_series("1", None, None, &[issue("1", "1", "Downloaded")], &[]);
        assert!(full.complete);
    }

    #[test]
    fn audit_reports_every_series_with_a_fleet_summary() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            watchlist(&server).await;
            let r = audit("m", &client(&server), None).await.unwrap();
            assert_eq!(r.series_checked, 2);
            assert_eq!(r.incomplete, 1);
            assert_eq!(r.missing_issues, 2);
            assert_eq!(r.in_flight_issues, 1);
            assert_eq!(r.ignored_issues, 1);
            assert_eq!(r.gaps, 1);
            assert_eq!(r.errors.len(), 1);
            assert_eq!(r.errors[0].comic_id, "300");
            let saga = r.series.iter().find(|s| s.comic_id == "100").unwrap();
            assert_eq!(saga.gaps.ranges, vec![NumberRange { from: 3, to: 3 }]);
            assert_eq!(
                r.by_status
                    .iter()
                    .find(|c| c.status == "Downloaded")
                    .unwrap()
                    .count,
                2
            );
            let one = audit("m", &client(&server), Some("done")).await.unwrap();
            assert_eq!(one.series_checked, 1);
            assert!(one.series[0].complete);
        })
    }

    #[test]
    fn want_queues_every_missing_issue() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            watchlist(&server).await;
            queue_ok(&server).await;
            let r = want(
                "m",
                &client(&server),
                Some("Saga"),
                false,
                None,
                None,
                Include::default(),
                100,
                Duration::ZERO,
                true,
            )
            .await
            .unwrap();
            assert_eq!(r.queued, 2);
            assert_eq!(r.failed, 0);
            assert_eq!(
                r.issues
                    .iter()
                    .map(|i| (i.issue_id.as_deref().unwrap(), i.previous_status.as_str()))
                    .collect::<Vec<_>>(),
                vec![("2", "Skipped"), ("4", "Failed")]
            );
            assert_eq!(queued(&server).await, vec!["2", "4"]);
        })
    }

    #[test]
    fn want_paces_between_queues_but_not_before_the_first() {
        crate::mock::run_paused(async {
            let server = MockServer::start().await;
            watchlist(&server).await;
            queue_ok(&server).await;
            let pace = Duration::from_secs(30);
            let start = tokio::time::Instant::now();
            let r = want(
                "m",
                &client(&server),
                Some("Saga"),
                false,
                None,
                None,
                Include::default(),
                100,
                pace,
                true,
            )
            .await
            .unwrap();
            assert_eq!(r.queued, 2);
            assert_eq!(start.elapsed(), pace * (r.queued as u32 - 1));
        })
    }

    #[test]
    fn want_opts_in_to_snatched_and_ignored() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            watchlist(&server).await;
            queue_ok(&server).await;
            for (include, extra) in [
                (
                    Include {
                        snatched: true,
                        ignored: false,
                    },
                    vec!["6"],
                ),
                (
                    Include {
                        snatched: false,
                        ignored: true,
                    },
                    vec!["7"],
                ),
                (
                    Include {
                        snatched: true,
                        ignored: true,
                    },
                    vec!["6", "7"],
                ),
            ] {
                let r = want(
                    "m",
                    &client(&server),
                    Some("Saga"),
                    false,
                    None,
                    None,
                    include,
                    100,
                    Duration::ZERO,
                    false,
                )
                .await
                .unwrap();
                let mut want = vec!["2", "4"];
                want.extend(extra);
                assert_eq!(
                    r.issues
                        .iter()
                        .map(|i| i.issue_id.as_deref().unwrap())
                        .collect::<Vec<_>>(),
                    want
                );
            }
        })
    }

    #[test]
    fn want_dry_run_sends_nothing_and_honours_range() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            watchlist(&server).await;
            let r = want(
                "m",
                &client(&server),
                None,
                true,
                Some("3"),
                Some("10"),
                Include::default(),
                100,
                Duration::ZERO,
                false,
            )
            .await
            .unwrap();
            assert!(r.dry_run);
            assert_eq!(r.queued, 0);
            assert_eq!(r.issues.len(), 1);
            assert_eq!(r.issues[0].issue_id.as_deref(), Some("4"));
            assert!(queued(&server).await.is_empty());
        })
    }

    #[test]
    fn bounds_reject_non_finite_and_exponent_notation() {
        for b in ["nan", "inf", "-inf", "1e3", "1.", ".5", "", "x"] {
            let err = parse_bound(Some(b), "from").unwrap_err().to_string();
            assert!(err.contains("not an issue number"), "{b}: {err}");
        }
        assert_eq!(parse_bound(Some("605.1"), "to").unwrap(), Some(605.1));
        assert_eq!(parse_bound(Some(" 0 "), "from").unwrap(), Some(0.0));
        assert_eq!(parse_bound(None, "from").unwrap(), None);
    }

    #[test]
    fn range_places_fractions_and_lists_unparseable_numbers() {
        let issues = vec![
            issue("a", "0", "Skipped"),
            issue("b", "½", "Skipped"),
            issue("c", "1/2", "Wanted"),
            issue("d", "605.1", "Skipped"),
            issue("e", "AU", "Skipped"),
            issue("f", "1.MU", "Downloaded"),
        ];
        let ids = |from, to| -> Vec<&str> {
            pick(&issues, from, to, Include::default())
                .map(|i| i.id.as_deref().unwrap())
                .collect()
        };
        assert_eq!(ids(Some(0.0), Some(1.0)), ["a", "b", "c"]);
        assert_eq!(ids(Some(605.0), Some(606.0)), ["d"]);
        assert_eq!(ids(Some(0.0), None), ["a", "b", "c", "d"]);
        let un: Vec<_> = unranged(&issues, Some(0.0), None, Include::default())
            .map(|i| i.number.as_deref().unwrap())
            .collect();
        assert_eq!(un, ["AU"]);
        assert_eq!(unranged(&issues, None, None, Include::default()).count(), 0);
    }

    #[test]
    fn want_records_a_refused_queue_per_issue() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            watchlist(&server).await;
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "queueIssue"))
                .respond_with(ResponseTemplate::new(200).set_body_string("busy"))
                .mount(&server)
                .await;
            let r = want(
                "m",
                &client(&server),
                Some("100"),
                false,
                None,
                None,
                Include::default(),
                100,
                Duration::ZERO,
                true,
            )
            .await
            .unwrap();
            assert_eq!(r.failed, 2);
            assert!(r.issues[0]
                .error
                .as_deref()
                .unwrap()
                .contains("unexpected reply"));
        })
    }

    #[test]
    fn want_needs_exactly_one_scope_and_numeric_bounds() {
        crate::mock::run(async {
            let m = Mylar::new("http://127.0.0.1:1", "KEY", None);
            for (s, all) in [(None, false), (Some("Saga"), true), (Some(" "), false)] {
                let err = want(
                    "m",
                    &m,
                    s,
                    all,
                    None,
                    None,
                    Include::default(),
                    100,
                    Duration::ZERO,
                    false,
                )
                .await
                .unwrap_err()
                .to_string();
                assert!(err.contains("all"), "{err}");
            }
            let err = want(
                "m",
                &m,
                None,
                true,
                Some("x"),
                None,
                Include::default(),
                100,
                Duration::ZERO,
                false,
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(err.contains("not an issue number"), "{err}");
        })
    }

    #[test]
    fn want_caps_a_run_at_limit_and_reports_remaining() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            watchlist(&server).await;
            queue_ok(&server).await;
            let r = want(
                "m",
                &client(&server),
                Some("Saga"),
                false,
                None,
                None,
                Include::default(),
                1,
                Duration::ZERO,
                true,
            )
            .await
            .unwrap();
            assert_eq!((r.wantable, r.selected, r.remaining), (2, 1, 1));
            assert_eq!(r.queued, 1);
            assert_eq!(queued(&server).await, vec!["2"]);
        })
    }

    #[test]
    fn want_dry_run_counts_wantable_selected_and_remaining() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            watchlist(&server).await;
            let r = want(
                "m",
                &client(&server),
                Some("Saga"),
                false,
                None,
                None,
                Include::default(),
                1,
                Duration::ZERO,
                false,
            )
            .await
            .unwrap();
            assert!(r.dry_run);
            assert_eq!((r.wantable, r.selected, r.remaining), (2, 1, 1));
            assert_eq!(r.issues.len(), 1);
            assert!(queued(&server).await.is_empty());
            let err = want(
                "m",
                &client(&server),
                Some("Saga"),
                false,
                None,
                None,
                Include::default(),
                0,
                Duration::ZERO,
                false,
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(err.contains("limit"), "{err}");
        })
    }

    async fn series_with_an_idless_issue(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getIndex"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true, "data": [{"id": "400", "name": "Hole"}]
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getComic"))
            .and(query_param("id", "400"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true, "data": {"comic": [{"id": "400"}], "issues": [
                    {"number": "1", "status": "Wanted"},
                    {"id": "2", "number": "2", "status": "Skipped"},
                    {"id": "3", "number": "3", "status": "Downloaded"}
                ]}
            })))
            .mount(server)
            .await;
    }

    #[test]
    fn want_lists_idless_issues_as_errors_outside_the_limit() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            series_with_an_idless_issue(&server).await;
            queue_ok(&server).await;
            for execute in [false, true] {
                let r = want(
                    "m",
                    &client(&server),
                    Some("400"),
                    false,
                    None,
                    None,
                    Include::default(),
                    1,
                    Duration::ZERO,
                    execute,
                )
                .await
                .unwrap();
                assert_eq!((r.wantable, r.selected, r.remaining), (1, 1, 0));
                assert_eq!((r.queued, r.failed), (execute as usize, 1));
                assert_eq!(r.issues.len(), 2);
                assert_eq!(r.issues[0].issue_id.as_deref(), Some("2"));
                let bad = &r.issues[1];
                assert_eq!(bad.comic_id, "400");
                assert_eq!(bad.series.as_deref(), Some("Hole"));
                assert_eq!(bad.issue_id, None);
                assert_eq!(bad.issue_number.as_deref(), Some("1"));
                assert_eq!(bad.previous_status, "Wanted");
                assert!(!bad.search_requested);
                assert_eq!(bad.error.as_deref(), Some(NO_ID));
            }
            assert_eq!(queued(&server).await, vec!["2"]);
        })
    }

    #[test]
    fn audit_counts_idless_missing_issues() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            series_with_an_idless_issue(&server).await;
            let r = audit("m", &client(&server), None).await.unwrap();
            assert_eq!(r.no_id_issues, 1);
            assert_eq!(r.series[0].no_id, 1);
            assert_eq!(r.missing_issues, 2);
        })
    }

    async fn series_with_annuals(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getIndex"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true, "data": [{"id": "500", "name": "Saga"}]
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getComic"))
            .and(query_param("id", "500"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true, "data": {"comic": [{"id": "500"}], "issues": [
                    {"id": "1", "number": "1", "status": "Downloaded"},
                    {"id": "2", "number": "2", "status": "Skipped"}
                ], "annuals": [
                    {"id": "9001", "number": "1", "status": "Downloaded"},
                    {"id": "9005", "number": "5", "status": "Skipped"},
                    {"id": "9006", "number": "6", "status": "Snatched"},
                    {"number": "7", "status": "Wanted"}
                ]}
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/queueit"))
            .and(query_param("mode", "want_ann"))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
    }

    async fn annuals_queued(server: &MockServer) -> Vec<(String, String, String)> {
        let param = |r: &crate::mock::Request, k: &str| {
            r.url
                .query_pairs()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.to_string())
                .unwrap_or_default()
        };
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/queueit")
            .map(|r| {
                (
                    param(r, "ComicID"),
                    param(r, "IssueID"),
                    param(r, "ComicIssue"),
                )
            })
            .collect()
    }

    #[test]
    fn audit_reports_missing_annuals_apart_from_issues() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            series_with_annuals(&server).await;
            let r = audit("m", &client(&server), None).await.unwrap();
            let s = &r.series[0];
            assert_eq!(s.total_issues, 2);
            assert_eq!(s.gaps, Gaps::default());
            assert_eq!(s.annuals.total_annuals, 4);
            assert_eq!(
                s.annuals
                    .missing
                    .iter()
                    .map(|m| m.issue_number.as_deref().unwrap())
                    .collect::<Vec<_>>(),
                ["5", "7"]
            );
            assert_eq!(s.annuals.in_flight[0].issue_id.as_deref(), Some("9006"));
            assert_eq!(s.annuals.no_id, 1);
            assert_eq!(
                (
                    r.missing_issues,
                    r.missing_annuals,
                    r.in_flight_annuals,
                    r.no_id_annuals
                ),
                (1, 2, 1, 1)
            );
            let annuals_only = audit_series("1", None, None, &[], &[issue("a", "1", "Wanted")]);
            assert!(!annuals_only.complete);
        })
    }

    #[test]
    fn want_queues_annuals_through_the_annual_route() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            series_with_annuals(&server).await;
            queue_ok(&server).await;
            let r = want(
                "m",
                &client(&server),
                Some("500"),
                false,
                None,
                None,
                Include::default(),
                100,
                Duration::ZERO,
                true,
            )
            .await
            .unwrap();
            assert_eq!((r.wantable, r.queued, r.failed), (2, 2, 1));
            assert_eq!(queued(&server).await, vec!["2"]);
            assert_eq!(
                annuals_queued(&server).await,
                vec![("500".into(), "9005".into(), "5".into())]
            );
            let ann = r
                .issues
                .iter()
                .find(|i| i.issue_id.as_deref() == Some("9005"))
                .unwrap();
            assert!(ann.annual && ann.search_requested);
            assert!(!r.issues[0].annual);
            let idless = r.issues.iter().find(|i| i.issue_id.is_none()).unwrap();
            assert!(idless.annual);
            assert_eq!(idless.error.as_deref(), Some(NO_ID));
            assert!(r
                .issues
                .iter()
                .all(|i| i.issue_id.as_deref() != Some("9006")));
        })
    }

    #[test]
    fn annuals_share_the_limit_and_honour_include() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            series_with_annuals(&server).await;
            let r = want(
                "m",
                &client(&server),
                Some("500"),
                false,
                None,
                None,
                Include {
                    snatched: true,
                    ignored: false,
                },
                2,
                Duration::ZERO,
                false,
            )
            .await
            .unwrap();
            assert_eq!((r.wantable, r.selected, r.remaining), (3, 2, 1));
            assert_eq!(
                r.issues[..2]
                    .iter()
                    .map(|i| (i.issue_id.as_deref().unwrap(), i.annual))
                    .collect::<Vec<_>>(),
                [("2", false), ("9005", true)]
            );
            let ranged = want(
                "m",
                &client(&server),
                Some("500"),
                false,
                Some("1"),
                None,
                Include::default(),
                100,
                Duration::ZERO,
                false,
            )
            .await
            .unwrap();
            assert!(ranged.issues.iter().all(|i| !i.annual));
        })
    }

    #[test]
    fn a_range_reports_the_annuals_it_leaves_out() {
        crate::mock::run(async {
            let server = MockServer::start().await;
            series_with_annuals(&server).await;
            queue_ok(&server).await;
            for execute in [false, true] {
                for (from, excluded) in [(Some("1"), 2), (None, 0)] {
                    let r = want(
                        "m",
                        &client(&server),
                        Some("500"),
                        false,
                        from,
                        None,
                        Include::default(),
                        100,
                        Duration::ZERO,
                        execute,
                    )
                    .await
                    .unwrap();
                    assert_eq!(r.annuals_excluded, excluded);
                }
            }
        })
    }
}
