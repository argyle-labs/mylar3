use std::collections::BTreeMap;

use plugin_toolkit::media::{
    reconcile_series, sequence_gaps, AddRequest, Budget, Collection, ExternalId, GapPolicy,
    LibraryEntry, LibraryServer, LibraryState, MediaCapability, MediaError, MediaIdentity,
    MediaMutation, MediaReconcilePlan, MediaType, Metadata, NumberRange, QualityPolicy, ReleaseRef,
    RequestState, RequestStatus, Requester, Scope, SearchHit, SeqNumber, SeriesSize, SkipReason,
    SparsePolicy,
};
use plugin_toolkit::prelude::*;
use plugin_toolkit::reactor;

use crate::api::{IssueState, Mylar, MylarSeries};
use crate::issues::{self, IssueInclude, IGNORED, SNATCHED};

const READ_CONCURRENCY: usize = 4;
const MAX_GAP_RANGES: usize = 50;
const NO_ID: &str = "Mylar returned this issue without an IssueID; refresh the series in Mylar";
const NO_NUMBER: &str = "Mylar returned this annual without a number, which its annual queue needs; refresh the series in Mylar";

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IssueStatusCount {
    pub(crate) status: String,
    pub(crate) count: usize,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MissingIssue {
    pub(crate) issue_id: Option<String>,
    pub(crate) issue_number: Option<String>,
    pub(crate) status: String,
}

#[orca_struct]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Gaps {
    #[orca(description = "Runs of whole numbers with no issue row, at most `MAX_GAP_RANGES`.")]
    pub(crate) ranges: Vec<NumberRange>,
    #[orca(
        description = "Whole numbers missing across every range, including any truncated away."
    )]
    pub(crate) missing: usize,
    pub(crate) truncated: bool,
    #[orca(description = "Numbering spans far more than the issue count, so gaps are not listed.")]
    pub(crate) renumbered_or_sparse: Option<NumberRange>,
    #[orca(description = "Numbers far past the known issue total, left out of the gap ranges.")]
    pub(crate) outliers: Vec<i64>,
}

