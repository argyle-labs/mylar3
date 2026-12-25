use std::collections::BTreeSet;
use std::time::Duration;

use plugin_toolkit::media::{
    self, AddRequest, BlocklistRequest, ExternalId, IdSource, ImportRequest, MediaBackend,
    MediaCapability, MediaError, MediaIdentity, MediaItem, MediaMutation, MediaType, MediaUnit,
    QualityPolicy, ReleaseRef, RequestState, RequestStatus, ScanRequest, Scope, SeriesRef,
    WantedSearchRequest,
};
use plugin_toolkit::prelude::*;
use plugin_toolkit::time::Deadline;

use crate::api::{IssueState, Mylar};
use crate::issues::{self, IssueInclude, Resolved};
use crate::reconcile;
use crate::remediate;
use crate::series;
use crate::tools;
use crate::watchlist;

const NAME: &str = "mylar3";
/// Mylar's IssueID; the ComicVine issue id for watchlist issues.
const ISSUE_SOURCE: &str = "comicvine_issue";
const WANT_LIMIT: usize = 50;
const WANT_PACE_MS: u64 = 2000;

/// Mylar acquires comics. A series is addressed by its `comicvine` volume id (or
/// its watchlist name as the title); one issue by its `comicvine_issue` id, plus
/// the volume id when it is an annual.
#[derive(Debug, Clone, Copy, Default)]
pub struct Mylar3Media;

fn other(e: impl std::fmt::Display) -> MediaError {
    MediaError::Other(format!("{e:#}"))
}

fn anyhow_err(e: plugin_toolkit::anyhow::Error) -> MediaError {
    MediaError::Other(format!("{e:#}"))
}

async fn connect() -> Result<(String, Mylar), MediaError> {
    let rows = tools::endpoint_db::list()
        .map_err(|e| MediaError::Transport(format!("read endpoints: {e}")))?;
    let ep = rows
        .into_iter()
        .filter(|r| r.enabled)
        .min_by(|a, b| a.name.cmp(&b.name))
        .ok_or_else(|| MediaError::NotFound("no enabled mylar3 endpoint".into()))?;
    let m = tools::connect(&ep.name)
        .await
        .map_err(|e| MediaError::Transport(format!("{e:#}")))?;
    Ok((ep.name, m))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Issue {
        issue_id: String,
        comic_id: Option<String>,
    },
    Series {
        comic_id: Option<String>,
        title: String,
    },
}

fn volume_id(identity: &MediaIdentity) -> Option<String> {
    identity
        .external_ids
        .iter()
        .filter(|e| IdSource::parse(&e.source) == Some(IdSource::ComicVineVolume))
        .find_map(|e| watchlist::canonical(&e.id))
}

fn issue_id(identity: &MediaIdentity) -> Option<String> {
    identity
        .external_ids
        .iter()
        .find(|e| e.source.eq_ignore_ascii_case(ISSUE_SOURCE) && !e.id.trim().is_empty())
        .map(|e| e.id.trim().to_owned())
}

fn locate(identity: &MediaIdentity) -> Result<Target, MediaError> {
    let comic_id = volume_id(identity);
    if let Some(issue_id) = issue_id(identity) {
        return Ok(Target::Issue { issue_id, comic_id });
    }
    let title = identity.title.trim().to_owned();
    if comic_id.is_none() && title.is_empty() {
        return Err(MediaError::NotFound(format!(
            "name a series by a comicvine id or its title, or an issue by a {ISSUE_SOURCE} id"
        )));
    }
    Ok(Target::Series { comic_id, title })
}

struct IssueRef<'a> {
    series: Option<&'a str>,
    comic_id: Option<&'a str>,
    issue_id: Option<&'a str>,
    number: Option<&'a str>,
    annual: bool,
}

