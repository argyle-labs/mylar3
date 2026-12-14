use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use plugin_toolkit::prelude::*;
use plugin_toolkit::time::Timestamp;

use crate::api::{
    BlockedProvider, ConfigIni, IssueState, Mylar, Snatch, Wanted, WantedIssue, WebUiError,
};
use crate::series::AuditReport;

const KEYS: &[&str] = &[
    "usenet_retention",
    "search_delay",
    "newznab",
    "nzb_downloader",
    "sab_host",
    "sab_apikey",
    "sab_category",
    "sab_client_post_processing",
    "sab_to_mylar",
    "sab_directory",
    "post_processing",
    "enable_check_folder",
    "check_folder",
    "enable_torrents",
    "enable_torrent_search",
    "enable_torznab",
    "torrent_downloader",
    "failed_download_handling",
];

const STUCK_SAMPLE: usize = 10;
pub(crate) const MAX_SERIES_LOOKUPS: usize = 50;

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RetentionCheck {
    #[orca(description = "Days Mylar sends as newznab `maxage`; indexers drop older posts.")]
    pub(crate) usenet_retention_days: Option<i64>,
    #[orca(description = "Posts older than this date are filtered out by the indexer.")]
    pub(crate) cutoff_date: Option<String>,
    #[orca(description = "Oldest release (else cover) date among Wanted issues and annuals.")]
    pub(crate) oldest_wanted_date: Option<String>,
    #[orca(description = "Wanted issues with a usable date.")]
    pub(crate) wanted_dated: usize,
    #[orca(description = "Wanted issues released before `cutoff_date`.")]
    pub(crate) wanted_before_cutoff: Option<usize>,
    #[orca(description = "The cutoff hides at least one Wanted issue.")]
    pub(crate) drift: Option<bool>,
    #[orca(
        description = "Smallest retention, in days, whose cutoff reaches `oldest_wanted_date`."
    )]
    pub(crate) covering_days: Option<i64>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PostProcessingCheck {
    #[orca(description = "`sabnzbd`, `nzbget`, `blackhole`, `none`, or Mylar's raw value.")]
    pub(crate) nzb_downloader: Option<String>,
    pub(crate) sab_host: Option<String>,
    pub(crate) sab_api_key_set: Option<bool>,
    pub(crate) sab_category: Option<String>,
    #[orca(
        description = "`sab_client_post_processing`: Mylar polls SAB and imports finished jobs."
    )]
    pub(crate) completed_download_handling: Option<bool>,
    #[orca(description = "`sab_to_mylar`: map SAB's storage path onto `sab_directory`.")]
    pub(crate) sab_to_mylar: Option<bool>,
    pub(crate) sab_directory: Option<String>,
    pub(crate) post_processing: Option<bool>,
    pub(crate) check_folder_enabled: Option<bool>,
    pub(crate) check_folder: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StuckIssue {
    pub(crate) comic: String,
    pub(crate) issue: String,
    #[orca(description = "Mylar's local time.")]
    pub(crate) snatched_at: String,
    pub(crate) provider: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StuckSnatched {
    pub(crate) threshold_hours: u32,
    #[orca(
        description = "Issues whose latest history row is `Snatched` and older than the threshold."
    )]
    pub(crate) count: usize,
    #[orca(description = "Issues grabbed more than once.")]
    pub(crate) repeat_grabbed: usize,
    pub(crate) oldest: Option<String>,
    pub(crate) sample: Vec<StuckIssue>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchCheck {
    #[orca(description = "Minutes between provider hits.")]
    pub(crate) search_delay_minutes: Option<i64>,
    #[orca(description = "A whole number of at least 1, the only form Mylar honours.")]
    pub(crate) search_delay_valid: Option<bool>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TorrentCheck {
    pub(crate) torrents_enabled: Option<bool>,
    pub(crate) torrent_search_enabled: Option<bool>,
    pub(crate) torznab_enabled: Option<bool>,
    #[orca(description = "Configured torrent client name, or Mylar's raw value.")]
    pub(crate) downloader: Option<String>,
    #[orca(description = "The selected downloader has its host (or watch dir) set.")]
    pub(crate) client_configured: Option<bool>,
    #[orca(description = "Torrent results can be grabbed but have nowhere to go.")]
    pub(crate) drift: Option<bool>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderBlock {
    pub(crate) provider: String,
    pub(crate) resume: String,
    pub(crate) reason: Option<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusReport {
    pub(crate) name: String,
    pub(crate) series: usize,
    pub(crate) wanted: usize,
    pub(crate) retention: RetentionCheck,
    pub(crate) post_processing: PostProcessingCheck,
    pub(crate) stuck_snatched: StuckSnatched,
    pub(crate) search: SearchCheck,
    pub(crate) torrents: TorrentCheck,
    pub(crate) blocked_providers: Vec<ProviderBlock>,
    pub(crate) blocked_providers_error: Option<String>,
    #[orca(description = "Series audit totals; only present when `deep` was requested.")]
    pub(crate) audit: Option<ComicAuditSummary>,
    #[orca(description = "Why the settings table could not be read.")]
    pub(crate) config_error: Option<String>,
    #[orca(
        description = "Settings that could not be read (absent from `config.ini` or table unreadable)."
    )]
    pub(crate) unknown: Vec<String>,
    #[orca(description = "Detected drift, one line each.")]
    pub(crate) findings: Vec<String>,
    #[orca(description = "Informational lines that do not affect `healthy`.")]
    pub(crate) notes: Vec<String>,
    #[orca(description = "No findings and the settings table was readable.")]
    pub(crate) healthy: bool,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ComicAuditSummary {
    #[orca(description = "Series with an issue `series.want` can queue.")]
    pub(crate) wantable_series: usize,
    pub(crate) wantable_issues: usize,
    #[orca(
        description = "Wantable issues with no IssueID; `series.want` reports them as error rows."
    )]
    pub(crate) unqueueable_issues: usize,
    #[orca(description = "Series with an annual `series.want` can queue.")]
    pub(crate) wantable_annual_series: usize,
    pub(crate) wantable_annuals: usize,
    #[orca(
        description = "Wantable annuals with no IssueID or no number; `series.want` reports them as error rows."
    )]
    pub(crate) unqueueable_annuals: usize,
    #[orca(description = "Series with a whole-number gap that has no issue row.")]
    pub(crate) gap_series: usize,
    pub(crate) gaps: usize,
    #[orca(
        description = "Series whose numbering spans far more than its issue count, so gaps are not listed."
    )]
    pub(crate) renumbered_or_sparse: usize,
    #[orca(description = "Series whose issues could not be read.")]
    pub(crate) errors: usize,
}