#[orca_struct]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AnnualAudit {
    pub(crate) total_annuals: usize,
    pub(crate) by_status: Vec<IssueStatusCount>,
    #[orca(description = "Annuals not Downloaded, Archived, Snatched or Ignored.")]
    pub(crate) missing: Vec<MissingIssue>,
    pub(crate) in_flight: Vec<MissingIssue>,
    pub(crate) ignored: Vec<MissingIssue>,
    #[orca(
        description = "Missing annuals Mylar returned without an IssueID; `want` cannot queue them."
    )]
    pub(crate) no_id: usize,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ComicSeriesAudit {
    pub(crate) comic_id: String,
    pub(crate) series: Option<String>,
    pub(crate) total_issues: usize,
    pub(crate) by_status: Vec<IssueStatusCount>,
    #[orca(description = "Issues not Downloaded, Archived, Snatched or Ignored.")]
    pub(crate) missing: Vec<MissingIssue>,
    #[orca(description = "Snatched issues still downloading or awaiting post-processing.")]
    pub(crate) in_flight: Vec<MissingIssue>,
    #[orca(description = "Issues the user marked Ignored.")]
    pub(crate) ignored: Vec<MissingIssue>,
    #[orca(
        description = "Missing issues Mylar returned without an IssueID; `want` cannot queue them."
    )]
    pub(crate) no_id: usize,
    #[orca(
        description = "Non-negative whole numbers between the lowest and highest issue with no issue row."
    )]
    pub(crate) gaps: Gaps,
    #[orca(
        description = "The series' annuals, numbered apart from its issues, so no gaps are computed."
    )]
    pub(crate) annuals: AnnualAudit,
    #[orca(
        description = "No missing issue, numbering gap, renumbered/sparse numbering or missing annual."
    )]
    pub(crate) complete: bool,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SeriesError {
    pub(crate) comic_id: String,
    pub(crate) series: Option<String>,
    pub(crate) error: String,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuditReport {
    pub(crate) name: String,
    pub(crate) series_checked: usize,
    #[orca(
        description = "Series with a missing issue, a numbering gap, renumbered/sparse numbering or a missing annual."
    )]
    pub(crate) incomplete: usize,
    pub(crate) missing_issues: usize,
    pub(crate) in_flight_issues: usize,
    pub(crate) ignored_issues: usize,
    pub(crate) no_id_issues: usize,
    pub(crate) missing_annuals: usize,
    pub(crate) in_flight_annuals: usize,
    pub(crate) ignored_annuals: usize,
    pub(crate) no_id_annuals: usize,
    pub(crate) gaps: usize,
    #[orca(description = "Series whose numbering is too sparse to list gaps.")]
    pub(crate) renumbered_or_sparse: usize,
    #[orca(
        description = "Regular issues only; each series' `annuals.by_status` counts its annuals."
    )]
    pub(crate) by_status: Vec<IssueStatusCount>,
    pub(crate) series: Vec<ComicSeriesAudit>,
    #[orca(description = "Series whose issues could not be read.")]
    pub(crate) errors: Vec<SeriesError>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnrangedIssue {
    pub(crate) comic_id: String,
    pub(crate) series: Option<String>,
    pub(crate) issue_number: Option<String>,
    pub(crate) status: String,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WantRow {
    pub(crate) comic_id: String,
    pub(crate) series: Option<String>,
    pub(crate) issue_id: Option<String>,
    pub(crate) issue_number: Option<String>,
    pub(crate) annual: bool,
    pub(crate) previous_status: String,
    #[orca(description = "Mylar marked the issue Wanted and a search was requested.")]
    pub(crate) search_requested: bool,
    pub(crate) error: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WantReport {
    pub(crate) name: String,
    pub(crate) dry_run: bool,
    pub(crate) queued: usize,
    pub(crate) failed: usize,
    #[orca(description = "Issues and annuals in scope that could be queued.")]
    pub(crate) wantable: usize,
    #[orca(
        description = "Issues and annuals this run queues (or, on a dry run, would queue), at most `limit`."
    )]
    pub(crate) selected: usize,
    #[orca(description = "Wantable issues and annuals left for a later run.")]
    pub(crate) remaining: usize,
    pub(crate) issues: Vec<WantRow>,
    #[orca(
        description = "Wantable issues whose number a `from`/`to` range cannot place; not queued."
    )]
    pub(crate) unranged: Vec<UnrangedIssue>,
    #[orca(description = "Wantable annuals left out because a `from`/`to` range was given.")]
    pub(crate) annuals_excluded: usize,
    #[orca(description = "Series whose issues could not be read.")]
    pub(crate) errors: Vec<SeriesError>,
}

pub(crate) struct Comic {
    pub(crate) target: SeriesTarget,
    pub(crate) issues: Vec<IssueState>,
    pub(crate) annuals: Vec<IssueState>,
}

pub(crate) struct Read {
    pub(crate) comics: Vec<Comic>,
    pub(crate) errors: Vec<SeriesError>,
}

pub(crate) type SeriesTarget = (String, Option<String>, Option<usize>);

fn targets(index: &[MylarSeries], series: Option<&str>) -> Result<Vec<SeriesTarget>> {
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

pub(crate) async fn read(m: &Mylar, series: Option<&str>) -> Result<Read> {
    read_index(m, &m.index().await?, series).await
}

async fn read_index(m: &Mylar, index: &[MylarSeries], series: Option<&str>) -> Result<Read> {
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
                    });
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
        .to_owned()
}

fn wantable(i: &IssueState, include: IssueInclude) -> bool {
    issues::wantable(i.status.as_deref(), include)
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

fn counts<'a>(statuses: impl Iterator<Item = &'a str>) -> Vec<IssueStatusCount> {
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    for s in statuses {
        *by.entry(s).or_default() += 1;
    }
    by.into_iter()
        .map(|(status, count)| IssueStatusCount {
            status: status.to_owned(),
            count,
        })
        .collect()
}