fn issue_identity(r: &IssueRef<'_>) -> MediaIdentity {
    // Annuals number their own sequence, so they get a series of their own to keep
    // their numbers out of the regular issues' gap audit. Mylar's wanted list
    // already names them `<series> Annual`.
    let series = r.series.map(|s| {
        if r.annual && !s.to_ascii_lowercase().ends_with(" annual") {
            format!("{s} Annual")
        } else {
            s.to_owned()
        }
    });
    let title = match (&series, r.number) {
        (Some(s), Some(n)) => format!("{s} #{n}"),
        (Some(s), None) => s.clone(),
        (None, Some(n)) => format!("#{n}"),
        (None, None) => r.issue_id.unwrap_or_default().to_owned(),
    };
    let issue = r.issue_id.map(|id| ExternalId {
        source: ISSUE_SOURCE.into(),
        id: id.to_owned(),
    });
    let volume = r.comic_id.map(|id| ExternalId {
        source: IdSource::ComicVineVolume.canonical().into(),
        id: id.to_owned(),
    });
    MediaIdentity {
        title,
        year: None,
        external_ids: issue.into_iter().chain(volume).collect(),
        series: series.map(|name| SeriesRef {
            name,
            sequence: r.number.map(str::to_owned),
        }),
    }
}

fn status(identity: &MediaIdentity, state: RequestState, detail: String) -> RequestStatus {
    RequestStatus {
        identity: identity.clone(),
        state,
        active_release: None,
        detail: Some(detail),
    }
}

async fn resolve_issue(
    m: &Mylar,
    issue_id: &str,
    comic_id: Option<&str>,
) -> Result<Resolved, MediaError> {
    let Some(comic_id) = comic_id else {
        return issues::resolve(m, Some(issue_id), None, None, false)
            .await
            .map_err(anyhow_err);
    };
    let comic = m.comic(comic_id).await.map_err(anyhow_err)?;
    let has = |i: &&IssueState| i.id.as_deref() == Some(issue_id);
    let (issue, annual) = match comic.issues.iter().find(has) {
        Some(i) => (i, false),
        None => (
            comic.annuals.iter().find(has).ok_or_else(|| {
                MediaError::NotFound(format!("series {comic_id} has no issue {issue_id}"))
            })?,
            true,
        ),
    };
    Ok(Resolved {
        issue_id: issue_id.to_owned(),
        comic_id: Some(comic_id.to_owned()),
        series_name: comic.comic.first().and_then(|c| c.name.clone()),
        number: issue.number.clone(),
        status: issue.status.clone(),
        annual,
        story_arc: None,
    })
}

fn want_budget() -> Result<media::Budget, MediaError> {
    let policy = media::SearchPolicy {
        request_pace_ms: WANT_PACE_MS,
        ..media::SearchPolicy::default()
    };
    media::Budget::new(WANT_LIMIT, &policy).map_err(other)
}

// Mylar's queue always marks Wanted and requests a search together, so
// `search_now` cannot hold the search back.
async fn want(name: &str, m: &Mylar, req: &AddRequest) -> Result<RequestStatus, MediaError> {
    let execute = !req.dry_run;
    match locate(&req.identity)? {
        Target::Issue { issue_id, comic_id } => {
            let target = resolve_issue(m, &issue_id, comic_id.as_deref()).await?;
            if !execute {
                return Ok(status(
                    &req.identity,
                    RequestState::Wanted,
                    format!("dry run: would queue issue {issue_id}"),
                ));
            }
            let r = issues::queue(name, m, target).await.map_err(anyhow_err)?;
            Ok(status(
                &req.identity,
                RequestState::Searching,
                format!("issue {} marked Wanted, search requested", r.issue_id),
            ))
        }
        Target::Series { comic_id, title } => {
            let index = m.index().await.map_err(anyhow_err)?;
            match comic_id {
                None => {
                    let id = issues::match_series(&index, &title).map_err(|e| {
                        MediaError::NotFound(format!("{e:#}; want it by comicvine id to add it"))
                    })?;
                    want_listed(name, m, &req.identity, &id, execute).await
                }
                Some(id) if index.iter().any(|s| s.id.as_deref() == Some(id.as_str())) => {
                    want_listed(name, m, &req.identity, &id, execute).await
                }
                Some(id) => add_series(name, m, &req.identity, &id, execute).await,
            }
        }
    }
}

async fn want_listed(
    name: &str,
    m: &Mylar,
    identity: &MediaIdentity,
    comic_id: &str,
    execute: bool,
) -> Result<RequestStatus, MediaError> {
    let r = series::want(
        name,
        m,
        series::WantRequest {
            series: Some(comic_id),
            all: false,
            from: None,
            to: None,
            include: IssueInclude::default(),
            execute,
        },
        &mut want_budget()?,
    )
    .await
    .map_err(anyhow_err)?;
    let state = if r.queued > 0 {
        RequestState::Searching
    } else {
        RequestState::Wanted
    };
    Ok(status(
        identity,
        state,
        format!(
            "series {comic_id}: {} wantable, {} selected, {} queued, {} failed, {} remaining{}",
            r.wantable,
            r.selected,
            r.queued,
            r.failed,
            r.remaining,
            if execute { "" } else { " (dry run)" }
        ),
    ))
}

