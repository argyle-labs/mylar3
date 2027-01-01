use plugin_toolkit::prelude::*;
use plugin_toolkit::reactor;
use plugin_toolkit::time::Timestamp;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use crate::api::{ConfigIni, Mylar, Snatch};
use crate::issues::{self, Resolved};
use crate::sab::{HistorySlot, Sab};
use crate::status;

pub(crate) const DEFAULT_CATEGORY: &str = "comics";
pub(crate) const DEFAULT_LIMIT: usize = 200;
pub(crate) const MAX_GUARD_LOOKUPS: usize = 50;
const GUARD_CONCURRENCY: usize = 4;
pub(crate) const MAX_LIMIT: usize = 1000;
pub(crate) const RESOLVE_CAP: usize = 50_000;
pub(crate) const DEFAULT_MISSING_AFTER_DAYS: u32 = 14;
const CANDIDATES: usize = 3;

#[orca::object(eq)]
pub(crate) struct SabEntry {
    pub(crate) nzo_id: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) status: Option<String>,
    pub(crate) fail_message: Option<String>,
    pub(crate) storage: Option<String>,
    #[orca(description = "Unix seconds.")]
    pub(crate) completed: Option<i64>,
}

#[orca::object(eq, copy, rename_all = "snake_case")]
pub(crate) enum GrabClass {
    SabCompleted,
    SabFailed,
    SabPending,
    SabMissing,
    NameMismatch,
    NotSab,
}

#[orca::object(eq)]
pub(crate) struct ReconciledSnatch {
    pub(crate) issue_id: String,
    pub(crate) comic_id: Option<String>,
    pub(crate) comic: String,
    pub(crate) issue: String,
    #[orca(description = "Mylar's local time.")]
    pub(crate) snatched_at: String,
    pub(crate) provider: Option<String>,
    #[orca(description = "Mylar's `Hash` column; the SAB nzo_id when Mylar stored one.")]
    pub(crate) nzo_id: Option<String>,
    #[orca(description = "Snatched rows Mylar holds for this issue.")]
    pub(crate) grabs: usize,
    pub(crate) class: GrabClass,
    #[orca(description = "`nzo_id` or `name`.")]
    pub(crate) matched_by: Option<String>,
    #[orca(description = "Matching SAB queue job, else newest matching history entry.")]
    pub(crate) sab: Option<SabEntry>,
    #[orca(description = "SAB queue and history entries matching this issue.")]
    pub(crate) sab_matches: usize,
    #[orca(
        description = "For `name_mismatch`: newest SAB job names for the series that carry no matching issue number."
    )]
    pub(crate) candidates: Vec<String>,
    #[orca(
        description = "Set when the only name match sits outside the configured SAB category; never auto-acted on."
    )]
    pub(crate) review: Option<String>,
}

#[orca::object(eq, default)]
pub(crate) struct ReconcileSummary {
    pub(crate) total: usize,
    pub(crate) sab_completed: usize,
    pub(crate) sab_failed: usize,
    pub(crate) sab_pending: usize,
    pub(crate) sab_missing: usize,
    pub(crate) name_mismatch: usize,
    pub(crate) not_sab: usize,
}

#[orca::object(eq)]
pub struct ReconcileReport {
    pub(crate) name: String,
    pub(crate) threshold_hours: u32,
    #[orca(description = "SAB base URL as Mylar holds it.")]
    pub(crate) sab_host: String,
    pub(crate) sab_category: String,
    #[orca(description = "SAB history entries read, across every category.")]
    pub(crate) sab_history_entries: usize,
    pub(crate) sab_queue_entries: usize,
    #[orca(description = "Counts over every stuck grab, not just this page.")]
    pub(crate) summary: ReconcileSummary,
    pub(crate) offset: usize,
    pub(crate) limit: usize,
    #[orca(description = "Stuck grabs remain past this page.")]
    pub(crate) truncated: bool,
    pub(crate) rows: Vec<ReconciledSnatch>,
}

struct ReconcileInputs {
    sab_host: String,
    category: String,
    history: Vec<Snatch>,
    queue: Vec<HistorySlot>,
    slots: Vec<HistorySlot>,
    series: status::SeriesIssues,
}

async fn fetch(m: &Mylar, stuck_hours: u32) -> Result<ReconcileInputs> {
    let ini = m.config().await?;
    let (host, key, category) = sab_settings(&ini)?;
    let (history, series) =
        status::current_with_series(m, m.history().await?, stuck_hours, Timestamp::now()).await?;
    let sab = Sab::new(host, key);
    let queue = sab.queue().await?;
    let slots = sab.history().await?;
    Ok(ReconcileInputs {
        sab_host: sab.base().to_owned(),
        category,
        history,
        queue,
        slots,
        series,
    })
}

impl ReconcileInputs {
    fn classify(&self, name: &str, stuck_hours: u32, now: Timestamp) -> Classified {
        let sources = Sources {
            sab_host: &self.sab_host,
            category: &self.category,
            history: &self.history,
            queue: &self.queue,
            slots: &self.slots,
        };
        classify_all(name, &sources, stuck_hours, now)
    }
}

impl GrabClass {
    const fn cause(self) -> &'static str {
        match self {
            Self::SabCompleted => "SABnzbd finished the download but Mylar never post-processed it",
            Self::SabFailed => "SABnzbd failed the download",
            Self::SabPending => "SABnzbd is still working on the download",
            Self::SabMissing => "SABnzbd holds no record of the download",
            Self::NameMismatch => "SABnzbd jobs for the series carry no matching issue number",
            Self::NotSab => "the grab went to a client other than SABnzbd",
        }
    }
}