pub(crate) fn gaps(issues: &[IssueState], total_issues: Option<usize>) -> Gaps {
    let numbers: Vec<SeqNumber> = issues
        .iter()
        .filter_map(|i| i.number.as_deref()?.trim().parse().ok())
        .map(SeqNumber::whole)
        .collect();
    let size = SeriesSize {
        entries: issues.len(),
        expected: total_issues,
    };
    let policy = GapPolicy {
        sparse: Some(SparsePolicy::default()),
        max_ranges: Some(MAX_GAP_RANGES),
        ..GapPolicy::default()
    };
    let g = sequence_gaps(&numbers, size, &policy);
    Gaps {
        ranges: g.missing,
        missing: g.missing_count,
        truncated: g.truncated,
        renumbered_or_sparse: g.renumbered_or_sparse,
        outliers: g.outliers,
    }
}

fn missing_of(issues: &[IssueState]) -> Vec<MissingIssue> {
    issues
        .iter()
        .filter(|i| wantable(i, IssueInclude::default()))
        .map(row)
        .collect()
}

fn status_counts(issues: &[IssueState]) -> Vec<IssueStatusCount> {
    let statuses: Vec<String> = issues.iter().map(status_of).collect();
    counts(statuses.iter().map(String::as_str))
}

pub(crate) fn audit_annuals(annuals: &[IssueState]) -> AnnualAudit {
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

pub(crate) fn audit_series(
    comic_id: &str,
    series: Option<String>,
    total_issues: Option<usize>,
    issues: &[IssueState],
    annuals: &[IssueState],
) -> ComicSeriesAudit {
    let missing = missing_of(issues);
    let gaps = gaps(issues, total_issues);
    let annuals = audit_annuals(annuals);
    ComicSeriesAudit {
        comic_id: comic_id.to_owned(),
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

pub(crate) async fn audit_index(
    name: &str,
    m: &Mylar,
    index: &[MylarSeries],
    series: Option<&str>,
) -> Result<AuditReport> {
    let read = read_index(m, index, series).await?;
    let audits: Vec<ComicSeriesAudit> = read
        .comics
        .iter()
        .map(|c| {
            let (id, n, total) = &c.target;
            audit_series(id, n.clone(), *total, &c.issues, &c.annuals)
        })
        .collect();
    Ok(build_audit(name, audits, read.errors))
}

pub(crate) fn build_audit(
    name: &str,
    series: Vec<ComicSeriesAudit>,
    errors: Vec<SeriesError>,
) -> AuditReport {
    let mut by: BTreeMap<String, usize> = BTreeMap::new();
    for c in series.iter().flat_map(|s| &s.by_status) {
        *by.entry(c.status.clone()).or_default() += c.count;
    }
    AuditReport {
        name: name.to_owned(),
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
            .map(|(status, count)| IssueStatusCount { status, count })
            .collect(),
        series,
        errors,
    }
}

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

pub(crate) fn pick(
    issues: &[IssueState],
    from: Option<f64>,
    to: Option<f64>,
    include: IssueInclude,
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

pub(crate) fn unranged(
    issues: &[IssueState],
    from: Option<f64>,
    to: Option<f64>,
    include: IssueInclude,
) -> impl Iterator<Item = &IssueState> {
    let ranged = from.is_some() || to.is_some();
    issues
        .iter()
        .filter(move |i| ranged && wantable(i, include) && issue_number(i).is_none())
}

fn pick_all(
    comics: &[Comic],
    from: Option<f64>,
    to: Option<f64>,
    include: IssueInclude,
) -> (Vec<Pick<'_>>, usize) {
    let ranged = from.is_some() || to.is_some();
    let mut picks = Vec::new();
    let mut annuals_excluded = 0;
    for c in comics {
        let (comic_id, series, _) = &c.target;
        let issues = pick(&c.issues, from, to, include).map(|i| (i, false));
        let annuals = c.annuals.iter().filter(|i| wantable(i, include));
        if ranged {
            annuals_excluded += annuals.clone().count();
        }
        let annuals = annuals.filter(|_| !ranged).map(|i| (i, true));
        picks.extend(issues.chain(annuals).map(|(issue, annual)| Pick {
            comic_id,
            series,
            issue,
            annual,
        }));
    }
    (picks, annuals_excluded)
}

fn unranged_all(
    comics: &[Comic],
    from: Option<f64>,
    to: Option<f64>,
    include: IssueInclude,
) -> Vec<UnrangedIssue> {
    comics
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
        .collect()
}

struct Pick<'a> {
    comic_id: &'a str,
    series: &'a Option<String>,
    issue: &'a IssueState,
    annual: bool,
}

fn identity(n: usize, issue: &IssueState) -> MediaIdentity {
    MediaIdentity {
        title: n.to_string(),
        year: None,
        external_ids: issue
            .id
            .iter()
            .map(|id| ExternalId {
                source: "mylar".into(),
                id: id.clone(),
            })
            .collect(),
        series: None,
    }
}

struct Queue<'a> {
    name: &'a str,
    m: &'a Mylar,
    picks: &'a [Pick<'a>],
    owned: Vec<LibraryEntry>,
}

impl Queue<'_> {
    fn pick(&self, id: &MediaIdentity) -> Option<&Pick<'_>> {
        self.picks.get(id.title.parse::<usize>().ok()?)
    }

    fn unsupported(&self, cap: MediaCapability) -> MediaError {
        MediaError::Unsupported(self.name.to_owned(), cap)
    }
}