async fn add_series(
    name: &str,
    m: &Mylar,
    identity: &MediaIdentity,
    comic_id: &str,
    execute: bool,
) -> Result<RequestStatus, MediaError> {
    let deadline = Deadline::after(watchlist::run_deadline(watchlist::DEFAULT_DEADLINE_SECS));
    let r = watchlist::add(
        name,
        &[comic_id.to_owned()],
        watchlist::AddRun {
            m,
            mode: watchlist::AddMode {
                want: true,
                execute,
            },
            poll: watchlist::IMPORT_POLL,
            include: IssueInclude::default(),
            max_new: 1,
            deadline: &deadline,
        },
        watchlist::WantBudget::new(
            WANT_LIMIT,
            Duration::from_millis(WANT_PACE_MS).max(media::MIN_REQUEST_PACE),
        ),
    )
    .await
    .map_err(anyhow_err)?;
    let row = r.series.first();
    if let Some(e) = row.and_then(|s| s.error.as_deref()) {
        return Err(MediaError::Other(format!("series {comic_id}: {e}")));
    }
    let state = if r.queued > 0 {
        RequestState::Searching
    } else {
        RequestState::Wanted
    };
    let pending = row
        .and_then(|s| s.pending.as_deref())
        .map(|p| format!("; pending: {p}"))
        .unwrap_or_default();
    Ok(status(
        identity,
        state,
        format!(
            "series {comic_id}: {} added, {} queued, {} remaining{pending}{}",
            r.added,
            r.queued,
            r.remaining,
            if execute { "" } else { " (dry run)" }
        ),
    ))
}

async fn blocklist(
    name: &str,
    m: &Mylar,
    req: &BlocklistRequest,
) -> Result<RequestStatus, MediaError> {
    let Target::Issue { issue_id, comic_id } = locate(&req.identity)? else {
        return Err(MediaError::NotFound(format!(
            "blocklist addresses one issue; give its {ISSUE_SOURCE} id"
        )));
    };
    let target = resolve_issue(m, &issue_id, comic_id.as_deref()).await?;
    if req.dry_run {
        return Ok(status(
            &req.identity,
            RequestState::Snatched,
            format!("dry run: would fail issue {issue_id}'s newest Snatched grab"),
        ));
    }
    // Mylar fails the issue's newest Snatched grab; it has no per-release handle.
    let r = issues::fail(name, m, target).await.map_err(anyhow_err)?;
    Ok(RequestStatus {
        identity: req.identity.clone(),
        state: if r.search_requested {
            RequestState::Searching
        } else {
            RequestState::Failed
        },
        active_release: Some(ReleaseRef {
            source: r.provider.clone(),
            ..req.release.clone()
        }),
        detail: Some(format!(
            "issue {} failed; status now {}",
            r.issue_id,
            r.status_after.as_deref().unwrap_or("unknown")
        )),
    })
}

async fn wanted_list(m: &Mylar) -> Result<Vec<RequestStatus>, MediaError> {
    let w = m.wanted().await.map_err(anyhow_err)?;
    Ok(w.issues
        .iter()
        .map(|i| (i, false))
        .chain(w.annuals.iter().map(|i| (i, true)))
        .map(|(i, annual)| RequestStatus {
            identity: issue_identity(&IssueRef {
                series: i.comic_name.as_deref(),
                comic_id: i.comic_id.as_deref(),
                issue_id: i.issue_id.as_deref(),
                number: i.issue_number.as_deref(),
                annual,
            }),
            state: RequestState::Wanted,
            active_release: None,
            detail: i.release_date.clone(),
        })
        .collect())
}