pub(crate) async fn status(
    name: &str,
    m: &Mylar,
    stuck_hours: u32,
    deep: bool,
) -> Result<StatusReport> {
    let index = m.index().await?;
    let wanted = m.wanted().await?;
    let history = current(m, m.history().await?, stuck_hours, Timestamp::now()).await?;
    let config = m.config().await;
    let blocks = m.blocked_providers().await;
    let audit = if deep {
        Some(crate::series::audit_index(name, m, &index, None).await?)
    } else {
        None
    };
    Ok(build(
        name,
        Reads {
            series: index.len(),
            wanted: &wanted,
            history: &history,
            config,
            audit: audit.as_ref(),
            blocks,
        },
        stuck_hours,
        Timestamp::now(),
    ))
}

pub(crate) struct Reads<'a> {
    pub(crate) series: usize,
    pub(crate) wanted: &'a Wanted,
    pub(crate) history: &'a [Snatch],
    pub(crate) config: Result<ConfigIni>,
    pub(crate) audit: Option<&'a AuditReport>,
    pub(crate) blocks: Result<Vec<BlockedProvider>>,
}

pub(crate) fn build(
    name: &str,
    reads: Reads<'_>,
    stuck_hours: u32,
    now: Timestamp,
) -> StatusReport {
    let Reads {
        series,
        wanted,
        history,
        config,
        audit,
        blocks,
    } = reads;
    let (ini, config_error) = match config {
        Ok(ini) => (ini, None),
        Err(e) => (ConfigIni::default(), Some(e.to_string())),
    };
    let unknown: Vec<String> = KEYS
        .iter()
        .filter(|k| !ini.has(k))
        .map(ToString::to_string)
        .collect();

    let issues: Vec<&WantedIssue> = wanted.issues.iter().chain(&wanted.annuals).collect();
    let retention = retention(&ini, &issues, now);
    let post_processing = post_processing(&ini);
    let stuck_snatched = stuck(history, stuck_hours, now);
    let search = search(&ini);
    let torrents = torrents(&ini);

    let mut findings: Vec<String> = retention_finding(&retention).into_iter().collect();
    findings.extend(post_processing_findings(&ini, &post_processing));
    findings.extend(grab_findings(&ini, &stuck_snatched, stuck_hours));
    if search.search_delay_valid == Some(false) {
        findings.push(format!(
            "search_delay={} is not a whole number of minutes >= 1",
            ini.get("search_delay").unwrap_or("")
        ));
    }
    if torrents.drift == Some(true) {
        findings.push(format!(
            "torrent search is on but torrent downloader {} is not configured (enable_torrents={}); \
             sends fail with 'TorrentClient' object has no attribute 'client'",
            torrents.downloader.as_deref().unwrap_or("?"),
            fmt_opt(torrents.torrents_enabled),
        ));
    }
    let mut notes = Vec::new();
    let audit = audit.map(|a| summarize(a, &mut findings, &mut notes));
    let (blocked_providers, blocked_providers_error) = match blocks {
        Ok(blocks) => (active_blocks(blocks, now), None),
        Err(e) if config_error.is_some() && e.downcast_ref::<WebUiError>().is_some() => {
            (Vec::new(), None)
        }
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    for b in &blocked_providers {
        notes.push(format!(
            "warning: provider {} is blocked until {}: {}",
            b.provider,
            b.resume,
            b.reason.as_deref().unwrap_or("no reason given"),
        ));
    }

    StatusReport {
        name: name.to_owned(),
        series,
        wanted: issues.len(),
        healthy: findings.is_empty() && config_error.is_none(),
        retention,
        post_processing,
        stuck_snatched,
        search,
        torrents,
        blocked_providers,
        blocked_providers_error,
        audit,
        config_error,
        unknown,
        findings,
        notes,
    }
}

fn retention_finding(retention: &RetentionCheck) -> Option<String> {
    (retention.drift == Some(true)).then(|| {
        format!(
            "usenet_retention={} sends maxage={} so indexers drop posts before {}; {} of {} \
             dated Wanted issues were released before that; mylar3.configure raises it to {} \
             (--dry-run previews)",
            retention.usenet_retention_days.unwrap_or_default(),
            retention.usenet_retention_days.unwrap_or_default(),
            retention.cutoff_date.as_deref().unwrap_or("?"),
            retention.wanted_before_cutoff.unwrap_or_default(),
            retention.wanted_dated,
            retention.covering_days.unwrap_or_default(),
        )
    })
}

fn grab_findings(ini: &ConfigIni, stuck_snatched: &StuckSnatched, stuck_hours: u32) -> Vec<String> {
    let mut findings = Vec::new();
    if stuck_snatched.count > 0 {
        findings.push(format!(
            "{} issues stuck at Snatched for more than {}h (oldest {}); \
             mylar3.snatched.resolve fails the dead grabs",
            stuck_snatched.count,
            stuck_hours,
            stuck_snatched.oldest.as_deref().unwrap_or("?"),
        ));
    }
    if stuck_snatched.repeat_grabbed > 0 {
        let cause = if ini.flag("failed_download_handling") == Some(false) {
            "failed_download_handling is off, so Mylar keeps no failed list and re-grabs the \
             same release; mylar3.configure turns it on (--dry-run \
             previews)"
        } else {
            "earlier grabs never imported and were not failed, so their releases stay \
             eligible; mylar3.snatched.resolve fails them"
        };
        findings.push(format!(
            "{} issues grabbed more than once: {cause}",
            stuck_snatched.repeat_grabbed,
        ));
    }
    if ini.flag("failed_download_handling") == Some(false) && stuck_snatched.repeat_grabbed == 0 {
        findings.push(
            "failed_download_handling is off: a failed download leaves the release eligible \
             and Mylar grabs it again"
                .into(),
        );
    }
    findings
}

fn active_blocks(blocks: Vec<BlockedProvider>, now: Timestamp) -> Vec<ProviderBlock> {
    blocks
        .into_iter()
        .filter_map(|b| {
            let resume = match parse_mylar_resume(&b.resume) {
                Some(t) if t.unix_seconds() <= now.unix_seconds() => return None,
                Some(t) => t.to_rfc3339(),
                None => b.resume,
            };
            Some(ProviderBlock {
                provider: b.provider,
                resume,
                reason: b.reason,
            })
        })
        .collect()
}

fn parse_mylar_resume(s: &str) -> Option<Timestamp> {
    let mut parts = s.split_whitespace();
    let (date, time, meridiem) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let mut hms = time.split(':').map(|n| n.parse::<u32>().ok());
    let (h, m, sec) = (hms.next()??, hms.next()??, hms.next()??);
    if hms.next().is_some() || !(1..=12).contains(&h) {
        return None;
    }
    let hour = match meridiem {
        "AM" => h % 12,
        "PM" => h % 12 + 12,
        _ => return None,
    };
    Timestamp::parse_rfc3339(&format!("{date}T{hour:02}:{m:02}:{sec:02}Z")).ok()
}

fn summarize(
    a: &AuditReport,
    findings: &mut Vec<String>,
    notes: &mut Vec<String>,
) -> ComicAuditSummary {
    let summary = ComicAuditSummary {
        wantable_series: a.series.iter().filter(|s| !s.missing.is_empty()).count(),
        wantable_issues: a.missing_issues,
        unqueueable_issues: a.no_id_issues,
        wantable_annual_series: a
            .series
            .iter()
            .filter(|s| !s.annuals.missing.is_empty())
            .count(),
        wantable_annuals: a.missing_annuals,
        unqueueable_annuals: a
            .series
            .iter()
            .flat_map(|s| &s.annuals.missing)
            .filter(|m| m.issue_id.is_none() || m.issue_number.is_none())
            .count(),
        gap_series: a.series.iter().filter(|s| s.gaps.missing > 0).count(),
        gaps: a.gaps,
        renumbered_or_sparse: a.renumbered_or_sparse,
        errors: a.errors.len(),
    };
    if summary.wantable_series > 0 {
        let unqueueable = match summary.unqueueable_issues {
            0 => String::new(),
            n => format!(" ({n} have no IssueID and cannot be queued)"),
        };
        findings.push(format!(
            "{} series have {} issues not Downloaded/Archived/Snatched/Ignored{unqueueable}; \
             mylar3.series.audit lists them, mylar3.series.want queues them",
            summary.wantable_series, summary.wantable_issues,
        ));
    }
    if summary.wantable_annual_series > 0 {
        let unqueueable = match summary.unqueueable_annuals {
            0 => String::new(),
            n => format!(" ({n} have no IssueID or number and cannot be queued)"),
        };
        findings.push(format!(
            "{} series have {} annuals not Downloaded/Archived/Snatched/Ignored{unqueueable}; \
             mylar3.series.audit lists them, mylar3.series.want queues them",
            summary.wantable_annual_series, summary.wantable_annuals,
        ));
    }
    if summary.errors > 0 {
        findings.push(format!(
            "{} series could not be audited (getComic failed); mylar3.series.audit lists the errors",
            summary.errors,
        ));
    }
    if summary.gap_series > 0 {
        notes.push(format!(
            "{} series have {} numbering gaps with no issue row to queue; \
             mylar3.series.search and mylar3.series.add, or a metadata refresh in Mylar, fill them",
            summary.gap_series, summary.gaps,
        ));
    }
    if summary.renumbered_or_sparse > 0 {
        notes.push(format!(
            "{} series number far past their issue count (legacy renumbering or a bad metadata row), \
             so their gaps are not listed and they count as incomplete; mylar3.series.audit shows each span",
            summary.renumbered_or_sparse,
        ));
    }
    summary
}

pub(crate) fn issue_date(i: &WantedIssue) -> Option<String> {
    [&i.release_date, &i.issue_date]
        .into_iter()
        .flatten()
        .map(|d| d.trim())
        .find(|d| {
            d.len() >= 10
                && d.as_bytes()
                    .get(..4)
                    .is_some_and(|y| y.iter().all(u8::is_ascii_digit))
                && !d.starts_with("0000")
        })
        .and_then(|d| d.get(..10))
        .map(str::to_owned)
}

fn retention(ini: &ConfigIni, issues: &[&WantedIssue], now: Timestamp) -> RetentionCheck {
    let days = ini.int("usenet_retention");
    let dates: Vec<String> = issues.iter().filter_map(|i| issue_date(i)).collect();
    let oldest_wanted_date = dates.iter().min().cloned();
    let cutoff_date = days
        .and_then(|d| u64::try_from(d).ok())
        .map(|d| now.minus(Duration::from_secs(d * 86_400)).date());
    let wanted_before_cutoff = cutoff_date
        .as_ref()
        .map(|c| dates.iter().filter(|d| d.as_str() < c.as_str()).count());
    RetentionCheck {
        usenet_retention_days: days,
        drift: wanted_before_cutoff.map(|n| n > 0),
        covering_days: oldest_wanted_date
            .as_deref()
            .and_then(|d| covering_days(d, now)),
        cutoff_date,
        oldest_wanted_date,
        wanted_dated: dates.len(),
        wanted_before_cutoff,
    }
}

pub(crate) fn covering_days(date: &str, now: Timestamp) -> Option<i64> {
    let mut parts = date.splitn(3, '-');
    let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
    let unzero = |p: &str| {
        if p == "00" {
            "01".to_owned()
        } else {
            p.to_owned()
        }
    };
    let day =
        Timestamp::parse_rfc3339(&format!("{y}-{}-{}T00:00:00Z", unzero(m), unzero(d))).ok()?;
    let secs = now.unix_seconds() - day.unix_seconds();
    (secs >= 0).then(|| (secs + 86_399) / 86_400 + 1)
}

fn nzb_downloader_name(v: i64) -> String {
    match v {
        0 => "sabnzbd".into(),
        1 => "nzbget".into(),
        2 => "blackhole".into(),
        3 => "none".into(),
        other => other.to_string(),
    }
}

fn post_processing(ini: &ConfigIni) -> PostProcessingCheck {
    PostProcessingCheck {
        nzb_downloader: ini.int("nzb_downloader").map(nzb_downloader_name),
        sab_host: ini.get("sab_host").map(str::to_owned),
        sab_api_key_set: ini
            .has("sab_apikey")
            .then(|| ini.get("sab_apikey").is_some()),
        sab_category: ini.get("sab_category").map(str::to_owned),
        completed_download_handling: ini.flag("sab_client_post_processing"),
        sab_to_mylar: ini.flag("sab_to_mylar"),
        sab_directory: ini.get("sab_directory").map(str::to_owned),
        post_processing: ini.flag("post_processing"),
        check_folder_enabled: ini.flag("enable_check_folder"),
        check_folder: ini.get("check_folder").map(str::to_owned),
    }
}

fn post_processing_findings(ini: &ConfigIni, pp: &PostProcessingCheck) -> Vec<String> {
    let mut out = Vec::new();
    if ini.flag("newznab") == Some(true) && pp.nzb_downloader.as_deref() == Some("none") {
        out.push(
            "newznab indexers are on but nzb_downloader=3 (none): Mylar aborts every search \
             with 'There are no search providers enabled'"
                .into(),
        );
    }
    if pp.nzb_downloader.as_deref() != Some("sabnzbd") {
        return out;
    }
    if ini.has("sab_host") && pp.sab_host.is_none() {
        out.push("nzb_downloader=sabnzbd but sab_host is empty".into());
    }
    if pp.sab_api_key_set == Some(false) {
        out.push("nzb_downloader=sabnzbd but sab_apikey is empty".into());
    }
    let cdh = pp.completed_download_handling;
    let folder = pp.check_folder_enabled;
    if cdh == Some(false) && folder == Some(false) {
        out.push(
            "completed downloads are never imported: completed download handling \
             (sab_client_post_processing) and the folder monitor (enable_check_folder) are both off"
                .into(),
        );
    }
    if cdh == Some(true) && pp.sab_category.is_none() && ini.has("sab_category") {
        out.push(
            "completed download handling is on with no sab_category: Mylar's SAB history \
             lookup is unfiltered and its CDH path mapping assumes no category folder"
                .into(),
        );
    }
    if cdh == Some(true) && pp.sab_to_mylar == Some(true) && pp.sab_directory.is_none() {
        out.push(
            "sab_to_mylar is on but sab_directory is empty, so SAB paths cannot be mapped".into(),
        );
    }
    if folder == Some(true) && pp.check_folder.is_none() && ini.has("check_folder") {
        out.push("enable_check_folder is on but check_folder is empty".into());
    }
    if pp.post_processing == Some(false) {
        out.push("post_processing is off: nothing is renamed or moved into the library".into());
    }
    out
}

const MAX_NEGATIVE_UTC_OFFSET: Duration = Duration::from_hours(12);

pub(crate) fn earliest_mylar_local_time(t: Timestamp) -> String {
    mylar_time(t.minus(MAX_NEGATIVE_UTC_OFFSET))
}

fn mylar_time(t: Timestamp) -> String {
    t.to_rfc3339()
        .replacen('T', " ", 1)
        .trim_end_matches('Z')
        .to_owned()
}

pub(crate) type SeriesIssues = HashMap<String, Vec<IssueState>>;

pub(crate) async fn current(
    m: &Mylar,
    history: Vec<Snatch>,
    stuck_hours: u32,
    now: Timestamp,
) -> Result<Vec<Snatch>> {
    Ok(current_with_series(m, history, stuck_hours, now).await?.0)
}

pub(crate) async fn current_with_series(
    m: &Mylar,
    history: Vec<Snatch>,
    stuck_hours: u32,
    now: Timestamp,
) -> Result<(Vec<Snatch>, SeriesIssues)> {
    let mut seen = BTreeSet::new();
    let comics: Vec<String> = stuck_snatches(&history, stuck_hours, now)
        .0
        .iter()
        .filter_map(|s| s.comic_id.clone())
        .filter(|id| seen.insert(id.clone()))
        .take(MAX_SERIES_LOOKUPS)
        .collect();
    let mut moved_on = BTreeSet::new();
    let mut series = SeriesIssues::new();
    for id in comics {
        let c = m.comic(&id).await?;
        let issues: Vec<IssueState> = c.issues.into_iter().chain(c.annuals).collect();
        moved_on.extend(
            issues
                .iter()
                .filter(|i| i.status.as_deref() != Some("Snatched"))
                .filter_map(|i| i.id.clone()),
        );
        series.insert(id, issues);
    }
    Ok((drop_moved_on(history, &moved_on), series))
}

fn drop_moved_on(history: Vec<Snatch>, moved_on: &BTreeSet<String>) -> Vec<Snatch> {
    history
        .into_iter()
        .filter(|s| s.issue_id.as_ref().is_none_or(|id| !moved_on.contains(id)))
        .collect()
}

pub(crate) fn stuck_snatches(
    history: &[Snatch],
    threshold_hours: u32,
    now: Timestamp,
) -> (Vec<&Snatch>, BTreeMap<&str, usize>) {
    let before = mylar_time(now.minus(Duration::from_secs(u64::from(threshold_hours) * 3600)));
    let mut latest: BTreeMap<&str, &Snatch> = BTreeMap::new();
    let mut grabs: BTreeMap<&str, usize> = BTreeMap::new();
    for s in history {
        let Some(id) = s.issue_id.as_deref() else {
            continue;
        };
        if s.status.as_deref() == Some("Snatched") {
            *grabs.entry(id).or_default() += 1;
        }
        let newer = latest
            .get(id)
            .is_none_or(|cur| s.date_added.as_deref() >= cur.date_added.as_deref());
        if newer {
            latest.insert(id, s);
        }
    }
    let mut stuck: Vec<&Snatch> = latest
        .into_values()
        .filter(|s| s.status.as_deref() == Some("Snatched"))
        .filter(|s| s.date_added.as_deref().is_some_and(|d| d < before.as_str()))
        .collect();
    stuck.sort_by(|a, b| a.date_added.cmp(&b.date_added));
    (stuck, grabs)
}

pub(crate) fn stuck(history: &[Snatch], threshold_hours: u32, now: Timestamp) -> StuckSnatched {
    let (stuck, grabs) = stuck_snatches(history, threshold_hours, now);
    StuckSnatched {
        threshold_hours,
        count: stuck.len(),
        repeat_grabbed: grabs.values().filter(|n| **n > 1).count(),
        oldest: stuck.first().and_then(|s| s.date_added.clone()),
        sample: stuck
            .iter()
            .take(STUCK_SAMPLE)
            .map(|s| StuckIssue {
                comic: s.comic_name.clone().unwrap_or_default(),
                issue: s.issue_number.clone().unwrap_or_default(),
                snatched_at: s.date_added.clone().unwrap_or_default(),
                provider: s.provider.clone(),
            })
            .collect(),
    }
}

fn search(ini: &ConfigIni) -> SearchCheck {
    let raw = ini.get("search_delay");
    let minutes = raw.and_then(|v| v.parse::<i64>().ok());
    SearchCheck {
        search_delay_minutes: minutes,
        search_delay_valid: ini.has("search_delay").then(|| {
            raw.is_some_and(|v| v.bytes().all(|b| b.is_ascii_digit())) && minutes >= Some(1)
        }),
    }
}

fn torrent_downloader_name(v: i64) -> String {
    match v {
        0 => "watchfolder".into(),
        1 => "utorrent".into(),
        2 => "rtorrent".into(),
        3 => "transmission".into(),
        4 => "deluge".into(),
        5 => "qbittorrent".into(),
        other => other.to_string(),
    }
}

fn client_configured(ini: &ConfigIni, downloader: i64) -> Option<bool> {
    let host = |k: &str| ini.has(k).then(|| ini.get(k).is_some());
    match downloader {
        0 => {
            let local =
                ini.flag("torrent_local") == Some(true) && ini.get("local_watchdir").is_some();
            let seedbox =
                ini.flag("torrent_seedbox") == Some(true) && ini.get("seedbox_watchdir").is_some();
            let known = ini.has("torrent_local") || ini.has("torrent_seedbox");
            known.then_some(local || seedbox)
        }
        1 => host("utorrent_host"),
        2 => host("rtorrent_host"),
        3 => host("transmission_host"),
        4 => host("deluge_host"),
        5 => host("qbittorrent_host"),
        _ => None,
    }
}

fn torrents(ini: &ConfigIni) -> TorrentCheck {
    let torrents_enabled = ini.flag("enable_torrents");
    let torrent_search_enabled = ini.flag("enable_torrent_search");
    let torznab_enabled = ini.flag("enable_torznab");
    let downloader = ini.int("torrent_downloader");
    let client_configured = downloader.and_then(|d| client_configured(ini, d));
    let searching = match (torrent_search_enabled, torznab_enabled) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    };
    let drift = match searching {
        Some(false) => Some(false),
        Some(true) => match (torrents_enabled, client_configured) {
            (Some(false), _) | (_, Some(false)) => Some(true),
            (Some(true), Some(true)) => Some(false),
            _ => None,
        },
        None => None,
    };
    TorrentCheck {
        torrents_enabled,
        torrent_search_enabled,
        torznab_enabled,
        downloader: downloader.map(torrent_downloader_name),
        client_configured,
        drift,
    }
}