#[orca_async]
impl Requester for Queue<'_> {
    fn name(&self) -> &str {
        self.name
    }

    fn media_type(&self) -> MediaType {
        MediaType::Comics
    }

    fn unrequestable(&self, id: &MediaIdentity) -> Option<String> {
        let p = self.pick(id)?;
        match (&p.issue.id, p.annual && p.issue.number.is_none()) {
            (None, _) => Some(NO_ID.into()),
            (Some(_), true) => Some(NO_NUMBER.into()),
            _ => None,
        }
    }

    async fn add(&self, req: &AddRequest) -> Result<RequestStatus, MediaError> {
        let p = self
            .pick(&req.identity)
            .ok_or_else(|| MediaError::NotFound(req.identity.title.clone()))?;
        let issue_id = p.issue.id.as_deref().unwrap_or_default();
        let sent = match (p.annual, p.issue.number.as_deref()) {
            (true, Some(number)) => {
                self.m
                    .queue_annual(p.comic_id, issue_id, number, p.series.as_deref())
                    .await
            }
            _ => self.m.queue_issue(issue_id).await,
        };
        sent.map_err(|e| MediaError::Other(format!("{e:#}")))?;
        Ok(RequestStatus {
            identity: req.identity.clone(),
            state: RequestState::Searching,
            active_release: None,
            detail: None,
        })
    }

    async fn search(&self, _: &MediaIdentity) -> Result<Vec<SearchHit>, MediaError> {
        Err(self.unsupported(MediaCapability::Search))
    }

    async fn status(&self, _: &MediaIdentity) -> Result<RequestStatus, MediaError> {
        Err(self.unsupported(MediaCapability::Status))
    }

    async fn blocklist(
        &self,
        _: &MediaIdentity,
        _: &ReleaseRef,
    ) -> Result<RequestStatus, MediaError> {
        Err(self.unsupported(MediaCapability::FixMatch))
    }

    async fn import_trigger(&self, _: &MediaIdentity) -> Result<MediaMutation, MediaError> {
        Err(self.unsupported(MediaCapability::Rescan))
    }
}