async fn wanted_search(
    name: &str,
    m: &Mylar,
    req: &WantedSearchRequest,
) -> Result<MediaMutation, MediaError> {
    if req.identities.is_empty() {
        if req.dry_run {
            return Ok(MediaMutation {
                ok: true,
                message: Some("dry run: would ask Mylar to search every Wanted issue".into()),
            });
        }
        m.force_search().await.map_err(anyhow_err)?;
        return Ok(MediaMutation {
            ok: true,
            message: Some("Mylar searching every Wanted issue".into()),
        });
    }
    let mut errors = Vec::new();
    for identity in &req.identities {
        let add = AddRequest {
            identity: identity.clone(),
            quality: QualityPolicy::default(),
            search_now: true,
            dry_run: req.dry_run,
        };
        if let Err(e) = want(name, m, &add).await {
            errors.push(format!("{}: {e}", identity.title));
        }
    }
    let done = req.identities.len() - errors.len();
    let mut message = format!(
        "{done} of {} searched{}",
        req.identities.len(),
        if req.dry_run { " (dry run)" } else { "" }
    );
    if !errors.is_empty() {
        message.push_str("; ");
        message.push_str(&errors.join("; "));
    }
    Ok(MediaMutation {
        ok: errors.is_empty(),
        message: Some(message),
    })
}

// Fails stuck grabs SAB reports failed, then post-processes every folder SAB
// completed: the two halves of finishing a Snatched grab.
async fn import_trigger(
    name: &str,
    m: &Mylar,
    req: &ImportRequest,
) -> Result<MediaMutation, MediaError> {
    if req.identity.is_some() {
        return Err(MediaError::Other(
            "mylar3 imports every stuck grab at once; omit the identity".into(),
        ));
    }
    let execute = !req.dry_run;
    let r = reconcile::resolve(
        name,
        m,
        reconcile::ResolveOptions {
            stuck_hours: tools::DEFAULT_STUCK_HOURS,
            include_missing: false,
            missing_after_days: reconcile::DEFAULT_MISSING_AFTER_DAYS,
            execute,
        },
    )
    .await
    .map_err(anyhow_err)?;
    let folders: BTreeSet<&str> = r
        .rows
        .iter()
        .filter(|g| g.action == "post_process")
        .filter_map(|g| g.storage.as_deref())
        .collect();
    let mut errors = Vec::new();
    let mut processed = 0;
    for folder in &folders {
        match remediate::process_backlog(name, m, folder, tools::DEFAULT_STUCK_HOURS, execute).await
        {
            Ok(_) => processed += 1,
            Err(e) => errors.push(format!("{folder}: {e:#}")),
        }
    }
    let mut message = format!(
        "{} failed grab(s) failed ({} error(s)); {processed} of {} completed folder(s) post-processed{}",
        r.failed,
        r.errors,
        folders.len(),
        if execute { "" } else { " (dry run)" }
    );
    if !errors.is_empty() {
        message.push_str("; ");
        message.push_str(&errors.join("; "));
    }
    Ok(MediaMutation {
        ok: r.errors == 0 && errors.is_empty(),
        message: Some(message),
    })
}

async fn units(m: &Mylar) -> Result<Vec<MediaUnit>, MediaError> {
    let read = series::read(m, None).await.map_err(anyhow_err)?;
    let owned = |i: &&IssueState| {
        !issues::wantable(
            i.status.as_deref(),
            IssueInclude {
                snatched: true,
                ignored: true,
            },
        )
    };
    let mut out = Vec::new();
    for c in &read.comics {
        let name = c.target.1.as_deref().unwrap_or(c.target.0.as_str());
        let issues = c.issues.iter().filter(owned).map(|i| (i, false));
        let annuals = c.annuals.iter().filter(owned).map(|i| (i, true));
        out.extend(issues.chain(annuals).map(|(i, annual)| MediaUnit {
            media_type: MediaType::Comics,
            // No volume id: units merge on any shared id, which would fold a
            // series' issues into one unit.
            identity: issue_identity(&IssueRef {
                series: Some(name),
                comic_id: None,
                issue_id: i.id.as_deref(),
                number: i.number.as_deref(),
                annual,
            }),
            variants: Vec::new(),
            sources: Vec::new(),
            downloaded_by: vec![NAME.into()],
            served_by: Vec::new(),
        }));
    }
    Ok(out)
}

async fn list(m: &Mylar) -> Result<Vec<MediaItem>, MediaError> {
    Ok(m.index()
        .await
        .map_err(anyhow_err)?
        .into_iter()
        .filter_map(|s| {
            let id = s.id?;
            Some(MediaItem {
                title: s.name.unwrap_or_else(|| id.clone()),
                id,
                status: None,
                path: None,
            })
        })
        .collect())
}