impl ReconcileReport {
    pub(crate) fn findings(&self) -> Vec<plugin_toolkit::contract::diagnostics::Finding> {
        use plugin_toolkit::contract::diagnostics::{Finding, Severity};
        self.rows
            .iter()
            .map(|r| Finding {
                source: "mylar3".into(),
                kind: "mylar3.stuck_grab".into(),
                subject: format!("{}/{}", self.name, r.issue_id),
                severity: if r.class == GrabClass::SabPending {
                    Severity::Info
                } else {
                    Severity::Warn
                },
                cause: format!(
                    "{} #{} stuck at Snatched since {}: {}",
                    r.comic,
                    r.issue,
                    r.snatched_at,
                    r.class.cause()
                ),
                detail: r.review.clone().unwrap_or_default(),
                remediation: Vec::new(),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Sources<'a> {
    pub(crate) sab_host: &'a str,
    pub(crate) category: &'a str,
    pub(crate) history: &'a [Snatch],
    pub(crate) queue: &'a [HistorySlot],
    pub(crate) slots: &'a [HistorySlot],
}

pub(crate) async fn reconcile(
    name: &str,
    m: &Mylar,
    stuck_hours: u32,
    offset: usize,
    limit: usize,
) -> Result<ReconcileReport> {
    let inputs = fetch(m, stuck_hours).await?;
    Ok(inputs
        .classify(name, stuck_hours, Timestamp::now())
        .page(Page { offset, limit }))
}

fn every_stuck(
    cap: usize,
    mut page_fn: impl FnMut(Page) -> ReconcileReport,
) -> Result<(ReconcileSummary, Vec<ReconciledSnatch>)> {
    let first = page_fn(Page {
        offset: 0,
        limit: MAX_LIMIT,
    });
    let summary = first.summary;
    if summary.total > cap {
        bail!(
            "{} stuck grabs exceed the resolve cap of {cap}; resolve refuses to act on a partial set",
            summary.total
        );
    }
    let mut rows = first.rows;
    while rows.len() < summary.total {
        let page = page_fn(Page {
            offset: rows.len(),
            limit: MAX_LIMIT,
        });
        if page.rows.is_empty() {
            bail!(
                "stuck grabs ended at {} of {} reported",
                rows.len(),
                summary.total
            );
        }
        rows.extend(page.rows);
    }
    Ok((summary, rows))
}

#[orca::object(eq)]
pub(crate) struct ResolvedGrab {
    pub(crate) issue_id: String,
    pub(crate) comic: String,
    pub(crate) issue: String,
    pub(crate) class: GrabClass,
    #[orca(
        description = "`fail` (release goes on Mylar's failed list), `post_process` (SAB finished it; run `mylar3.backlog.process` on its folder), `review` (SAB has no record but the grab is not provably dead) or `none`."
    )]
    pub(crate) action: String,
    #[orca(description = "SAB's storage path for a completed download.")]
    pub(crate) storage: Option<String>,
    #[orca(description = "Why a `sab_missing` grab is `review` rather than `fail`.")]
    pub(crate) reason: Option<String>,
    #[orca(
        description = "The fail went through and Mylar re-read the issue as no longer Snatched by that grab."
    )]
    pub(crate) failed: bool,
    pub(crate) error: Option<String>,
}

#[orca::object(eq)]
pub(crate) struct ResolveReport {
    pub(crate) name: String,
    pub(crate) threshold_hours: u32,
    #[orca(description = "`sab_missing` grabs younger than this stay `review`.")]
    pub(crate) missing_after_days: u32,
    pub(crate) summary: ReconcileSummary,
    #[orca(description = "Grabs whose release was failed.")]
    pub(crate) failed: usize,
    #[orca(description = "Grabs that needed a fail which did not go through.")]
    pub(crate) errors: usize,
    pub(crate) rows: Vec<ResolvedGrab>,
    pub(crate) dry_run: bool,
}

pub(crate) struct Missing {
    pub(crate) before: String,
    pub(crate) still_snatched: HashSet<String>,
    pub(crate) unchecked: HashSet<String>,
}

fn missing_reason(r: &ReconciledSnatch, m: &Missing) -> Option<String> {
    if r.snatched_at.is_empty() || r.snatched_at >= m.before {
        return Some(format!(
            "snatched {} is newer than the missing cutoff {}",
            r.snatched_at, m.before
        ));
    }
    if let Some(id) = r.comic_id.as_deref().filter(|id| m.unchecked.contains(*id)) {
        return Some(format!(
            "series {id} was not checked: the missing guard reads at most {MAX_GUARD_LOOKUPS} series per run"
        ));
    }
    if !m.still_snatched.contains(&r.issue_id) {
        return Some("mylar does not show the issue as still Snatched".to_owned());
    }
    None
}