#[orca_async]
impl LibraryServer for Queue<'_> {
    fn name(&self) -> &str {
        self.name
    }

    fn media_type(&self) -> MediaType {
        MediaType::Comics
    }

    async fn scan(&self, _: &Scope) -> Result<MediaMutation, MediaError> {
        Err(self.unsupported(MediaCapability::Rescan))
    }

    async fn collection_get(&self, _: &str) -> Result<Collection, MediaError> {
        Err(self.unsupported(MediaCapability::List))
    }

    async fn collection_set(&self, _: &Collection) -> Result<MediaMutation, MediaError> {
        Err(self.unsupported(MediaCapability::List))
    }

    async fn metadata_get(&self, _: &MediaIdentity) -> Result<Metadata, MediaError> {
        Err(self.unsupported(MediaCapability::FixMatch))
    }

    async fn metadata_set(&self, _: &Metadata) -> Result<MediaMutation, MediaError> {
        Err(self.unsupported(MediaCapability::FixMatch))
    }

    async fn library_state(&self, _: &Scope) -> Result<LibraryState, MediaError> {
        Ok(LibraryState {
            item_count: u64::try_from(self.owned.len()).unwrap_or(u64::MAX),
            items: self.owned.clone(),
        })
    }
}

fn owned(issues: &[IssueState]) -> impl Iterator<Item = LibraryEntry> + '_ {
    let all = IssueInclude {
        snatched: true,
        ignored: true,
    };
    issues
        .iter()
        .filter(move |i| !wantable(i, all))
        .map(|i| LibraryEntry {
            identity: MediaIdentity {
                title: format!("owned {}", i.id.as_deref().unwrap_or_default()),
                ..identity(0, i)
            },
            id: i.id.clone(),
            editions: Vec::new(),
        })
}