async fn search(name: &str, m: &Mylar, query: &str) -> Result<Vec<MediaItem>, MediaError> {
    let r = watchlist::search(name, m, query)
        .await
        .map_err(anyhow_err)?;
    Ok(r.candidates
        .into_iter()
        .map(|c| {
            let title = c.name.unwrap_or_else(|| c.comic_id.clone());
            MediaItem {
                title: match c.year {
                    Some(y) => format!("{title} ({y})"),
                    None => title,
                },
                id: c.comic_id,
                status: c.publisher,
                path: None,
            }
        })
        .collect())
}

async fn scan(m: &Mylar, req: &ScanRequest) -> Result<MediaMutation, MediaError> {
    let comic_id = match &req.scope {
        Scope::Item(identity) => match volume_id(identity) {
            Some(id) => id,
            None => issues::match_series(&m.index().await.map_err(anyhow_err)?, &identity.title)
                .map_err(anyhow_err)?,
        },
        Scope::Library(series) => {
            issues::match_series(&m.index().await.map_err(anyhow_err)?, series)
                .map_err(anyhow_err)?
        }
        Scope::All | Scope::Path(_) => {
            return Err(MediaError::Other(
                "mylar3 refreshes one watchlist series; scope an item or library (series)".into(),
            ))
        }
    };
    if req.dry_run {
        return Ok(MediaMutation {
            ok: true,
            message: Some(format!("dry run: would refresh series {comic_id}")),
        });
    }
    m.refresh_comic(&comic_id).await.map_err(anyhow_err)?;
    Ok(MediaMutation {
        ok: true,
        message: Some(format!("series {comic_id} refreshing from ComicVine")),
    })
}

#[orca_async]
impl MediaBackend for Mylar3Media {
    fn name(&self) -> &str {
        NAME
    }

    fn media_type(&self) -> MediaType {
        MediaType::Comics
    }

    fn capabilities(&self) -> Vec<MediaCapability> {
        vec![
            MediaCapability::DownloadedBy,
            MediaCapability::List,
            MediaCapability::Search,
            MediaCapability::Units,
            MediaCapability::SeriesAudit,
            MediaCapability::Scan,
            MediaCapability::Want,
            MediaCapability::WantedList,
            MediaCapability::WantedSearch,
            MediaCapability::ImportTrigger,
            MediaCapability::Blocklist,
        ]
    }

    fn endpoint(&self) -> String {
        String::new()
    }

    async fn list(&self) -> Result<Vec<MediaItem>, MediaError> {
        list(&connect().await?.1).await
    }

    async fn search(&self, query: &str) -> Result<Vec<MediaItem>, MediaError> {
        let (name, m) = connect().await?;
        search(&name, &m, query).await
    }

    async fn units(&self) -> Result<Vec<MediaUnit>, MediaError> {
        units(&connect().await?.1).await
    }

    async fn scan(&self, req: &ScanRequest) -> Result<MediaMutation, MediaError> {
        scan(&connect().await?.1, req).await
    }

    async fn want(&self, req: &AddRequest) -> Result<RequestStatus, MediaError> {
        let (name, m) = connect().await?;
        want(&name, &m, req).await
    }

    async fn wanted_list(&self) -> Result<Vec<RequestStatus>, MediaError> {
        wanted_list(&connect().await?.1).await
    }

    async fn wanted_search(&self, req: &WantedSearchRequest) -> Result<MediaMutation, MediaError> {
        let (name, m) = connect().await?;
        wanted_search(&name, &m, req).await
    }

    async fn import_trigger(&self, req: &ImportRequest) -> Result<MediaMutation, MediaError> {
        let (name, m) = connect().await?;
        import_trigger(&name, &m, req).await
    }

    async fn blocklist(&self, req: &BlocklistRequest) -> Result<RequestStatus, MediaError> {
        let (name, m) = connect().await?;
        blocklist(&name, &m, req).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::matchers::{method, path, query_param};
    use crate::mock::{Mock, MockServer, ResponseTemplate};
    use plugin_toolkit::serde::Serialize;
    use plugin_toolkit::serde_json::json;
    use plugin_toolkit::time::Timestamp;

    fn client(server: &MockServer) -> Mylar {
        Mylar::new(&server.uri(), "KEY", None)
    }

    fn api(server: &MockServer, cmd: &str, body: impl Serialize + Send) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", cmd))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server);
    }