pub(crate) fn actions(rows: &[ReconciledSnatch], missing: Option<&Missing>) -> Vec<ResolvedGrab> {
    rows.iter()
        .map(|r| {
            let mut reason = None;
            let action = match (r.class, missing) {
                (GrabClass::SabFailed | GrabClass::SabCompleted, _) if r.review.is_some() => {
                    reason.clone_from(&r.review);
                    "review"
                }
                (GrabClass::SabFailed, _) => "fail",
                (GrabClass::SabMissing, Some(m)) => {
                    reason = missing_reason(r, m);
                    if reason.is_some() {
                        "review"
                    } else {
                        "fail"
                    }
                }
                (GrabClass::SabCompleted, _) => "post_process",
                _ => "none",
            };
            ResolvedGrab {
                issue_id: r.issue_id.clone(),
                comic: r.comic.clone(),
                issue: r.issue.clone(),
                class: r.class,
                action: action.to_owned(),
                storage: r.sab.as_ref().and_then(|s| s.storage.clone()),
                reason,
                failed: false,
                error: None,
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ResolveOptions {
    pub(crate) stuck_hours: u32,
    pub(crate) include_missing: bool,
    pub(crate) missing_after_days: u32,
    pub(crate) execute: bool,
}

pub(crate) async fn resolve(name: &str, m: &Mylar, opts: ResolveOptions) -> Result<ResolveReport> {
    let ResolveOptions {
        stuck_hours,
        include_missing,
        missing_after_days,
        execute,
    } = opts;
    let inputs = fetch(m, stuck_hours).await?;
    let now = Timestamp::now();
    let classified = inputs.classify(name, stuck_hours, now);
    let (summary, stuck) = every_stuck(RESOLVE_CAP, |page| classified.page(page))?;
    let before = status::earliest_mylar_local_time(
        now.minus(Duration::from_secs(u64::from(missing_after_days) * 86_400)),
    );
    let guard = if include_missing {
        still_snatched(m, &stuck, inputs.series, MAX_GUARD_LOOKUPS, before).await
    } else {
        Missing {
            before,
            still_snatched: HashSet::new(),
            unchecked: HashSet::new(),
        }
    };
    let mut rows = actions(&stuck, include_missing.then_some(&guard));
    if execute {
        for row in rows.iter_mut().filter(|r| r.action == "fail") {
            let target = Resolved {
                issue_id: row.issue_id.clone(),
                comic_id: None,
                series_name: None,
                number: None,
                status: None,
                annual: false,
                story_arc: None,
            };
            match issues::fail(name, m, target).await {
                Ok(_) => row.failed = true,
                Err(e) => row.error = Some(format!("{e:#}")),
            }
        }
    }
    Ok(ResolveReport {
        name: name.to_owned(),
        threshold_hours: stuck_hours,
        missing_after_days,
        summary,
        failed: rows.iter().filter(|r| r.failed).count(),
        errors: rows.iter().filter(|r| r.error.is_some()).count(),
        rows,
        dry_run: !execute,
    })
}

async fn still_snatched(
    m: &Mylar,
    rows: &[ReconciledSnatch],
    mut known: status::SeriesIssues,
    cap: usize,
    before: String,
) -> Missing {
    let comics: BTreeSet<&str> = rows
        .iter()
        .filter(|r| r.class == GrabClass::SabMissing)
        .filter_map(|r| r.comic_id.as_deref())
        .collect();
    let mut unread: Vec<&str> = comics
        .iter()
        .copied()
        .filter(|id| !known.contains_key(*id))
        .collect();
    let unchecked = unread.split_off(cap.min(unread.len()));
    for chunk in unread.chunks(GUARD_CONCURRENCY) {
        let read = reactor::join_all(chunk.iter().map(|id| m.comic(id))).await;
        for (id, c) in chunk.iter().zip(read) {
            if let Ok(c) = c {
                known.insert(
                    id.to_string(),
                    c.issues.into_iter().chain(c.annuals).collect(),
                );
            }
        }
    }
    let still_snatched = comics
        .iter()
        .filter_map(|id| known.remove(*id))
        .flatten()
        .filter(|i| i.status.as_deref() == Some("Snatched"))
        .filter_map(|i| i.id)
        .collect();
    Missing {
        before,
        still_snatched,
        unchecked: unchecked.into_iter().map(str::to_owned).collect(),
    }
}

fn sab_settings(ini: &ConfigIni) -> Result<(&str, &str, String)> {
    let host = ini
        .get("sab_host")
        .ok_or_else(|| anyhow!("mylar has no sab_host set"))?;
    let key = ini
        .get("sab_apikey")
        .ok_or_else(|| anyhow!("mylar has no sab_apikey set"))?;
    let category = ini
        .get("sab_category")
        .unwrap_or(DEFAULT_CATEGORY)
        .to_owned();
    Ok((host, key, category))
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Page {
    pub(crate) offset: usize,
    pub(crate) limit: usize,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            offset: 0,
            limit: DEFAULT_LIMIT,
        }
    }
}

pub(crate) struct Classified {
    name: String,
    threshold_hours: u32,
    sab_host: String,
    sab_category: String,
    sab_history_entries: usize,
    sab_queue_entries: usize,
    summary: ReconcileSummary,
    rows: Vec<ReconciledSnatch>,
}

impl Classified {
    pub(crate) fn page(&self, page: Page) -> ReconcileReport {
        let limit = page.limit.clamp(1, MAX_LIMIT);
        let rows: Vec<ReconciledSnatch> = self
            .rows
            .iter()
            .skip(page.offset)
            .take(limit)
            .cloned()
            .collect();
        let truncated = page.offset + rows.len() < self.summary.total;
        ReconcileReport {
            name: self.name.clone(),
            threshold_hours: self.threshold_hours,
            sab_host: self.sab_host.clone(),
            sab_category: self.sab_category.clone(),
            sab_history_entries: self.sab_history_entries,
            sab_queue_entries: self.sab_queue_entries,
            summary: self.summary.clone(),
            offset: page.offset,
            limit,
            truncated,
            rows,
        }
    }
}

struct SlotIndex<'a> {
    named: Vec<(Vec<String>, &'a HistorySlot)>,
    by_token: HashMap<String, Vec<usize>>,
    by_nzo: HashMap<&'a str, Vec<usize>>,
}

impl<'a> SlotIndex<'a> {
    fn new(queue: &'a [HistorySlot], slots: &'a [HistorySlot]) -> Self {
        let named: Vec<(Vec<String>, &HistorySlot)> = queue
            .iter()
            .chain(slots)
            .map(|s| (tokens(slot_name(s)), s))
            .collect();
        let mut by_token: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_nzo: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, (t, slot)) in named.iter().enumerate() {
            if let Some(id) = slot.nzo_id.as_deref() {
                by_nzo.entry(id).or_default().push(i);
            }
            for tok in t {
                let list = by_token.entry(tok.clone()).or_default();
                if list.last() != Some(&i) {
                    list.push(i);
                }
            }
        }
        SlotIndex {
            named,
            by_token,
            by_nzo,
        }
    }

    fn by_nzo(&self, id: &str) -> Vec<&'a HistorySlot> {
        self.by_nzo
            .get(id)
            .map(|ids| {
                ids.iter()
                    .filter_map(|&i| self.named.get(i))
                    .map(|n| n.1)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn series(&self, comic: &[String]) -> Vec<&(Vec<String>, &'a HistorySlot)> {
        let Some(rarest) = comic
            .iter()
            .map(|c| self.by_token.get(c).map_or(&[][..], Vec::as_slice))
            .min_by_key(|ids| ids.len())
        else {
            return Vec::new();
        };
        rarest
            .iter()
            .filter_map(|&i| self.named.get(i))
            .filter(|(t, _)| comic.iter().all(|c| t.contains(c)))
            .collect()
    }
}

pub(crate) fn classify_all(
    name: &str,
    sources: &Sources<'_>,
    stuck_hours: u32,
    now: Timestamp,
) -> Classified {
    let Sources {
        sab_host,
        category,
        history,
        queue,
        slots,
    } = *sources;
    let (stuck, grabs) = status::stuck_snatches(history, stuck_hours, now);
    let index = SlotIndex::new(queue, slots);
    let mut summary = ReconcileSummary::default();
    let rows: Vec<ReconciledSnatch> = stuck
        .into_iter()
        .map(|s| {
            let id = s.issue_id.as_deref().unwrap_or_default();
            let row = classify(
                s,
                grabs.get(id).copied().unwrap_or_default(),
                &index,
                category,
            );
            summary.total += 1;
            match row.class {
                GrabClass::SabCompleted => summary.sab_completed += 1,
                GrabClass::SabFailed => summary.sab_failed += 1,
                GrabClass::SabPending => summary.sab_pending += 1,
                GrabClass::NameMismatch => summary.name_mismatch += 1,
                GrabClass::NotSab => summary.not_sab += 1,
                GrabClass::SabMissing => summary.sab_missing += 1,
            }
            row
        })
        .collect();
    Classified {
        name: name.to_owned(),
        threshold_hours: stuck_hours,
        sab_host: sab_host.to_owned(),
        sab_category: category.to_owned(),
        sab_history_entries: slots.len(),
        sab_queue_entries: queue.len(),
        summary,
        rows,
    }
}

fn slot_name(s: &HistorySlot) -> &str {
    s.name
        .as_deref()
        .or(s.nzb_name.as_deref())
        .unwrap_or_default()
}

fn not_sab_grab(provider: Option<&str>) -> bool {
    provider.is_some_and(|p| {
        let p = p.trim();
        let p = p.strip_suffix("[RSS]").unwrap_or(p).trim_end();
        p.ends_with("(torznab)")
            || p == "DDL"
            || p.starts_with("DDL(")
            || matches!(p, "32P" | "WWT" | "DEM")
    })
}

fn classify(s: &Snatch, grabs: usize, index: &SlotIndex<'_>, category: &str) -> ReconciledSnatch {
    let nzo_id = s
        .hash
        .clone()
        .filter(|h| !h.trim().is_empty() && h != "None");
    let comic = s.comic_name.clone().unwrap_or_default();
    let issue = s.issue_number.clone().unwrap_or_default();
    if not_sab_grab(s.provider.as_deref()) {
        return ReconciledSnatch {
            issue_id: s.issue_id.clone().unwrap_or_default(),
            comic_id: s.comic_id.clone(),
            comic,
            issue,
            snatched_at: s.date_added.clone().unwrap_or_default(),
            provider: s.provider.clone(),
            nzo_id,
            grabs,
            class: GrabClass::NotSab,
            matched_by: None,
            sab: None,
            sab_matches: 0,
            candidates: Vec::new(),
            review: None,
        };
    }
    let comic_tokens = series_tokens(&comic);
    let by_id: Vec<&HistorySlot> = nzo_id
        .as_deref()
        .map(|id| index.by_nzo(id))
        .unwrap_or_default();
    let series = index.series(&comic_tokens);
    let named: Vec<&HistorySlot> = series
        .iter()
        .filter(|(t, _)| issue_matches(&issue, t) && same_series(&comic_tokens, &issue, t))
        .map(|(_, slot)| *slot)
        .collect();
    let (by_name, review) = name_matches(named, category, !by_id.is_empty());
    let (matched_by, matches) = if !by_id.is_empty() {
        (Some("nzo_id".to_owned()), by_id)
    } else if !by_name.is_empty() {
        (Some("name".to_owned()), by_name)
    } else {
        (None, Vec::new())
    };
    let newest = matches
        .iter()
        .max_by_key(|slot| (slot.completed.is_none(), slot.completed))
        .copied();
    let class = match newest.map(|slot| slot.status.as_deref().unwrap_or_default()) {
        Some("Completed") => GrabClass::SabCompleted,
        Some("Failed") => GrabClass::SabFailed,
        Some(_) => GrabClass::SabPending,
        None if series.is_empty() => GrabClass::SabMissing,
        None => GrabClass::NameMismatch,
    };
    let mut candidates: Vec<&HistorySlot> = if newest.is_none() {
        series.iter().map(|(_, slot)| *slot).collect()
    } else {
        Vec::new()
    };
    candidates.sort_by_key(|slot| std::cmp::Reverse(slot.completed));
    ReconciledSnatch {
        issue_id: s.issue_id.clone().unwrap_or_default(),
        comic_id: s.comic_id.clone(),
        comic,
        issue,
        snatched_at: s.date_added.clone().unwrap_or_default(),
        provider: s.provider.clone(),
        nzo_id,
        grabs,
        class,
        matched_by,
        sab: newest.map(sab_entry),
        sab_matches: matches.len(),
        candidates: candidates
            .into_iter()
            .take(CANDIDATES)
            .map(|slot| slot_name(slot).to_owned())
            .collect(),
        review,
    }
}

fn name_matches<'a>(
    named: Vec<&'a HistorySlot>,
    category: &str,
    matched_by_id: bool,
) -> (Vec<&'a HistorySlot>, Option<String>) {
    let live = named.iter().any(|slot| slot.completed.is_none());
    let (in_category, elsewhere): (Vec<&HistorySlot>, Vec<&HistorySlot>) =
        named.into_iter().partition(|slot| {
            slot.category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(category))
        });
    let review = (in_category.is_empty() && !matched_by_id && !live)
        .then(|| {
            elsewhere
                .first()
                .map(|slot| slot.category.clone().unwrap_or_default())
        })
        .flatten()
        .map(|c| format!("matched a job in category {c}"));
    let by_name = if in_category.is_empty() || live {
        in_category.into_iter().chain(elsewhere).collect()
    } else {
        in_category
    };
    (by_name, review)
}

fn sab_entry(slot: &HistorySlot) -> SabEntry {
    SabEntry {
        nzo_id: slot.nzo_id.clone(),
        name: Some(slot_name(slot).to_owned()),
        status: slot.status.clone(),
        fail_message: slot.fail_message.clone().filter(|m| !m.is_empty()),
        storage: slot.storage.clone().filter(|p| !p.is_empty()),
        completed: slot.completed,
    }
}

pub(crate) fn tokens(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

fn series_tokens(comic: &str) -> Vec<String> {
    tokens(comic)
        .into_iter()
        .filter(|t| !matches!(t.as_str(), "the" | "a" | "an" | "and" | "of"))
        .collect()
}

fn same_series(comic: &[String], issue: &str, name: &[String]) -> bool {
    let issue_words: Vec<String> = issue.split_whitespace().flat_map(tokens).collect();
    let is_volume = |t: &str| {
        t.strip_prefix('v')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let job: HashSet<&str> = name
        .iter()
        .take_while(|t| !t.starts_with(|c: char| c.is_ascii_digit()))
        .map(String::as_str)
        .filter(|t| {
            !matches!(*t, "the" | "a" | "an" | "and" | "of")
                && !is_volume(t)
                && !issue_words.iter().any(|w| w == t)
        })
        .collect();
    job == comic.iter().map(String::as_str).collect()
}

fn issue_number(t: &str) -> &str {
    match t.trim_start_matches('0') {
        "" => "0",
        n => n,
    }
}

fn issue_matches(issue: &str, name: &[String]) -> bool {
    let mut words: Vec<&str> = issue.split_whitespace().collect();
    let Some(number) = words.pop() else {
        return false;
    };
    let parts = tokens(number);
    let Some(whole) = parts.first() else {
        return false;
    };
    words
        .iter()
        .flat_map(|w| tokens(w))
        .all(|w| name.contains(&w))
        && name.windows(parts.len()).any(|w| {
            w.split_first().is_some_and(|(first, rest)| {
                first.starts_with(|c: char| c.is_ascii_digit())
                    && issue_number(first) == issue_number(whole)
                    && rest == parts.get(1..).unwrap_or_default()
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRY: ResolveOptions = ResolveOptions {
        stuck_hours: 24,
        include_missing: false,
        missing_after_days: DEFAULT_MISSING_AFTER_DAYS,
        execute: false,
    };

    fn sources<'a>(
        sab_host: &'a str,
        category: &'a str,
        history: &'a [Snatch],
        queue: &'a [HistorySlot],
        slots: &'a [HistorySlot],
    ) -> Sources<'a> {
        Sources {
            sab_host,
            category,
            history,
            queue,
            slots,
        }
    }
    use crate::api::IssueState;
    use crate::mock::matchers::{method, path, query_param};
    use crate::mock::{Mock, MockServer, ResponseTemplate};
    use plugin_toolkit::serde_json;
    use std::time::Duration;

    fn snatch(id: &str, comic: &str, issue: &str, at: &str, hash: Option<&str>) -> Snatch {
        Snatch {
            issue_id: Some(id.into()),
            comic_name: Some(comic.into()),
            issue_number: Some(issue.into()),
            date_added: Some(at.into()),
            status: Some("Snatched".into()),
            provider: Some("NZBgeek".into()),
            hash: hash.map(str::to_owned),
            comic_id: None,
        }
    }

    fn slot(id: &str, name: &str, status: &str, completed: i64) -> HistorySlot {
        HistorySlot {
            nzo_id: Some(id.into()),
            name: Some(name.into()),
            status: Some(status.into()),
            fail_message: (status == "Failed").then(|| "Download failed".into()),
            storage: (status == "Completed").then(|| format!("/downloads/completed/comics/{name}")),
            completed: Some(completed),
            category: Some("comics".into()),
            ..Default::default()
        }
    }

    fn in_cat(category: &str, s: HistorySlot) -> HistorySlot {
        HistorySlot {
            category: Some(category.into()),
            ..s
        }
    }

    fn now() -> Timestamp {
        Timestamp::now()
    }

    fn old() -> String {
        now()
            .minus(Duration::from_hours(72))
            .to_rfc3339()
            .replacen('T', " ", 1)
            .get(..19)
            .unwrap()
            .to_owned()
    }

    fn guard() -> Missing {
        Missing {
            before: now()
                .to_rfc3339()
                .replacen('T', " ", 1)
                .get(..19)
                .unwrap()
                .to_owned(),
            still_snatched: ["5".to_owned()].into(),
            unchecked: HashSet::new(),
        }
    }

    fn missing_row() -> ReconciledSnatch {
        let r = classify_all(
            "m",
            &sources(
                "h",
                "comics",
                &[snatch("5", "Monstress", "7", &old(), None)],
                &[],
                &[],
            ),
            24,
            now(),
        )
        .page(Page::default());
        r.rows[0].clone()
    }

    #[test]
    fn queued_job_is_pending_not_missing() {
        let at = old();
        let history = vec![snatch("5", "Monstress", "7", &at, None)];
        let queue = vec![HistorySlot {
            nzo_id: Some("q".into()),
            nzb_name: Some("Monstress 007 (2016)".into()),
            status: Some("Downloading".into()),
            ..Default::default()
        }];
        let slots = vec![slot("a", "Monstress 007 (2016)", "Failed", 10)];
        let r = classify_all(
            "m",
            &sources("h", "comics", &history, &queue, &slots),
            24,
            now(),
        )
        .page(Page::default());
        assert_eq!(r.rows[0].class, GrabClass::SabPending);
        assert_eq!(r.sab_queue_entries, 1);
        assert_eq!(actions(&r.rows, Some(&guard()))[0].action, "none");
    }

    #[test]
    fn young_missing_grab_is_review() {
        let row = missing_row();
        let g = Missing {
            before: old(),
            ..guard()
        };
        let a = &actions(&[row], Some(&g))[0];
        assert_eq!(a.action, "review");
        assert!(a.reason.as_deref().unwrap().contains("newer"), "{a:?}");
    }

    #[test]
    fn missing_grab_mylar_moved_on_is_review() {
        let row = missing_row();
        let g = Missing {
            still_snatched: HashSet::new(),
            ..guard()
        };
        let a = &actions(std::slice::from_ref(&row), Some(&g))[0];
        assert_eq!(a.action, "review");
        assert!(a.reason.as_deref().unwrap().contains("Snatched"), "{a:?}");
        let a = &actions(&[row], Some(&guard()))[0];
        assert_eq!((a.action.as_str(), a.reason.as_deref()), ("fail", None));
    }

    #[test]
    fn resolve_checks_mylar_issue_status_before_failing_missing() {
        crate::mock::run(async {
            let mylar = MockServer::start();
            let sab = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/getConfig"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "aaData": [["sab_host", sab.uri()], ["sab_apikey", "SABKEY"]]
                })))
                .mount(&mylar);
            let fillers = status::MAX_SERIES_LOOKUPS - 1;
            let snatch = |issue: &str, comic: &str, date: &str| {
                serde_json::json!({"IssueID": issue, "ComicID": comic, "ComicName": "Saga",
                                   "Issue_Number": issue, "DateAdded": date, "Status": "Snatched"})
            };
            let mut history: Vec<_> = (0..fillers)
                .map(|i| snatch(&format!("f{i}"), &format!("f{i}"), "2019-01-01 00:00:00"))
                .collect();
            history.push(snatch("1", "c", "2019-01-01 00:00:00"));
            history.push(snatch("2", "late", "2020-01-01 00:00:00"));
            history.push(snatch("3", "late", "2020-01-01 00:00:00"));
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "getHistory"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"success": true, "data": history})),
                )
                .mount(&mylar);
            let comics = (0..fillers)
                .map(|i| (format!("f{i}"), serde_json::json!([{"id": format!("f{i}"), "status": "Snatched"}])))
                .chain([
                    ("c".to_owned(), serde_json::json!([{"id": "1", "status": "Snatched"}])),
                    (
                        "late".to_owned(),
                        serde_json::json!([{"id": "2", "status": "Downloaded"}, {"id": "3", "status": "Snatched"}]),
                    ),
                ]);
            for (id, issues) in comics {
                Mock::given(method("GET"))
                    .and(path("/api"))
                    .and(query_param("cmd", "getComic"))
                    .and(query_param("id", id.as_str()))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "success": true,
                        "data": {"comic": [], "issues": issues, "annuals": []}
                    })))
                    .mount(&mylar);
            }
            for mode in ["queue", "history"] {
                Mock::given(method("GET"))
                    .and(path("/api"))
                    .and(query_param("mode", mode))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        mode: {"noofslots": 0, "slots": []}
                    })))
                    .mount(&sab);
            }
            let m = Mylar::new(&mylar.uri(), "KEY", None);
            let r = resolve(
                "m",
                &m,
                ResolveOptions {
                    include_missing: true,
                    ..DRY
                },
            )
            .await
            .unwrap();
            assert_eq!(r.summary.sab_missing, fillers + 3);
            let row = |id: &str| r.rows.iter().find(|g| g.issue_id == id).unwrap();
            assert_eq!(row("1").action, "fail");
            assert_eq!(row("3").action, "fail");
            assert_eq!(row("2").action, "review");
            assert_eq!(comic_reads(&mylar, "c"), 1);
            assert_eq!(comic_reads(&mylar, "late"), 1);
            let r = resolve("m", &m, DRY).await.unwrap();
            assert!(r.rows.iter().all(|g| g.action == "none"));
        });
    }

    fn missing_in(issue: &str, comic: &str) -> ReconciledSnatch {
        ReconciledSnatch {
            issue_id: issue.into(),
            comic_id: Some(comic.into()),
            ..missing_row()
        }
    }

    fn comic_reads(server: &MockServer, id: &str) -> usize {
        server
            .received_requests()
            .iter()
            .filter(|r| {
                let q: Vec<_> = r.url.query_pairs().collect();
                q.iter().any(|(k, v)| k == "cmd" && v == "getComic")
                    && q.iter().any(|(k, v)| k == "id" && v == id)
            })
            .count()
    }

    fn mylar_history(server: &MockServer, data: &impl Serialize) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getHistory"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"success": true, "data": data})),
            )
            .mount(server);
    }

    fn sab_empty_queue(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "queue"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"queue": {"noofslots": 0, "slots": []}})),
            )
            .mount(server);
    }

    fn mount_comic(server: &MockServer, id: &str, issue: &str) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getComic"))
            .and(query_param("id", id))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": true,
                "data": {"comic": [], "issues": [{"id": issue, "status": "Snatched"}], "annuals": []}
            })))
            .mount(server);
    }

    #[test]
    fn guard_reuses_series_already_read() {
        crate::mock::run(async {
            let mylar = MockServer::start();
            mount_comic(&mylar, "a", "1");
            mount_comic(&mylar, "b", "2");
            let m = Mylar::new(&mylar.uri(), "KEY", None);
            let known: status::SeriesIssues = [(
                "a".to_owned(),
                vec![IssueState {
                    id: Some("1".into()),
                    number: None,
                    status: Some("Snatched".into()),
                }],
            )]
            .into();
            let rows = [
                missing_in("1", "a"),
                missing_in("2", "b"),
                missing_in("3", "b"),
            ];
            let g = still_snatched(&m, &rows, known, MAX_GUARD_LOOKUPS, String::new()).await;
            assert_eq!(g.still_snatched, ["1".to_owned(), "2".to_owned()].into());
            assert!(g.unchecked.is_empty());
            assert_eq!(comic_reads(&mylar, "a"), 0);
            assert_eq!(comic_reads(&mylar, "b"), 1);
        });
    }

    #[test]
    fn guard_past_its_lookup_cap_is_review() {
        crate::mock::run(async {
            let mylar = MockServer::start();
            mount_comic(&mylar, "a", "1");
            mount_comic(&mylar, "b", "2");
            let m = Mylar::new(&mylar.uri(), "KEY", None);
            let rows = [missing_in("1", "a"), missing_in("2", "b")];
            let g = still_snatched(&m, &rows, status::SeriesIssues::new(), 1, guard().before).await;
            assert_eq!(g.unchecked, ["b".to_owned()].into());
            assert_eq!(comic_reads(&mylar, "b"), 0);
            let a = actions(&rows, Some(&g));
            assert_eq!(a[0].action, "fail");
            assert_eq!(a[1].action, "review");
            assert!(a[1].reason.as_deref().unwrap().contains("was not checked"));
        });
    }

    #[test]
    fn tokens_split_on_punctuation() {
        assert_eq!(
            tokens("The.Defenders.v1.152.[Digital]"),
            ["the", "defenders", "v1", "152", "digital"]
        );
    }

    #[test]
    fn issue_numbers_ignore_zero_padding() {
        assert!(issue_matches("1", &tokens("Saga 001 (2012)")));
        assert!(!issue_matches("10", &tokens("Saga 001 (2012)")));
        assert!(issue_matches("Annual 2", &tokens("Saga Annual 02 (2014)")));
        assert!(!issue_matches("Annual 2", &tokens("Saga 02 (2014)")));
        assert!(issue_matches("0", &tokens("Saga 000")));
        assert!(issue_matches(
            "152",
            &tokens("The.Defenders.v1.152.1986.Digital")
        ));
        assert!(issue_matches("1.5", &tokens("Saga.001.5.2012")));
        assert!(!issue_matches("1.5", &tokens("Saga.001.2012")));
    }

    #[test]
    fn classifies_each_row() {
        let at = old();
        let history = vec![
            snatch("1", "Saga", "1", &at, None),
            snatch("2", "Saga", "2", &at, None),
            snatch("2", "Saga", "2", &at, None),
            snatch(
                "3",
                "The Wicked + The Divine",
                "4",
                &at,
                Some("SABnzbd_nzo_x"),
            ),
            snatch("4", "Saga", "3", &at, None),
            snatch("5", "Monstress", "7", &at, None),
            snatch("6", "Saga", "5", &at, None),
        ];
        let slots = vec![
            slot("a", "Saga 001 (2012) (Digital)", "Completed", 10),
            slot("b", "Saga 002 (2012)", "Failed", 11),
            slot("c", "Saga 002 (2012) (Digital)", "Failed", 12),
            slot("SABnzbd_nzo_x", "WicDiv.04.nzb", "Completed", 13),
            slot("d", "Saga 005", "Extracting", 14),
        ];
        let r = classify_all(
            "m",
            &sources("http://sab", "comics", &history, &[], &slots),
            24,
            now(),
        )
        .page(Page::default());
        let by_id = |id: &str| r.rows.iter().find(|r| r.issue_id == id).unwrap();
        assert_eq!(by_id("1").class, GrabClass::SabCompleted);
        assert_eq!(
            by_id("1").sab.as_ref().unwrap().storage.as_deref(),
            Some("/downloads/completed/comics/Saga 001 (2012) (Digital)")
        );
        let two = by_id("2");
        assert_eq!(two.class, GrabClass::SabFailed);
        assert_eq!((two.grabs, two.sab_matches), (2, 2));
        assert_eq!(two.sab.as_ref().unwrap().nzo_id.as_deref(), Some("c"));
        assert_eq!(
            two.sab.as_ref().unwrap().fail_message.as_deref(),
            Some("Download failed")
        );
        assert_eq!(by_id("3").matched_by.as_deref(), Some("nzo_id"));
        assert_eq!(by_id("3").class, GrabClass::SabCompleted);
        let four = by_id("4");
        assert_eq!(four.class, GrabClass::NameMismatch);
        assert_eq!(four.candidates[0], "Saga 005");
        assert_eq!(by_id("5").class, GrabClass::SabMissing);
        assert_eq!(by_id("6").class, GrabClass::SabPending);
        assert_eq!(
            r.summary,
            ReconcileSummary {
                total: 6,
                sab_completed: 2,
                sab_failed: 1,
                sab_pending: 1,
                sab_missing: 1,
                name_mismatch: 1,
                not_sab: 0,
            }
        );
    }

    #[test]
    fn torrent_and_ddl_grabs_are_not_sab() {
        let at = old();
        let torrent = |id: &str, issue: &str, provider: &str| Snatch {
            provider: Some(provider.into()),
            ..snatch(id, "Saga", issue, &at, Some("ABCDEF0123"))
        };
        let history = vec![
            torrent("1", "1", "The Pirate Bay (torznab)"),
            torrent("2", "2", "DEM"),
            snatch("3", "Saga", "3", &at, None),
            torrent("4", "4", "Prowlarr (torznab) [RSS]"),
            torrent("5", "5", "DEM [RSS]"),
            torrent("6", "6", "DDL(GetComics)"),
            torrent("7", "7", "DDL(External)"),
            torrent("8", "8", "NZBgeek (newznab) [RSS]"),
            torrent("9", "9", "DDLnzb (newznab)"),
        ];
        let slots = vec![slot("a", "Saga 001 (2012) (Digital)", "Completed", 10)];
        let r = classify_all(
            "m",
            &sources("http://sab", "comics", &history, &[], &slots),
            24,
            now(),
        )
        .page(Page::default());
        let by_id = |id: &str| r.rows.iter().find(|r| r.issue_id == id).unwrap();
        for id in ["1", "2", "4", "5", "6", "7"] {
            let row = by_id(id);
            assert_eq!(row.class, GrabClass::NotSab);
            assert!(row.sab.is_none() && row.matched_by.is_none() && row.candidates.is_empty());
        }
        assert_eq!(by_id("3").class, GrabClass::NameMismatch);
        assert_eq!(by_id("8").class, GrabClass::NameMismatch);
        assert_eq!(by_id("9").class, GrabClass::NameMismatch);
        assert_eq!(r.summary.not_sab, 6);
        assert_eq!(
            serde_json::to_value(GrabClass::NotSab).unwrap(),
            serde_json::json!("not_sab")
        );
        assert!(actions(&r.rows, Some(&guard()))
            .iter()
            .filter(|g| g.class == GrabClass::NotSab)
            .all(|g| g.action == "none"));
    }

    #[test]
    fn recent_snatches_are_skipped() {
        let fresh = now()
            .to_rfc3339()
            .replacen('T', " ", 1)
            .get(..19)
            .unwrap()
            .to_owned();
        let r = classify_all(
            "m",
            &sources(
                "h",
                "comics",
                &[snatch("1", "Saga", "1", &fresh, None)],
                &[],
                &[],
            ),
            24,
            now(),
        )
        .page(Page::default());
        assert!(r.rows.is_empty());
    }

    #[test]
    fn reconcile_reads_sab_through_mylars_config() {
        crate::mock::run(async {
            let mylar = MockServer::start();
            let sab = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/getConfig"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "aaData": [["sab_host", sab.uri()], ["sab_apikey", "SABKEY"], ["sab_category", "comics"]]
                })))
                .mount(&mylar);
            mylar_history(
                &mylar,
                &serde_json::json!([{"IssueID": "1", "ComicName": "Saga", "Issue_Number": "1",
                              "DateAdded": old(), "Status": "Snatched", "Provider": "NZBgeek",
                              "Hash": null}]),
            );
            sab_empty_queue(&sab);
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("mode", "history"))
                .and(query_param("apikey", "SABKEY"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "history": {"noofslots": 1, "slots": [
                        {"nzo_id": "a", "name": "Saga 001", "status": "Failed",
                         "fail_message": "Unpacking failed", "storage": "", "completed": 5}
                    ]}
                })))
                .mount(&sab);
            let m = Mylar::new(&mylar.uri(), "KEY", None);
            let r = reconcile("m", &m, 24, 0, DEFAULT_LIMIT).await.unwrap();
            assert_eq!(r.summary.sab_failed, 1);
            assert_eq!(
                r.rows[0].sab.as_ref().unwrap().fail_message.as_deref(),
                Some("Unpacking failed")
            );
            assert!(r.rows[0].sab.as_ref().unwrap().storage.is_none());
            let out = serde_json::to_string(&r).unwrap();
            assert!(!out.contains("SABKEY"), "{out}");
        });
    }

    #[test]
    fn looser_series_name_is_review_not_fail() {
        let at = old();
        let history = vec![
            snatch("1", "Batman", "1", &at, None),
            snatch("2", "Defenders", "152", &at, None),
        ];
        let slots = vec![
            slot("a", "Batman Beyond 001 (2016)", "Failed", 10),
            slot("b", "The.Defenders.v1.152.1986.Digital", "Failed", 11),
        ];
        let r = classify_all(
            "m",
            &sources("h", "comics", &history, &[], &slots),
            24,
            now(),
        )
        .page(Page::default());
        let row = |id: &str| r.rows.iter().find(|r| r.issue_id == id).unwrap();
        assert_eq!(row("1").class, GrabClass::NameMismatch);
        assert!(row("1").matched_by.is_none());
        assert_eq!(row("2").class, GrabClass::SabFailed);
        let rows = actions(&r.rows, Some(&guard()));
        let batman = rows.iter().find(|r| r.issue_id == "1").unwrap();
        assert_eq!(batman.action, "none");
    }

    #[test]
    fn name_match_in_another_category_is_review_not_fail() {
        let at = old();
        let history = vec![snatch("1", "Saga", "1", &at, None)];
        let slots = vec![in_cat("tv", slot("a", "Saga 001", "Failed", 10))];
        let r = classify_all(
            "m",
            &sources("h", "comics", &history, &[], &slots),
            24,
            now(),
        )
        .page(Page::default());
        assert_eq!(r.rows[0].class, GrabClass::SabFailed);
        let rows = actions(&r.rows, Some(&guard()));
        assert_eq!(rows[0].action, "review");
        assert_eq!(
            rows[0].reason.as_deref(),
            Some("matched a job in category tv")
        );
    }

    #[test]
    fn name_match_in_sab_category_fails() {
        let at = old();
        let history = vec![snatch("1", "Saga", "1", &at, None)];
        let slots = vec![
            in_cat("tv", slot("b", "Saga 001", "Completed", 20)),
            slot("a", "Saga 001", "Failed", 10),
        ];
        let r = classify_all(
            "m",
            &sources("h", "comics", &history, &[], &slots),
            24,
            now(),
        )
        .page(Page::default());
        assert_eq!(r.rows[0].class, GrabClass::SabFailed);
        assert!(r.rows[0].review.is_none());
        assert_eq!(actions(&r.rows, Some(&guard()))[0].action, "fail");
    }

    #[test]
    fn nzo_id_match_in_another_category_fails() {
        let at = old();
        let history = vec![snatch("1", "Saga", "1", &at, Some("x"))];
        let slots = vec![in_cat("tv", slot("x", "Saga 001", "Failed", 10))];
        let r = classify_all(
            "m",
            &sources("h", "comics", &history, &[], &slots),
            24,
            now(),
        )
        .page(Page::default());
        assert_eq!(r.rows[0].matched_by.as_deref(), Some("nzo_id"));
        assert!(r.rows[0].review.is_none());
        assert_eq!(actions(&r.rows, Some(&guard()))[0].action, "fail");
    }

    #[test]
    fn match_in_another_category_is_not_missing() {
        let at = old();
        let history = vec![snatch("5", "Monstress", "7", &at, None)];
        let slots = vec![in_cat("books", slot("a", "Monstress 007", "Failed", 10))];
        let r = classify_all(
            "m",
            &sources("h", "comics", &history, &[], &slots),
            24,
            now(),
        )
        .page(Page::default());
        assert_ne!(r.rows[0].class, GrabClass::SabMissing);
        assert_eq!(r.summary.sab_missing, 0);
        assert_ne!(actions(&r.rows, Some(&guard()))[0].action, "fail");
    }

    #[test]
    fn actions_fail_only_dead_grabs() {
        let at = old();
        let history = vec![
            snatch("1", "Saga", "1", &at, None),
            snatch("2", "Saga", "2", &at, None),
            snatch("5", "Monstress", "7", &at, None),
            snatch("6", "Saga", "5", &at, None),
        ];
        let slots = vec![
            slot("a", "Saga 001", "Completed", 10),
            slot("b", "Saga 002", "Failed", 11),
            slot("d", "Saga 005", "Extracting", 14),
        ];
        let r = classify_all(
            "m",
            &sources("h", "comics", &history, &[], &slots),
            24,
            now(),
        )
        .page(Page::default());
        let of = |rows: &[ResolvedGrab], id: &str| {
            rows.iter()
                .find(|r| r.issue_id == id)
                .unwrap()
                .action
                .clone()
        };
        let rows = actions(&r.rows, None);
        assert_eq!(of(&rows, "1"), "post_process");
        assert_eq!(of(&rows, "2"), "fail");
        assert_eq!(of(&rows, "5"), "none");
        assert_eq!(of(&rows, "6"), "none");
        assert_eq!(
            rows.iter()
                .find(|r| r.issue_id == "1")
                .unwrap()
                .storage
                .as_deref(),
            Some("/downloads/completed/comics/Saga 001")
        );
        assert_eq!(of(&actions(&r.rows, Some(&guard())), "5"), "fail");
    }

    #[test]
    fn resolve_dry_run_writes_nothing_and_execute_reports_errors() {
        crate::mock::run(async {
            let mylar = MockServer::start();
            let sab = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/getConfig"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "aaData": [["sab_host", sab.uri()], ["sab_apikey", "SABKEY"],
                               ["sab_category", "comics"], ["failed_download_handling", "False"]]
                })))
                .mount(&mylar);
            mylar_history(
                &mylar,
                &serde_json::json!([{"IssueID": "1", "ComicName": "Saga", "Issue_Number": "1",
                              "DateAdded": old(), "Status": "Snatched"}]),
            );
            sab_empty_queue(&sab);
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("mode", "history"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "history": {"noofslots": 1, "slots": [
                        {"nzo_id": "a", "name": "Saga 001", "status": "Failed", "completed": 5, "category": "comics"}
                    ]}
                })))
                .mount(&sab);
            let m = Mylar::new(&mylar.uri(), "KEY", None);
            let r = resolve("m", &m, DRY).await.unwrap();
            assert!(r.dry_run);
            assert_eq!(
                (r.rows[0].action.as_str(), r.failed, r.errors),
                ("fail", 0, 0)
            );
            let r = resolve(
                "m",
                &m,
                ResolveOptions {
                    execute: true,
                    ..DRY
                },
            )
            .await
            .unwrap();
            assert_eq!((r.failed, r.errors), (0, 1));
            let err = r.rows[0].error.as_deref().unwrap();
            assert!(err.contains("failed_download_handling off"), "{err}");
            let reqs = mylar.received_requests();
            assert!(reqs.iter().all(|q| q.url.path() != "/failed_handling"));
        });
    }

    #[test]
    fn missing_sab_settings_are_named() {
        let ini = ConfigIni(
            std::iter::once(("sab_host", "h"))
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
        );
        let err = sab_settings(&ini).unwrap_err().to_string();
        assert!(err.contains("sab_apikey"), "{err}");
    }

    #[test]
    fn rows_page_while_summary_covers_all() {
        let at = old();
        let history: Vec<Snatch> = (0..5)
            .map(|i| snatch(&i.to_string(), "Saga", &i.to_string(), &at, None))
            .collect();
        let page = Page {
            offset: 3,
            limit: 10,
        };
        let r =
            classify_all("m", &sources("h", "comics", &history, &[], &[]), 24, now()).page(page);
        assert_eq!((r.summary.total, r.rows.len(), r.truncated), (5, 2, false));
        let r =
            classify_all("m", &sources("h", "comics", &history, &[], &[]), 24, now()).page(Page {
                offset: 0,
                limit: 0,
            });
        assert_eq!((r.limit, r.rows.len(), r.truncated), (1, 1, true));
    }

    #[test]
    fn every_stuck_pages_past_max_limit() {
        let at = old();
        let history: Vec<Snatch> = (0..2_345)
            .map(|i| snatch(&i.to_string(), "Saga", &i.to_string(), &at, None))
            .collect();
        let mut pages = 0;
        let (summary, rows) = every_stuck(RESOLVE_CAP, |page| {
            pages += 1;
            classify_all("m", &sources("h", "comics", &history, &[], &[]), 24, now()).page(page)
        })
        .unwrap();
        assert_eq!((summary.total, rows.len(), pages), (2_345, 2_345, 3));
        let ids: HashSet<&str> = rows.iter().map(|r| r.issue_id.as_str()).collect();
        assert_eq!(ids.len(), 2_345);
    }

    #[test]
    fn classification_scales_to_thousands_of_grabs_and_slots() {
        let at = old();
        let history: Vec<Snatch> = (0..5_000)
            .map(|i| snatch(&i.to_string(), &format!("Series{i}"), "1", &at, None))
            .collect();
        let slots: Vec<HistorySlot> = (0..20_000)
            .map(|i| {
                slot(
                    &format!("n{i}"),
                    &format!("Series{i} 001 (2020)"),
                    "Failed",
                    i,
                )
            })
            .collect();
        let started = std::time::Instant::now();
        let classified = classify_all(
            "m",
            &sources("h", "comics", &history, &[], &slots),
            24,
            now(),
        );
        let (summary, rows) = every_stuck(RESOLVE_CAP, |page| classified.page(page)).unwrap();
        assert_eq!(
            (summary.total, summary.sab_failed, rows.len()),
            (5_000, 5_000, 5_000)
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn every_stuck_errors_past_the_cap() {
        let at = old();
        let history: Vec<Snatch> = (0..1_001)
            .map(|i| snatch(&i.to_string(), "Saga", &i.to_string(), &at, None))
            .collect();
        let err = every_stuck(1_000, |page| {
            classify_all("m", &sources("h", "comics", &history, &[], &[]), 24, now()).page(page)
        })
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("1001 stuck grabs exceed the resolve cap of 1000"),
            "{err}"
        );
    }
}