fn want_row(p: &Pick<'_>, search_requested: bool, error: Option<String>) -> WantRow {
    WantRow {
        comic_id: p.comic_id.to_owned(),
        series: p.series.clone(),
        issue_id: p.issue.id.clone(),
        issue_number: p.issue.number.clone(),
        annual: p.annual,
        previous_status: status_of(p.issue),
        search_requested,
        error,
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct WantRequest<'a> {
    pub(crate) series: Option<&'a str>,
    pub(crate) all: bool,
    pub(crate) from: Option<&'a str>,
    pub(crate) to: Option<&'a str>,
    pub(crate) include: IssueInclude,
    pub(crate) execute: bool,
}

pub(crate) async fn want(
    name: &str,
    m: &Mylar,
    req: WantRequest<'_>,
    budget: &mut Budget,
) -> Result<WantReport> {
    let WantRequest {
        series,
        all,
        from,
        to,
        include,
        execute,
    } = req;
    let series = series.map(str::trim).filter(|s| !s.is_empty());
    match (series, all) {
        (Some(_), true) => bail!("give series or all, not both"),
        (None, false) => bail!("give series (name or ComicID) or all"),
        _ => {}
    }
    let from = parse_bound(from, "from")?;
    let to = parse_bound(to, "to")?;
    let read = read(m, series).await?;
    let (picks, annuals_excluded) = pick_all(&read.comics, from, to, include);
    let unranged = unranged_all(&read.comics, from, to, include);
    let expected: Vec<MediaIdentity> = picks
        .iter()
        .enumerate()
        .map(|(n, p)| identity(n, p.issue))
        .collect();
    let q = Queue {
        name,
        m,
        picks: &picks,
        owned: read.comics.iter().flat_map(|c| owned(&c.issues)).collect(),
    };
    let out = reconcile_series(
        MediaReconcilePlan {
            expected: &expected,
            quality: &QualityPolicy::default(),
            scope: &Scope::All,
            dry_run: !execute,
        },
        &q,
        &q,
        budget,
    )
    .await?;
    let mut rows = Vec::new();
    let mut unqueueable = Vec::new();
    for a in out.actions {
        let Some(p) = q.pick(&a.identity) else {
            continue;
        };
        match a.skipped {
            None => rows.push(want_row(p, a.sent && a.error.is_none(), a.error)),
            Some(SkipReason::Unrequestable) => unqueueable.push(want_row(p, false, a.error)),
            Some(_) => {}
        }
    }
    rows.extend(unqueueable);
    Ok(WantReport {
        name: name.to_owned(),
        dry_run: !execute,
        queued: rows.iter().filter(|r| r.search_requested).count(),
        failed: rows.iter().filter(|r| r.error.is_some()).count(),
        wantable: out.selected + out.remaining,
        selected: out.selected,
        remaining: out.remaining,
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
    use std::time::Duration;

    fn paced(limit: usize, pace: Duration) -> Budget {
        let policy = plugin_toolkit::media::SearchPolicy {
            request_pace_ms: u64::try_from(pace.as_millis()).unwrap_or(u64::MAX),
            ..plugin_toolkit::media::SearchPolicy::default()
        };
        Budget::new(limit, &policy).unwrap()
    }

    fn budget(limit: usize) -> Budget {
        paced(limit, Duration::ZERO)
    }

    fn client(server: &MockServer) -> Mylar {
        Mylar::new(&server.uri(), "KEY", None)
    }

    async fn audit(name: &str, m: &Mylar, series: Option<&str>) -> Result<AuditReport> {
        audit_index(name, m, &m.index().await?, series).await
    }

    fn issue(id: &str, number: &str, status: &str) -> IssueState {
        IssueState {
            id: Some(id.into()),
            number: Some(number.into()),
            status: Some(status.into()),
        }
    }

    fn watchlist(server: &MockServer) {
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
            .mount(server);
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
                .mount(server);
        }
    }

    fn queue_ok(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "queueIssue"))
            .respond_with(ResponseTemplate::new(200).set_body_string("OK"))
            .mount(server);
    }

    fn queued(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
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

    fn numbered(numbers: impl IntoIterator<Item = i64>) -> Vec<IssueState> {
        numbers
            .into_iter()
            .map(|n| issue(&n.to_string(), &n.to_string(), "Downloaded"))
            .collect()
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
    fn get_comic_total_issues_overrides_the_index() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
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
                .mount(&server);
            let m = client(&server);
            for total in [None, Some(2)] {
                let index = [MylarSeries {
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
        });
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
        crate::mock::run_paused(async {
            let server = MockServer::start();
            watchlist(&server);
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
        });
    }

    #[test]
    fn want_queues_every_missing_issue() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            watchlist(&server);
            queue_ok(&server);
            let r = want(
                "m",
                &client(&server),
                WantRequest {
                    series: Some("Saga"),
                    all: false,
                    from: None,
                    to: None,
                    include: IssueInclude::default(),
                    execute: true,
                },
                &mut budget(100),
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
            assert_eq!(queued(&server), vec!["2", "4"]);
        });
    }

    #[test]
    fn want_paces_between_queues_but_not_before_the_first() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            watchlist(&server);
            queue_ok(&server);
            let pace = Duration::from_secs(30);
            let start = tokio::time::Instant::now();
            let r = want(
                "m",
                &client(&server),
                WantRequest {
                    series: Some("Saga"),
                    all: false,
                    from: None,
                    to: None,
                    include: IssueInclude::default(),
                    execute: true,
                },
                &mut paced(100, pace),
            )
            .await
            .unwrap();
            assert_eq!(r.queued, 2);
            assert_eq!(
                start.elapsed(),
                pace * (u32::try_from(r.queued).unwrap() - 1)
            );
        });
    }

    #[test]
    fn want_opts_in_to_snatched_and_ignored() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            watchlist(&server);
            queue_ok(&server);
            for (include, extra) in [
                (
                    IssueInclude {
                        snatched: true,
                        ignored: false,
                    },
                    vec!["6"],
                ),
                (
                    IssueInclude {
                        snatched: false,
                        ignored: true,
                    },
                    vec!["7"],
                ),
                (
                    IssueInclude {
                        snatched: true,
                        ignored: true,
                    },
                    vec!["6", "7"],
                ),
            ] {
                let r = want(
                    "m",
                    &client(&server),
                    WantRequest {
                        series: Some("Saga"),
                        all: false,
                        from: None,
                        to: None,
                        include,
                        execute: false,
                    },
                    &mut budget(100),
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
        });
    }

    #[test]
    fn want_dry_run_sends_nothing_and_honours_range() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            watchlist(&server);
            let r = want(
                "m",
                &client(&server),
                WantRequest {
                    series: None,
                    all: true,
                    from: Some("3"),
                    to: Some("10"),
                    include: IssueInclude::default(),
                    execute: false,
                },
                &mut budget(100),
            )
            .await
            .unwrap();
            assert!(r.dry_run);
            assert_eq!(r.queued, 0);
            assert_eq!(r.issues.len(), 1);
            assert_eq!(r.issues[0].issue_id.as_deref(), Some("4"));
            assert!(queued(&server).is_empty());
        });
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
            pick(&issues, from, to, IssueInclude::default())
                .map(|i| i.id.as_deref().unwrap())
                .collect()
        };
        assert_eq!(ids(Some(0.0), Some(1.0)), ["a", "b", "c"]);
        assert_eq!(ids(Some(605.0), Some(606.0)), ["d"]);
        assert_eq!(ids(Some(0.0), None), ["a", "b", "c", "d"]);
        let un: Vec<_> = unranged(&issues, Some(0.0), None, IssueInclude::default())
            .map(|i| i.number.as_deref().unwrap())
            .collect();
        assert_eq!(un, ["AU"]);
        assert_eq!(
            unranged(&issues, None, None, IssueInclude::default()).count(),
            0
        );
    }

    #[test]
    fn want_records_a_refused_queue_per_issue() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            watchlist(&server);
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "queueIssue"))
                .respond_with(ResponseTemplate::new(200).set_body_string("busy"))
                .mount(&server);
            let r = want(
                "m",
                &client(&server),
                WantRequest {
                    series: Some("100"),
                    all: false,
                    from: None,
                    to: None,
                    include: IssueInclude::default(),
                    execute: true,
                },
                &mut budget(100),
            )
            .await
            .unwrap();
            assert_eq!(r.failed, 2);
            assert!(r.issues[0]
                .error
                .as_deref()
                .unwrap()
                .contains("unexpected reply"));
        });
    }

    #[test]
    fn want_needs_exactly_one_scope_and_numeric_bounds() {
        crate::mock::run_paused(async {
            let m = Mylar::new("http://127.0.0.1:1", "KEY", None);
            for (s, all) in [(None, false), (Some("Saga"), true), (Some(" "), false)] {
                let err = want(
                    "m",
                    &m,
                    WantRequest {
                        series: s,
                        all,
                        from: None,
                        to: None,
                        include: IssueInclude::default(),
                        execute: false,
                    },
                    &mut budget(100),
                )
                .await
                .unwrap_err()
                .to_string();
                assert!(err.contains("all"), "{err}");
            }
            let err = want(
                "m",
                &m,
                WantRequest {
                    series: None,
                    all: true,
                    from: Some("x"),
                    to: None,
                    include: IssueInclude::default(),
                    execute: false,
                },
                &mut budget(100),
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(err.contains("not an issue number"), "{err}");
        });
    }

    #[test]
    fn want_caps_a_run_at_limit_and_reports_remaining() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            watchlist(&server);
            queue_ok(&server);
            let r = want(
                "m",
                &client(&server),
                WantRequest {
                    series: Some("Saga"),
                    all: false,
                    from: None,
                    to: None,
                    include: IssueInclude::default(),
                    execute: true,
                },
                &mut budget(1),
            )
            .await
            .unwrap();
            assert_eq!((r.wantable, r.selected, r.remaining), (2, 1, 1));
            assert_eq!(r.queued, 1);
            assert_eq!(queued(&server), vec!["2"]);
        });
    }

    #[test]
    fn want_dry_run_counts_wantable_selected_and_remaining() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            watchlist(&server);
            let r = want(
                "m",
                &client(&server),
                WantRequest {
                    series: Some("Saga"),
                    all: false,
                    from: None,
                    to: None,
                    include: IssueInclude::default(),
                    execute: false,
                },
                &mut budget(1),
            )
            .await
            .unwrap();
            assert!(r.dry_run);
            assert_eq!((r.wantable, r.selected, r.remaining), (2, 1, 1));
            assert_eq!(r.issues.len(), 1);
            assert!(queued(&server).is_empty());
        });
    }

    fn series_with_an_idless_issue(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getIndex"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true, "data": [{"id": "400", "name": "Hole"}]
            })))
            .mount(server);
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
            .mount(server);
    }

    #[test]
    fn want_lists_idless_issues_as_errors_outside_the_limit() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            series_with_an_idless_issue(&server);
            queue_ok(&server);
            for execute in [false, true] {
                let r = want(
                    "m",
                    &client(&server),
                    WantRequest {
                        series: Some("400"),
                        all: false,
                        from: None,
                        to: None,
                        include: IssueInclude::default(),
                        execute,
                    },
                    &mut budget(1),
                )
                .await
                .unwrap();
                assert_eq!((r.wantable, r.selected, r.remaining), (1, 1, 0));
                assert_eq!((r.queued, r.failed), (usize::from(execute), 1));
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
            assert_eq!(queued(&server), vec!["2"]);
        });
    }

    #[test]
    fn audit_counts_idless_missing_issues() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            series_with_an_idless_issue(&server);
            let r = audit("m", &client(&server), None).await.unwrap();
            assert_eq!(r.no_id_issues, 1);
            assert_eq!(r.series[0].no_id, 1);
            assert_eq!(r.missing_issues, 2);
        });
    }

    fn series_with_annuals(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getIndex"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true, "data": [{"id": "500", "name": "Saga"}]
            })))
            .mount(server);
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
            .mount(server);
        Mock::given(method("GET"))
            .and(path("/queueit"))
            .and(query_param("mode", "want_ann"))
            .respond_with(ResponseTemplate::new(200))
            .mount(server);
    }

    fn annuals_queued(server: &MockServer) -> Vec<(String, String, String)> {
        let param = |r: &crate::mock::MockRequest, k: &str| {
            r.url
                .query_pairs()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.to_string())
                .unwrap_or_default()
        };
        server
            .received_requests()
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
        crate::mock::run_paused(async {
            let server = MockServer::start();
            series_with_annuals(&server);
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
        });
    }

    #[test]
    fn want_queues_annuals_through_the_annual_route() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            series_with_annuals(&server);
            queue_ok(&server);
            let r = want(
                "m",
                &client(&server),
                WantRequest {
                    series: Some("500"),
                    all: false,
                    from: None,
                    to: None,
                    include: IssueInclude::default(),
                    execute: true,
                },
                &mut budget(100),
            )
            .await
            .unwrap();
            assert_eq!((r.wantable, r.queued, r.failed), (2, 2, 1));
            assert_eq!(queued(&server), vec!["2"]);
            assert_eq!(
                annuals_queued(&server),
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
        });
    }

    #[test]
    fn annuals_share_the_limit_and_honour_include() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            series_with_annuals(&server);
            let r = want(
                "m",
                &client(&server),
                WantRequest {
                    series: Some("500"),
                    all: false,
                    from: None,
                    to: None,
                    include: IssueInclude {
                        snatched: true,
                        ignored: false,
                    },
                    execute: false,
                },
                &mut budget(2),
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
                WantRequest {
                    series: Some("500"),
                    all: false,
                    from: Some("1"),
                    to: None,
                    include: IssueInclude::default(),
                    execute: false,
                },
                &mut budget(100),
            )
            .await
            .unwrap();
            assert!(ranged.issues.iter().all(|i| !i.annual));
        });
    }

    #[test]
    fn a_range_reports_the_annuals_it_leaves_out() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            series_with_annuals(&server);
            queue_ok(&server);
            for execute in [false, true] {
                for (from, excluded) in [(Some("1"), 2), (None, 0)] {
                    let r = want(
                        "m",
                        &client(&server),
                        WantRequest {
                            series: Some("500"),
                            all: false,
                            from,
                            to: None,
                            include: IssueInclude::default(),
                            execute,
                        },
                        &mut budget(100),
                    )
                    .await
                    .unwrap();
                    assert_eq!(r.annuals_excluded, excluded);
                }
            }
        });
    }
}