    fn text(server: &MockServer, cmd: &str, body: &str) {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", cmd))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(server);
    }

    fn calls(server: &MockServer, cmd: &str) -> Vec<String> {
        server
            .received_requests()
            .iter()
            .filter(|r| r.url.query_pairs().any(|(k, v)| k == "cmd" && v == cmd))
            .map(|r| {
                r.url
                    .query_pairs()
                    .find(|(k, _)| k == "id")
                    .map(|(_, v)| v.to_string())
                    .unwrap_or_default()
            })
            .collect()
    }

    fn saga(server: &MockServer) {
        api(
            server,
            "getIndex",
            json!({"success": true, "data": [{"id": "100", "name": "Saga", "totalIssues": 4}]}),
        );
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getComic"))
            .and(query_param("id", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true, "data": {
                    "comic": [{"id": "100", "name": "Saga"}],
                    "issues": [
                        {"id": "1", "number": "1", "status": "Downloaded"},
                        {"id": "2", "number": "2", "status": "Wanted"},
                        {"id": "3", "number": "3", "status": "Snatched"},
                        {"id": "4", "number": "4", "status": "Archived"}
                    ],
                    "annuals": [{"id": "50", "number": "1", "status": "Downloaded"}]
                }
            })))
            .mount(server);
    }

    fn id(source: &str, id: &str) -> ExternalId {
        ExternalId {
            source: source.into(),
            id: id.into(),
        }
    }

    fn named(title: &str, ids: Vec<ExternalId>) -> MediaIdentity {
        MediaIdentity {
            title: title.into(),
            year: None,
            external_ids: ids,
            series: None,
        }
    }

    fn add(identity: MediaIdentity, dry_run: bool) -> AddRequest {
        AddRequest {
            identity,
            quality: QualityPolicy::default(),
            search_now: true,
            dry_run,
        }
    }

    #[test]
    fn locate_tells_issues_from_series() {
        let issue = named("", vec![id("comicvine", "4050-100"), id(ISSUE_SOURCE, "7")]);
        assert_eq!(
            locate(&issue).unwrap(),
            Target::Issue {
                issue_id: "7".into(),
                comic_id: Some("100".into())
            }
        );
        assert_eq!(
            locate(&named("Saga", vec![])).unwrap(),
            Target::Series {
                comic_id: None,
                title: "Saga".into()
            }
        );
        assert!(locate(&named(" ", vec![])).is_err());
    }

    #[test]
    fn want_queues_one_issue_and_dry_run_sends_nothing() {
        crate::mock::run(async {
            let server = MockServer::start();
            text(&server, "queueIssue", "OK");
            let m = client(&server);
            let identity = named("", vec![id(ISSUE_SOURCE, "9")]);
            let s = want("m", &m, &add(identity.clone(), true)).await.unwrap();
            assert_eq!(s.state, RequestState::Wanted);
            assert!(calls(&server, "queueIssue").is_empty());
            let s = want("m", &m, &add(identity, false)).await.unwrap();
            assert_eq!(s.state, RequestState::Searching);
            assert_eq!(calls(&server, "queueIssue"), ["9"]);
        });
    }

    #[test]
    fn want_listed_series_by_title_queues_its_unowned_issues() {
        crate::mock::run_paused(async {
            let server = MockServer::start();
            saga(&server);
            text(&server, "queueIssue", "OK");
            let m = client(&server);
            let s = want("m", &m, &add(named("saga", vec![]), true))
                .await
                .unwrap();
            assert!(calls(&server, "queueIssue").is_empty());
            assert!(s.detail.unwrap().contains("1 selected"));
            let s = want("m", &m, &add(named("", vec![id("cv", "100")]), false))
                .await
                .unwrap();
            assert_eq!(s.state, RequestState::Searching);
            assert_eq!(calls(&server, "queueIssue"), ["2"]);
        });
    }

    #[test]
    fn want_unlisted_series_needs_a_comicvine_id_and_dry_run_adds_nothing() {
        crate::mock::run(async {
            let server = MockServer::start();
            api(&server, "getIndex", json!({"success": true, "data": []}));
            let m = client(&server);
            let err = want("m", &m, &add(named("Saga", vec![]), true))
                .await
                .unwrap_err();
            assert!(matches!(err, MediaError::NotFound(_)), "{err}");
            let s = want("m", &m, &add(named("", vec![id("comicvine", "100")]), true))
                .await
                .unwrap();
            assert_eq!(s.state, RequestState::Wanted);
            assert!(calls(&server, "addComic").is_empty());
        });
    }

    #[test]
    fn blocklist_needs_an_issue_and_dry_run_fails_nothing() {
        crate::mock::run(async {
            let server = MockServer::start();
            saga(&server);
            let m = client(&server);
            let release = ReleaseRef {
                id: "r".into(),
                title: None,
                source: None,
            };
            let req = |identity, dry_run| BlocklistRequest {
                identity,
                release: release.clone(),
                dry_run,
            };
            let err = blocklist("m", &m, &req(named("Saga", vec![]), true))
                .await
                .unwrap_err();
            assert!(matches!(err, MediaError::NotFound(_)), "{err}");
            let issue = named("", vec![id("comicvine", "100"), id(ISSUE_SOURCE, "3")]);
            let s = blocklist("m", &m, &req(issue, true)).await.unwrap();
            assert_eq!(s.state, RequestState::Snatched);
            assert!(server
                .received_requests()
                .iter()
                .all(|r| r.url.path() != "/failed_handling"));
        });
    }

    #[test]
    fn resolve_issue_finds_annuals_by_id() {
        crate::mock::run(async {
            let server = MockServer::start();
            saga(&server);
            let r = resolve_issue(&client(&server), "50", Some("100"))
                .await
                .unwrap();
            assert!(r.annual);
            assert_eq!(r.number.as_deref(), Some("1"));
        });
    }

    #[test]
    fn wanted_list_names_issues_and_annuals() {
        crate::mock::run(async {
            let server = MockServer::start();
            api(
                &server,
                "getWanted",
                json!({"success": true, "data": {
                    "issues": [{"ComicName": "Saga", "Issue_Number": "2", "ComicID": "100", "IssueID": "2"}],
                    "annuals": [{"ComicName": "Saga Annual", "Issue_Number": "1", "ComicID": "100", "IssueID": "50"}]
                }}),
            );
            let w = wanted_list(&client(&server)).await.unwrap();
            assert_eq!(w.len(), 2);
            assert_eq!(w[0].identity.title, "Saga #2");
            assert_eq!(
                w[0].identity.external_ids,
                [id(ISSUE_SOURCE, "2"), id("comicvine", "100")]
            );
            assert_eq!(w[1].identity.series.as_ref().unwrap().name, "Saga Annual");
            assert!(w.iter().all(|s| s.state == RequestState::Wanted));
        });
    }

    #[test]
    fn wanted_search_forces_a_full_search_unless_dry_run() {
        crate::mock::run(async {
            let server = MockServer::start();
            api(&server, "forceSearch", json!({"success": true}));
            let m = client(&server);
            let mut req = WantedSearchRequest {
                identities: Vec::new(),
                dry_run: true,
            };
            assert!(wanted_search("m", &m, &req).await.unwrap().ok);
            assert!(calls(&server, "forceSearch").is_empty());
            req.dry_run = false;
            assert!(wanted_search("m", &m, &req).await.unwrap().ok);
            assert_eq!(calls(&server, "forceSearch").len(), 1);
        });
    }

    #[test]
    fn wanted_search_queues_named_identities() {
        crate::mock::run(async {
            let server = MockServer::start();
            text(&server, "queueIssue", "OK");
            let req = WantedSearchRequest {
                identities: vec![named("", vec![id(ISSUE_SOURCE, "9")]), named(" ", vec![])],
                dry_run: false,
            };
            let r = wanted_search("m", &client(&server), &req).await.unwrap();
            assert!(!r.ok);
            assert!(r.message.unwrap().starts_with("1 of 2"));
            assert_eq!(calls(&server, "queueIssue"), ["9"]);
        });
    }

    fn old() -> String {
        Timestamp::now()
            .minus(Duration::from_hours(72))
            .to_rfc3339()
            .replacen('T', " ", 1)
            .get(..19)
            .unwrap()
            .to_owned()
    }

    #[test]
    fn import_trigger_post_processes_completed_grabs() {
        crate::mock::run(async {
            let mylar = MockServer::start();
            let sab = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/getConfig"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "aaData": [["sab_host", sab.uri()], ["sab_apikey", "SABKEY"],
                               ["sab_category", "comics"], ["sab_directory", "/downloads/complete"],
                               ["destination_dir", "/comics"]]
                })))
                .mount(&mylar);
            api(
                &mylar,
                "getHistory",
                json!({"success": true, "data": [{"IssueID": "1", "ComicName": "Saga",
                    "Issue_Number": "1", "DateAdded": old(), "Status": "Snatched"}]}),
            );
            text(&mylar, "forceProcess", "Successfully submitted request");
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("mode", "queue"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"queue": {"noofslots": 0, "slots": []}})),
                )
                .mount(&sab);
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("mode", "history"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "history": {"noofslots": 1, "slots": [
                        {"nzo_id": "a", "name": "Saga 001", "status": "Completed", "completed": 5,
                         "category": "comics", "storage": "/downloads/complete/Saga 001"}
                    ]}
                })))
                .mount(&sab);
            let m = client(&mylar);
            let mut req = ImportRequest {
                identity: Some(named("Saga", vec![])),
                dry_run: true,
            };
            assert!(import_trigger("m", &m, &req).await.is_err());
            req.identity = None;
            let r = import_trigger("m", &m, &req).await.unwrap();
            assert!(r.ok, "{:?}", r.message);
            assert!(calls(&mylar, "forceProcess").is_empty());
            req.dry_run = false;
            let r = import_trigger("m", &m, &req).await.unwrap();
            assert!(r.ok, "{:?}", r.message);
            assert!(r.message.unwrap().contains("1 of 1 completed"));
            assert_eq!(calls(&mylar, "forceProcess").len(), 1);
        });
    }

    #[test]
    fn units_carry_owned_issues_and_feed_the_default_audit() {
        crate::mock::run(async {
            let server = MockServer::start();
            saga(&server);
            let u = units(&client(&server)).await.unwrap();
            let titles: Vec<&str> = u.iter().map(|u| u.identity.title.as_str()).collect();
            assert_eq!(titles, ["Saga #1", "Saga #4", "Saga Annual #1"]);
            assert!(u.iter().all(|u| u
                .identity
                .external_ids
                .iter()
                .all(|e| e.source == ISSUE_SOURCE)));
            assert_eq!(media::merge_units(u.clone()).len(), 3);
            let audit = media::series_audit_from_units(&u, &media::SeriesAuditRequest::default());
            let saga = audit.iter().find(|r| r.series == "Saga").unwrap();
            assert_eq!(saga.missing_count, 2);
            assert!(!saga.complete);
        });
    }

    #[test]
    fn list_and_search_map_series() {
        crate::mock::run(async {
            let server = MockServer::start();
            saga(&server);
            api(
                &server,
                "findComic",
                json!({"success": true, "data": [
                    {"comicid": "100", "name": "Saga", "comicyear": "2012", "publisher": "Image"}
                ]}),
            );
            let m = client(&server);
            let l = list(&m).await.unwrap();
            assert_eq!((l[0].id.as_str(), l[0].title.as_str()), ("100", "Saga"));
            let s = search("m", &m, "saga").await.unwrap();
            assert_eq!(s[0].title, "Saga (2012)");
            assert_eq!(s[0].status.as_deref(), Some("Image"));
        });
    }

    #[test]
    fn scan_refreshes_one_series() {
        crate::mock::run(async {
            let server = MockServer::start();
            saga(&server);
            text(&server, "refreshComic", "OK");
            let m = client(&server);
            let mut req = ScanRequest {
                scope: Scope::Library("Saga".into()),
                dry_run: true,
            };
            assert!(scan(&m, &req).await.unwrap().ok);
            assert!(calls(&server, "refreshComic").is_empty());
            req.dry_run = false;
            req.scope = Scope::Item(named("", vec![id("comicvine", "4050-100")]));
            assert!(scan(&m, &req).await.unwrap().ok);
            assert_eq!(calls(&server, "refreshComic"), ["100"]);
            req.scope = Scope::All;
            assert!(scan(&m, &req).await.is_err());
        });
    }

    #[test]
    fn advertises_comics_acquirer_verbs() {
        let b = Mylar3Media;
        assert_eq!(b.media_type(), MediaType::Comics);
        assert!(b.roles().contains(&media::MediaRole::DownloadedBy));
        for cap in [
            MediaCapability::Want,
            MediaCapability::Blocklist,
            MediaCapability::Units,
            MediaCapability::ImportTrigger,
        ] {
            assert!(b.supports(cap), "{cap:?}");
        }
    }
}