fn fmt_opt(v: Option<bool>) -> String {
    v.map_or_else(|| "unknown".into(), |b| b.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        Timestamp::parse_rfc3339("2026-10-05T12:00:00Z").unwrap()
    }

    #[test]
    fn mylar_cutoff_is_shifted_back_by_the_most_negative_utc_offset() {
        assert_eq!(earliest_mylar_local_time(now()), "2026-10-05 00:00:00");
    }

    #[test]
    fn mylar_cutoff_precedes_the_instant_in_every_timezone() {
        let cutoff = earliest_mylar_local_time(now());
        for hours in -12i64..=14 {
            let local = Timestamp::from_unix_seconds(now().unix_seconds() + hours * 3600)
                .unwrap()
                .to_rfc3339()
                .replacen('T', " ", 1)
                .trim_end_matches('Z')
                .to_owned();
            assert!(cutoff <= local, "offset {hours}h: {cutoff} > {local}");
        }
    }

    fn ini(pairs: &[(&str, &str)]) -> ConfigIni {
        ConfigIni(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    fn issue(release: &str, cover: &str) -> WantedIssue {
        WantedIssue {
            comic_name: Some("X".into()),
            issue_number: Some("1".into()),
            release_date: Some(release.into()),
            issue_date: Some(cover.into()),
            comic_id: None,
            issue_id: None,
        }
    }

    fn snatch(id: &str, at: &str, status: &str) -> Snatch {
        Snatch {
            issue_id: Some(id.into()),
            comic_name: Some(format!("C{id}")),
            issue_number: Some("1".into()),
            date_added: Some(at.into()),
            status: Some(status.into()),
            provider: Some("NZBGeek".into()),
            hash: None,
            comic_id: Some("c".into()),
        }
    }

    #[test]
    fn retention_counts_wanted_hidden_by_the_cutoff() {
        let wanted = Wanted {
            issues: vec![
                issue("2010-01-06", "2010-03-01"),
                issue("0000-00-00", "2016-12-01"),
                issue("2020-05-05", "2020-07-01"),
            ],
            annuals: vec![issue("", "1999-01-00")],
        };
        let s = build(
            "m",
            Reads {
                series: 3,
                wanted: &wanted,
                history: &[],
                config: Ok(ini(&[("usenet_retention", "3500")])),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert_eq!(s.retention.cutoff_date.as_deref(), Some("2017-03-06"));
        assert_eq!(
            s.retention.oldest_wanted_date.as_deref(),
            Some("1999-01-00")
        );
        assert_eq!(s.retention.wanted_dated, 4);
        assert_eq!(s.retention.wanted_before_cutoff, Some(3));
        assert_eq!(s.retention.drift, Some(true));
        assert_eq!(s.wanted, 4);
        assert!(s.findings.iter().any(|f| f.contains("maxage=3500")));
        assert_eq!(s.retention.covering_days, Some(10141));
        assert!(!s.healthy);

        let s = build(
            "m",
            Reads {
                series: 3,
                wanted: &wanted,
                history: &[],
                config: Ok(ini(&[("usenet_retention", "10141")])),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert_eq!(s.retention.drift, Some(false));

        let s = build(
            "m",
            Reads {
                series: 3,
                wanted: &wanted,
                history: &[],
                config: Ok(ini(&[("usenet_retention", "12000")])),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert_eq!(s.retention.drift, Some(false));
    }

    #[test]
    fn covering_days_reaches_the_date() {
        assert_eq!(covering_days("2026-10-05", now()), Some(2));
        assert_eq!(covering_days("2026-10-04", now()), Some(3));
        assert_eq!(covering_days("2027-01-01", now()), None);
        assert_eq!(covering_days("garbage", now()), None);
    }

    #[test]
    fn unreadable_config_reports_unknown_not_guesses() {
        let wanted = Wanted {
            issues: vec![issue("2010-01-06", "")],
            annuals: vec![],
        };
        let s = build(
            "m",
            Reads {
                series: 1,
                wanted: &wanted,
                history: &[],
                config: Err(anyhow!("forms login")),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert_eq!(s.config_error.as_deref(), Some("forms login"));
        assert_eq!(s.unknown.len(), KEYS.len());
        assert_eq!(s.retention.usenet_retention_days, None);
        assert_eq!(s.retention.drift, None);
        assert_eq!(
            s.retention.oldest_wanted_date.as_deref(),
            Some("2010-01-06")
        );
        assert_eq!(s.post_processing.completed_download_handling, None);
        assert_eq!(s.torrents.drift, None);
        assert_eq!(s.search.search_delay_valid, None);
        assert!(s.findings.is_empty(), "{:?}", s.findings);
        assert!(!s.healthy);
    }

    #[test]
    fn stuck_uses_each_issues_latest_row() {
        let history = vec![
            snatch("1", "2026-09-01 10:00:00", "Snatched"),
            snatch("1", "2026-09-02 10:00:00", "Snatched"),
            snatch("2", "2026-09-03 10:00:00", "Snatched"),
            snatch("2", "2026-09-03 11:00:00", "Post-Processed"),
            snatch("3", "2026-10-05 09:00:00", "Snatched"),
        ];
        let s = build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &history,
                config: Ok(ini(&[])),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert_eq!(s.stuck_snatched.count, 1);
        assert_eq!(s.stuck_snatched.repeat_grabbed, 1);
        assert_eq!(
            s.stuck_snatched.oldest.as_deref(),
            Some("2026-09-02 10:00:00")
        );
        assert_eq!(s.stuck_snatched.sample[0].comic, "C1");
        let s = build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &history,
                config: Ok(ini(&[])),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            1,
            now(),
        );
        assert_eq!(s.stuck_snatched.count, 2);
    }

    #[test]
    fn grab_just_past_stuck_hours_is_stuck() {
        let history = vec![snatch("1", "2026-10-04 11:59:59", "Snatched")];
        let (stuck, _) = stuck_snatches(&history, 24, now());
        assert_eq!(stuck.len(), 1);
    }

    #[test]
    fn repeat_grabs_are_a_finding_and_name_failed_handling() {
        let history = vec![
            snatch("1", "2026-10-05 08:00:00", "Snatched"),
            snatch("1", "2026-10-05 09:00:00", "Snatched"),
        ];
        let at = |fdh: &str| {
            build(
                "m",
                Reads {
                    series: 0,
                    wanted: &Wanted::default(),
                    history: &history,
                    config: Ok(ini(&[("failed_download_handling", fdh)])),
                    audit: None,
                    blocks: Ok(Vec::new()),
                },
                24,
                now(),
            )
        };
        let s = at("False");
        assert_eq!(s.stuck_snatched.count, 0);
        assert_eq!(s.findings.len(), 1, "{:?}", s.findings);
        assert!(s.findings[0].contains("1 issues grabbed more than once"));
        assert!(s.findings[0].contains("failed_download_handling is off"));
        let s = at("True");
        assert_eq!(s.findings.len(), 1, "{:?}", s.findings);
        assert!(s.findings[0].contains("not failed"));
        let s = build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &[],
                config: Ok(ini(&[("failed_download_handling", "False")])),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert!(s.findings[0].starts_with("failed_download_handling is off"));
    }

    #[test]
    fn cdh_findings() {
        let off = ini(&[
            ("newznab", "True"),
            ("nzb_downloader", "0"),
            ("sab_host", "http://10.0.0.15:8080"),
            ("sab_apikey", "k"),
            ("sab_category", "comics"),
            ("sab_client_post_processing", "False"),
            ("enable_check_folder", "False"),
            ("post_processing", "True"),
        ]);
        let s = build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &[],
                config: Ok(off),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert_eq!(s.post_processing.nzb_downloader.as_deref(), Some("sabnzbd"));
        assert_eq!(s.post_processing.sab_api_key_set, Some(true));
        assert!(
            s.findings.iter().any(|f| f.contains("never imported")),
            "{:?}",
            s.findings
        );

        let none = ini(&[("newznab", "True"), ("nzb_downloader", "3")]);
        let s = build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &[],
                config: Ok(none),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert!(s.findings.iter().any(|f| f.contains("no search providers")));
    }

    #[test]
    fn search_delay_validity() {
        let ok = build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &[],
                config: Ok(ini(&[("search_delay", "5")])),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert_eq!(ok.search.search_delay_minutes, Some(5));
        assert_eq!(ok.search.search_delay_valid, Some(true));
        let bad = build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &[],
                config: Ok(ini(&[("search_delay", "5.0")])),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert_eq!(bad.search.search_delay_valid, Some(false));
    }

    #[test]
    fn torrent_search_without_a_client_is_drift() {
        let cfg = ini(&[
            ("enable_torrents", "True"),
            ("enable_torrent_search", "True"),
            ("enable_torznab", "False"),
            ("torrent_downloader", "5"),
            ("qbittorrent_host", "None"),
        ]);
        let s = build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &[],
                config: Ok(cfg),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert_eq!(s.torrents.downloader.as_deref(), Some("qbittorrent"));
        assert_eq!(s.torrents.client_configured, Some(false));
        assert_eq!(s.torrents.drift, Some(true));

        let cfg = ini(&[
            ("enable_torrents", "True"),
            ("enable_torrent_search", "False"),
            ("enable_torznab", "True"),
            ("torrent_downloader", "5"),
            ("qbittorrent_host", "http://10.0.0.16:8080"),
        ]);
        let s = build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &[],
                config: Ok(cfg),
                audit: None,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        );
        assert_eq!(s.torrents.drift, Some(false));
    }

    #[test]
    fn requeued_issues_are_not_stuck() {
        crate::mock::run(async {
            use crate::mock::matchers::{method, path, query_param};
            use crate::mock::{Mock, MockServer, ResponseTemplate};
            use plugin_toolkit::serde_json;
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "getComic"))
                .and(query_param("id", "c"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "success": true,
                    "data": {"comic": [], "issues": [
                        {"id": "1", "status": "Wanted"}, {"id": "2", "status": "Snatched"}
                    ], "annuals": [{"id": "3", "status": "Downloaded"}]}
                })))
                .mount(&server);
            let m = Mylar::new(&server.uri(), "KEY", None);
            let at = "2020-01-01 00:00:00";
            let history = vec![
                snatch("1", at, "Snatched"),
                snatch("2", at, "Snatched"),
                snatch("3", at, "Snatched"),
            ];
            let kept = current(&m, history, 24, now()).await.unwrap();
            let s = stuck(&kept, 24, now());
            assert_eq!(s.count, 1);
            assert_eq!(s.sample[0].comic, "C2");
        });
    }

    #[test]
    fn series_lookups_are_bounded() {
        crate::mock::run(async {
            use crate::mock::matchers::{method, path, query_param};
            use crate::mock::{Mock, MockServer, ResponseTemplate};
            use plugin_toolkit::serde_json;
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "getComic"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "success": true, "data": {"comic": [], "issues": [], "annuals": []}
                })))
                .mount(&server);
            let m = Mylar::new(&server.uri(), "KEY", None);
            let history: Vec<Snatch> = (0..MAX_SERIES_LOOKUPS * 2)
                .map(|i| Snatch {
                    comic_id: Some(format!("c{i}")),
                    ..snatch(&i.to_string(), "2020-01-01 00:00:00", "Snatched")
                })
                .collect();
            let kept = current(&m, history, 24, now()).await.unwrap();
            assert_eq!(kept.len(), MAX_SERIES_LOOKUPS * 2);
            assert_eq!(server.received_requests().len(), MAX_SERIES_LOOKUPS);
        });
    }

    fn fleet(server: &crate::mock::MockServer, comic_ok: bool) {
        use crate::mock::matchers::{method, path, query_param};
        use crate::mock::{Mock, ResponseTemplate};
        use plugin_toolkit::serde_json::json;
        for (cmd, data) in [
            ("getIndex", json!([{"id": "1", "name": "Saga"}])),
            ("getWanted", json!({"issues": [], "annuals": []})),
            ("getHistory", json!([])),
        ] {
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", cmd))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"success": true, "data": data})),
                )
                .mount(server);
        }
        let comic = if comic_ok {
            ResponseTemplate::new(200).set_body_json(json!({
                "success": true,
                "data": {"comic": [{"id": "1", "totalIssues": 150}], "issues": [
                    {"id": "a", "number": "1", "status": "Downloaded"},
                    {"id": "b", "number": "2", "status": "Skipped"},
                    {"id": "c", "number": "4", "status": "Downloaded"},
                    {"id": "d", "number": "150", "status": "Downloaded"}
                ]}
            }))
        } else {
            ResponseTemplate::new(200).set_body_json(json!({
                "success": false, "error": {"message": "boom"}
            }))
        };
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getComic"))
            .respond_with(comic)
            .mount(server);
    }

    fn calls(server: &crate::mock::MockServer, cmd: &str) -> usize {
        server
            .received_requests()
            .iter()
            .filter(|r| r.url.query_pairs().any(|(k, v)| k == "cmd" && v == cmd))
            .count()
    }

    #[test]
    fn shallow_status_skips_the_series_audit() {
        crate::mock::run(async {
            let server = crate::mock::MockServer::start();
            fleet(&server, true);
            let m = Mylar::new(&server.uri(), "KEY", None);
            let s = status("m", &m, 24, false).await.unwrap();
            assert_eq!(s.audit, None);
            assert_eq!(calls(&server, "getComic"), 0);
            assert_eq!(calls(&server, "getIndex"), 1);
        });
    }

    #[test]
    fn deep_status_counts_wantable_issues_and_reuses_the_index() {
        crate::mock::run(async {
            let server = crate::mock::MockServer::start();
            fleet(&server, true);
            let m = Mylar::new(&server.uri(), "KEY", None);
            let s = status("m", &m, 24, true).await.unwrap();
            let a = s.audit.unwrap();
            assert_eq!((a.wantable_series, a.wantable_issues), (1, 1));
            assert_eq!((a.gap_series, a.gaps, a.errors), (1, 146, 0));
            assert_eq!(a.renumbered_or_sparse, 0);
            assert_eq!(calls(&server, "getComic"), 1);
            assert_eq!(calls(&server, "getIndex"), 1);
            assert!(s
                .findings
                .iter()
                .any(|f| f.starts_with("1 series have 1 issues") && f.contains("series.want")));
            assert!(s.notes.iter().any(|n| n.contains("146 numbering gaps")));
        });
    }

    #[test]
    fn deep_status_surfaces_audit_errors() {
        crate::mock::run(async {
            let server = crate::mock::MockServer::start();
            fleet(&server, false);
            let m = Mylar::new(&server.uri(), "KEY", None);
            let s = status("m", &m, 24, true).await.unwrap();
            assert_eq!(s.audit.unwrap().errors, 1);
            assert!(!s.healthy);
            assert!(s
                .findings
                .iter()
                .any(|f| f.contains("could not be audited")));
        });
    }

    fn status_with(audit: Option<&AuditReport>) -> StatusReport {
        build(
            "m",
            Reads {
                series: 1,
                wanted: &Wanted::default(),
                history: &[],
                config: Ok(ini(&[])),
                audit,
                blocks: Ok(Vec::new()),
            },
            24,
            now(),
        )
    }

    fn audit_of(issues: &[(&str, &str)]) -> AuditReport {
        let rows: Vec<IssueState> = issues
            .iter()
            .map(|(n, st)| IssueState {
                id: Some(format!("i{n}")),
                number: Some(n.to_string()),
                status: Some(st.to_string()),
            })
            .collect();
        crate::series::build_audit(
            "m",
            vec![crate::series::audit_series("1", None, None, &rows, &[])],
            Vec::new(),
        )
    }

    #[test]
    fn gaps_alone_keep_status_healthy() {
        let a = audit_of(&[("1", "Downloaded"), ("3", "Downloaded")]);
        let s = status_with(Some(&a));
        assert_eq!(s.audit.as_ref().unwrap().gaps, 1);
        assert_eq!(s.notes.len(), 1);
        assert!(s.findings.iter().all(|f| !f.contains("series.want")));
        let clean = status_with(None);
        assert_eq!(s.findings, clean.findings);
        assert_eq!(s.healthy, clean.healthy);
    }

    #[test]
    fn wantable_issues_make_status_unhealthy() {
        let a = audit_of(&[("1", "Downloaded"), ("2", "Wanted")]);
        let s = status_with(Some(&a));
        assert!(!s.healthy);
        assert!(s.notes.is_empty());
    }

    fn row(id: Option<&str>, n: Option<&str>, st: &str) -> IssueState {
        IssueState {
            id: id.map(str::to_owned),
            number: n.map(str::to_owned),
            status: Some(st.to_owned()),
        }
    }

    #[test]
    fn a_wantable_issue_with_no_id_is_named_unqueueable() {
        let issues = [
            row(None, Some("1"), "Wanted"),
            row(Some("i2"), Some("2"), "Downloaded"),
        ];
        let a = crate::series::build_audit(
            "m",
            vec![crate::series::audit_series("1", None, None, &issues, &[])],
            Vec::new(),
        );
        let s = status_with(Some(&a));
        let sum = s.audit.as_ref().unwrap();
        assert_eq!(
            (
                sum.wantable_series,
                sum.wantable_issues,
                sum.unqueueable_issues
            ),
            (1, 1, 1)
        );
        assert!(s
            .findings
            .iter()
            .any(|f| f.starts_with("1 series have 1 issues")
                && f.contains("(1 have no IssueID and cannot be queued)")
                && f.contains("series.want")));
    }

    #[test]
    fn a_missing_annual_alone_makes_status_unhealthy() {
        let issues = [row(Some("i1"), Some("1"), "Downloaded")];
        let annuals = [
            row(Some("a1"), Some("1"), "Wanted"),
            row(None, Some("2"), "Skipped"),
            row(Some("a3"), None, "Skipped"),
            row(Some("a4"), Some("4"), "Downloaded"),
        ];
        let a = crate::series::build_audit(
            "m",
            vec![crate::series::audit_series(
                "1", None, None, &issues, &annuals,
            )],
            Vec::new(),
        );
        let s = status_with(Some(&a));
        let sum = s.audit.as_ref().unwrap();
        assert_eq!((sum.wantable_series, sum.wantable_issues), (0, 0));
        assert_eq!(
            (
                sum.wantable_annual_series,
                sum.wantable_annuals,
                sum.unqueueable_annuals
            ),
            (1, 3, 2)
        );
        assert!(!s.healthy);
        assert!(s
            .findings
            .iter()
            .any(|f| f.starts_with("1 series have 3 annuals")
                && f.contains("2 have no IssueID or number")
                && f.contains("series.audit")
                && f.contains("series.want")));
    }

    #[test]
    fn renumbered_series_is_a_note_not_a_finding() {
        let a = audit_of(&[("1", "Downloaded"), ("500", "Downloaded")]);
        let s = status_with(Some(&a));
        assert_eq!(s.audit.as_ref().unwrap().renumbered_or_sparse, 1);
        assert_eq!(s.audit.as_ref().unwrap().gaps, 0);
        assert!(s
            .notes
            .iter()
            .any(|n| n.starts_with("1 series number far past their issue count")));
        assert!(s.healthy);
    }

    fn block(resume: &str) -> BlockedProvider {
        BlockedProvider {
            provider: "Prowlarr (torznab)".into(),
            resume: resume.into(),
            reason: Some("API Limit reached".into()),
        }
    }

    fn with_blocks(blocks: Result<Vec<BlockedProvider>>) -> StatusReport {
        let at = Timestamp::parse_rfc3339("2026-12-08T15:00:00Z").unwrap();
        build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &[],
                config: Ok(ini(&[])),
                audit: None,
                blocks,
            },
            24,
            at,
        )
    }

    #[test]
    fn mylar_resume_parses_as_utc() {
        let t = |s| parse_mylar_resume(s).map(|t| t.to_rfc3339());
        assert_eq!(
            t("2026-12-08 3:04:05 PM"),
            Some("2026-12-08T15:04:05Z".into())
        );
        assert_eq!(
            t("2026-12-08 12:00:00 AM"),
            Some("2026-12-08T00:00:00Z".into())
        );
        assert_eq!(
            t("2026-12-08 12:30:00 PM"),
            Some("2026-12-08T12:30:00Z".into())
        );
        assert_eq!(t("2026-12-08 13:00:00 PM"), None);
        assert_eq!(t("soon"), None);
    }

    #[test]
    fn active_blocks_are_warnings_and_keep_status_healthy() {
        let s = with_blocks(Ok(vec![block("2026-12-08 3:04:05 PM")]));
        assert!(s.healthy && s.findings.is_empty());
        assert_eq!(s.blocked_providers[0].resume, "2026-12-08T15:04:05Z");
        assert_eq!(
            s.notes,
            ["warning: provider Prowlarr (torznab) is blocked until 2026-12-08T15:04:05Z: API Limit reached"]
        );
    }

    #[test]
    fn expired_blocks_are_dropped() {
        let s = with_blocks(Ok(vec![block("2026-12-08 2:59:59 PM")]));
        assert!(s.blocked_providers.is_empty() && s.notes.is_empty());
    }

    #[test]
    fn unparseable_resume_is_kept_raw() {
        let s = with_blocks(Ok(vec![block("tomorrow-ish")]));
        assert_eq!(s.blocked_providers[0].resume, "tomorrow-ish");
    }

    #[test]
    fn blocklist_auth_failure_is_reported_once_via_config_error() {
        let s = build(
            "m",
            Reads {
                series: 0,
                wanted: &Wanted::default(),
                history: &[],
                config: Err(anyhow!("forms login")),
                audit: None,
                blocks: Err(WebUiError::FormsLogin("mylar /blockProviders".into()).into()),
            },
            24,
            now(),
        );
        assert!(s.config_error.is_some());
        assert_eq!(s.blocked_providers_error, None);
    }

    #[test]
    fn blocklist_read_error_never_affects_healthy() {
        let s = with_blocks(Err(anyhow!("mylar /blockProviders: HTTP 500")));
        assert!(s.healthy && s.blocked_providers.is_empty() && s.findings.is_empty());
        assert_eq!(
            s.blocked_providers_error.as_deref(),
            Some("mylar /blockProviders: HTTP 500")
        );
    }
}
