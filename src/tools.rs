use plugin_toolkit::media;
use plugin_toolkit::prelude::*;
use plugin_toolkit::time;

use crate::acquisition::{ClientProvider, ConfiguredDownloadClient};
use crate::api::Mylar;
use crate::issues::{self, IssueInclude};
pub use crate::issues::{FailReport, QueueReport, WantedReport};
use crate::logs;
pub use crate::logs::LogsReport;
use crate::reconcile;
pub use crate::reconcile::{ReconcileReport, ResolveReport};
use crate::remediate;
pub use crate::remediate::{BacklogProcess, ConfigureReport};
use crate::series;
pub use crate::series::{AuditReport, WantReport};
use crate::status;
pub use crate::status::StatusReport;
use crate::watchlist;
pub use crate::watchlist::{AddReport, SearchReport};

#[endpoint_resource(plugin = "mylar3")]
pub(crate) struct Mylar3Endpoint {
    pub(crate) name: String,
    #[secret]
    pub(crate) api_key: String,
    pub(crate) web_username: Option<String>,
    #[secret]
    pub(crate) web_password: Option<String>,
    pub(crate) enabled: bool,
}

pub(crate) async fn connect(name: &str) -> Result<Mylar> {
    let row = endpoint_db::require(name)?;
    let api_key = plugin_toolkit::secrets::resolve_scoped("mylar3", name, "api_key")?;
    let web_auth = match row.web_username.filter(|u| !u.is_empty()) {
        Some(user) => {
            let pass = plugin_toolkit::secrets::resolve_scoped("mylar3", name, "web_password")?;
            Some((user, pass.expose_secret().clone()))
        }
        None => None,
    };
    let base_url = route::resolve_reachable(name, &row.routes, false).await?;
    Ok(Mylar::new(&base_url, api_key.expose_secret(), web_auth))
}

pub(crate) const DEFAULT_STUCK_HOURS: u32 = 24;

#[orca_struct(args)]
#[derive(Debug)]
pub struct StatusArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(description = "A grab still at Snatched after this many hours counts as stuck.")]
    #[arg(long, default_value_t = DEFAULT_STUCK_HOURS)]
    #[serde(default = "default_stuck_hours")]
    pub(crate) stuck_hours: u32,
    #[orca(
        description = "Also audit every watchlist series (one getComic each) for wantable issues and gaps."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) deep: bool,
}

const fn default_stuck_hours() -> u32 {
    DEFAULT_STUCK_HOURS
}

#[orca_tool(
    id = "01a267e5-fd35-7dc7-b0a0-234c5d5e9546",
    domain = "mylar3",
    verb = "status",
    role = "read",
    description = "Detect settings drift and stuck grabs that silently break comic downloads."
)]
async fn mylar3_status(args: StatusArgs, _ctx: &ToolCtx) -> Result<StatusReport> {
    let m = connect(&args.name).await?;
    status::status(&args.name, &m, args.stuck_hours, args.deep).await
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct ReconcileArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(description = "Only grabs still at Snatched after this many hours are reconciled.")]
    #[arg(long, default_value_t = DEFAULT_STUCK_HOURS)]
    #[serde(default = "default_stuck_hours")]
    pub(crate) stuck_hours: u32,
    #[orca(description = "Stuck grabs to skip, oldest first.")]
    #[arg(long, default_value_t = 0)]
    #[serde(default)]
    pub(crate) offset: usize,
    #[orca(description = "Stuck grabs to return, at most 1000.")]
    #[arg(long, default_value_t = reconcile::DEFAULT_LIMIT)]
    #[serde(default = "default_reconcile_limit")]
    pub(crate) limit: usize,
}

const fn default_reconcile_limit() -> usize {
    reconcile::DEFAULT_LIMIT
}

#[orca_tool(
    id = "01a267e5-fd35-7b79-8718-4a62e27250eb",
    domain = "mylar3",
    verb = "snatched.reconcile",
    role = "read",
    description = "Match each stuck Snatched grab to SABnzbd's history (via the SAB host and key Mylar holds) and classify it."
)]
async fn mylar3_snatched_reconcile(args: ReconcileArgs, _ctx: &ToolCtx) -> Result<ReconcileReport> {
    let m = connect(&args.name).await?;
    reconcile::reconcile(&args.name, &m, args.stuck_hours, args.offset, args.limit).await
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct ResolveArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(description = "Only grabs still at Snatched after this many hours are resolved.")]
    #[arg(long, default_value_t = DEFAULT_STUCK_HOURS)]
    #[serde(default = "default_stuck_hours")]
    pub(crate) stuck_hours: u32,
    #[orca(
        description = "Also fail grabs SABnzbd has no queue or history record of, once older than `missing_after_days` and still Snatched in Mylar; others become `review`."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) include_missing: bool,
    #[orca(
        description = "Days a grab must be past before `include_missing` may call it dead; set it above SABnzbd's history retention."
    )]
    #[arg(long, default_value_t = reconcile::DEFAULT_MISSING_AFTER_DAYS)]
    #[serde(default = "default_missing_after_days")]
    pub(crate) missing_after_days: u32,
}

const fn default_missing_after_days() -> u32 {
    reconcile::DEFAULT_MISSING_AFTER_DAYS
}

#[orca_tool(
    id = "01a267e5-fd35-7e61-a06a-b5603bf50a35",
    domain = "mylar3",
    verb = "snatched.resolve",
    role = "admin",
    execute_gated = false,
    dry_run_aware = true,
    description = "Fail each stuck Snatched grab SABnzbd reports failed, so Mylar skips that release; completed ones are listed for `mylar3.backlog.process`."
)]
async fn mylar3_snatched_resolve(args: ResolveArgs, ctx: &ToolCtx) -> Result<ResolveReport> {
    require_admin("mylar3.snatched.resolve", ctx)?;
    let m = connect(&args.name).await?;
    reconcile::resolve(
        &args.name,
        &m,
        reconcile::ResolveOptions {
            stuck_hours: args.stuck_hours,
            include_missing: args.include_missing,
            missing_after_days: args.missing_after_days,
            execute: !ctx.dry_run(),
        },
    )
    .await
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct Mylar3LogsArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(description = "Case-insensitive substring a line must contain.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) grep: Option<String>,
    #[orca(description = "Newest lines to return, at most 2500.")]
    #[arg(long, default_value_t = logs::DEFAULT_LINES)]
    #[serde(default = "default_log_lines")]
    pub(crate) lines: usize,
    #[orca(description = "Newest matching lines to skip, for paging back through the log.")]
    #[arg(long, default_value_t = 0)]
    #[serde(default)]
    pub(crate) offset: usize,
}

const fn default_log_lines() -> usize {
    logs::DEFAULT_LINES
}

#[orca_tool(
    id = "01a267e5-fd35-7b1c-b8c7-c8b67b847d79",
    domain = "mylar3",
    verb = "logs",
    role = "read",
    description = "Tail Mylar's log. Reads the web log table, since the API's getLogs is always empty on v0.11."
)]
async fn mylar3_logs(args: Mylar3LogsArgs, _ctx: &ToolCtx) -> Result<LogsReport> {
    let m = connect(&args.name).await?;
    logs::logs(
        &m,
        logs::LogQuery {
            name: &args.name,
            grep: args.grep.as_deref(),
            offset: args.offset,
            lines: args.lines,
        },
    )
    .await
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct ConfigureArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(
        description = "Days of usenet retention advertised to indexers (newznab `maxage`); omitted, raises it to reach the oldest Wanted issue, at least 6000."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) usenet_retention: Option<u32>,
    #[orca(
        description = "Torrent downloader to configure: qbittorrent, deluge (needs a username), transmission, rtorrent, utorrent or watchdir (no credentials)."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) torrent_client: Option<String>,
    #[orca(
        description = "Torrent client base URL as Mylar reaches it, e.g. `http://10.0.0.16:8080`."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) torrent_url: Option<String>,
    #[orca(description = "Torrent client username.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) torrent_username: Option<String>,
    #[orca(
        description = "orca secret holding the torrent client password, not read on a dry run; defaults to `mylar3.torrent_password`."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) torrent_password_secret: Option<String>,
    #[orca(description = "Category or label Mylar files torrents under; defaults to `comics`.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) torrent_category: Option<String>,
    #[orca(description = "Folder the torrent client saves into, as the client sees it.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) torrent_directory: Option<String>,
    #[orca(
        description = "Turn Mylar's failed download handling on or off; on, its search skips releases marked failed."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) failed_download_handling: Option<bool>,
    #[orca(description = "Turn automatic re-search after a failed download on or off.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) failed_auto: Option<bool>,
}

#[orca_tool(
    id = "01a267e5-fd35-7c28-b75b-8a765d08e9f3",
    domain = "mylar3",
    verb = "configure",
    role = "admin",
    execute_gated = false,
    dry_run_aware = true,
    description = "Fix settings drift through Mylar's web settings form."
)]
async fn mylar3_configure(args: ConfigureArgs, ctx: &ToolCtx) -> Result<ConfigureReport> {
    const TOOL: &str = "mylar3.configure";
    require_admin(TOOL, ctx)?;
    let dry_run = ctx.dry_run();
    let torrent = torrent_client(&args, dry_run, |name| {
        plugin_toolkit::secrets::get_required(name).map(|s| s.expose_secret().clone())
    })?;
    let toggles: Vec<(&str, bool)> = [
        ("failed_download_handling", args.failed_download_handling),
        ("failed_auto", args.failed_auto),
    ]
    .into_iter()
    .filter_map(|(k, v)| v.map(|v| (k, v)))
    .collect();
    let m = connect(&args.name).await?;
    let mut report = remediate::configure(
        &args.name,
        &m,
        remediate::ConfigureRequest {
            usenet_retention: args.usenet_retention,
            torrent: torrent.as_ref().map(|(c, _)| c),
            toggles: &toggles,
            execute: !dry_run,
        },
    )
    .await?;
    if let Some((_, Some(secret))) = torrent.filter(|_| dry_run) {
        for c in report
            .changes
            .iter_mut()
            .filter(|c| c.key.ends_with("_password"))
        {
            c.target = format!("will be set from secret {secret}");
        }
    }
    Ok(report)
}

const DRY_RUN_PASSWORD: &str = "dry-run-placeholder";

fn torrent_provider(name: &str) -> Result<ClientProvider> {
    Ok(match name {
        "qbittorrent" => ClientProvider::Qbittorrent,
        "deluge" => ClientProvider::Deluge,
        "transmission" => ClientProvider::Transmission,
        "rtorrent" => ClientProvider::Rtorrent,
        "utorrent" => ClientProvider::Utorrent,
        "watchdir" => ClientProvider::Watchdir,
        other => bail!("unknown torrent_client '{other}'"),
    })
}

fn torrent_client(
    args: &ConfigureArgs,
    dry_run: bool,
    get_secret: impl Fn(&str) -> Result<String>,
) -> Result<Option<(ConfiguredDownloadClient, Option<String>)>> {
    let Some(client) = args.torrent_client.as_deref() else {
        return Ok(None);
    };
    let provider = torrent_provider(client)?;
    let username = args.torrent_username.as_deref().filter(|u| !u.is_empty());
    match (provider, username) {
        (ClientProvider::Watchdir, Some(_)) => {
            bail!("torrent_client 'watchdir' takes no torrent_username")
        }
        (ClientProvider::Deluge, None) => {
            bail!("torrent_client 'deluge' needs torrent_username and its password secret")
        }
        _ => {}
    }
    let secret = username.map(|_| {
        args.torrent_password_secret
            .clone()
            .unwrap_or_else(|| "mylar3.torrent_password".to_owned())
    });
    let password = match (&secret, dry_run) {
        (Some(secret), false) => Some(get_secret(secret)?),
        (Some(_), true) => Some(DRY_RUN_PASSWORD.to_owned()),
        (None, _) => None,
    };
    let (directory, client_directory) = if provider == ClientProvider::Watchdir {
        (args.torrent_directory.clone(), None)
    } else {
        (None, args.torrent_directory.clone())
    };
    Ok(Some((
        ConfiguredDownloadClient {
            provider: Some(provider),
            name: client.to_owned(),
            url: args.torrent_url.clone(),
            username: args.torrent_username.clone(),
            password,
            category: args.torrent_category.clone(),
            directory,
            client_directory,
            ..Default::default()
        },
        secret,
    )))
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct BacklogArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(
        description = "Completed-downloads folder as Mylar's container sees it, e.g. `/downloads/completed/comics`."
    )]
    #[arg(long)]
    pub(crate) folder: String,
    #[orca(description = "Threshold for the stuck-at-Snatched count reported alongside.")]
    #[arg(long, default_value_t = DEFAULT_STUCK_HOURS)]
    #[serde(default = "default_stuck_hours")]
    pub(crate) stuck_hours: u32,
}

#[orca_tool(
    id = "01a267e5-fd35-7d58-ae82-302ca1243850",
    domain = "mylar3",
    verb = "backlog.process",
    role = "admin",
    execute_gated = false,
    dry_run_aware = true,
    description = "Have Mylar post-process a completed-downloads folder inside its sab_directory or check_folder and outside its library, reporting the stuck-at-Snatched count alongside."
)]
async fn mylar3_backlog_process(args: BacklogArgs, ctx: &ToolCtx) -> Result<BacklogProcess> {
    const TOOL: &str = "mylar3.backlog.process";
    require_admin(TOOL, ctx)?;
    let m = connect(&args.name).await?;
    remediate::process_backlog(
        &args.name,
        &m,
        &args.folder,
        args.stuck_hours,
        !ctx.dry_run(),
    )
    .await
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct IssueArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(description = "Mylar IssueID; or give `series` and `issue_number`.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) issue_id: Option<String>,
    #[orca(description = "Watchlist series name (exact, case-insensitive) or ComicID.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) series: Option<String>,
    #[orca(
        description = "Issue number within `series`, e.g. `12`; for an annual, its number among the annuals."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) issue_number: Option<String>,
    #[orca(
        description = "Address the series' annual numbered `issue_number` instead of the regular issue."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) annual: bool,
}

#[orca_tool(
    id = "01a267e5-fd35-74d5-acea-f8b9a772d7ed",
    domain = "mylar3",
    verb = "issue.queue",
    role = "admin",
    execute_gated = true,
    description = "Mark an issue Wanted and request a search for it; a story-arc issue id (`StoryArcID_IssueArcID`) also needs `series` and `issue_number` as listed in the arc."
)]
async fn mylar3_issue_queue(args: IssueArgs, ctx: &ToolCtx) -> Result<QueueReport> {
    require_admin("mylar3.issue.queue", ctx)?;
    let m = connect(&args.name).await?;
    let target = issues::resolve(
        &m,
        args.issue_id.as_deref(),
        args.series.as_deref(),
        args.issue_number.as_deref(),
        args.annual,
    )
    .await?;
    issues::queue(&args.name, &m, target).await
}

#[orca_tool(
    id = "01a267e5-fd35-71bf-9d42-ea08c1e1f3f3",
    domain = "mylar3",
    verb = "issue.fail",
    role = "admin",
    execute_gated = true,
    description = "Fail an issue's Snatched release so Mylar's search skips it; the issue stays Failed, and with `failed_auto` Mylar requests a search skipping that release."
)]
async fn mylar3_issue_fail(args: IssueArgs, ctx: &ToolCtx) -> Result<FailReport> {
    require_admin("mylar3.issue.fail", ctx)?;
    let m = connect(&args.name).await?;
    let target = issues::resolve(
        &m,
        args.issue_id.as_deref(),
        args.series.as_deref(),
        args.issue_number.as_deref(),
        args.annual,
    )
    .await?;
    issues::fail(&args.name, &m, target).await
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct WantedArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(description = "Wanted issues to skip.")]
    #[arg(long, default_value_t = 0)]
    #[serde(default)]
    pub(crate) offset: usize,
    #[orca(description = "Wanted issues to return, at most 1000.")]
    #[arg(long, default_value_t = issues::DEFAULT_LIMIT)]
    #[serde(default = "default_wanted_limit")]
    pub(crate) limit: usize,
}

const fn default_wanted_limit() -> usize {
    issues::DEFAULT_LIMIT
}

#[orca_tool(
    id = "01a267e5-fd35-7ca5-b975-8d3b47eb9722",
    domain = "mylar3",
    verb = "wanted.list",
    role = "read",
    description = "List the issues and annuals Mylar has marked Wanted."
)]
async fn mylar3_wanted_list(args: WantedArgs, _ctx: &ToolCtx) -> Result<WantedReport> {
    let m = connect(&args.name).await?;
    issues::wanted(&args.name, &m, args.offset, args.limit).await
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct AuditArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(
        description = "Watchlist series name (exact, case-insensitive) or ComicID; omitted, every series."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) series: Option<String>,
}

#[orca_tool(
    id = "01a267e5-fd35-7511-9d4c-ac3080146054",
    domain = "mylar3",
    verb = "series.audit",
    role = "read",
    description = "Report each watchlist series' missing issues (not Downloaded/Archived/Snatched/Ignored), Snatched in-flight and Ignored issues apart, and gaps in its issue numbering; its annuals get the same treatment in a separate section, without gaps."
)]
async fn mylar3_series_audit(args: AuditArgs, _ctx: &ToolCtx) -> Result<AuditReport> {
    let m = connect(&args.name).await?;
    series::audit(&args.name, &m, args.series.as_deref()).await
}

#[orca_struct(args)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct WantInclude {
    #[orca(
        description = "Also re-queue Snatched issues and annuals, which may still be downloading."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) include_snatched: bool,
    #[orca(description = "Also re-queue issues and annuals marked Ignored.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) include_ignored: bool,
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct SeriesWantArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(
        description = "Watchlist series name (exact, case-insensitive) or ComicID; or give `all`."
    )]
    #[arg(long)]
    #[serde(default)]
    pub(crate) series: Option<String>,
    #[orca(description = "Every watchlist series.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) all: bool,
    #[orca(description = "Lowest issue number to queue, inclusive; any range leaves annuals out.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) from: Option<String>,
    #[orca(description = "Highest issue number to queue, inclusive.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) to: Option<String>,
    #[command(flatten)]
    #[serde(flatten)]
    pub(crate) include: WantInclude,
    #[orca(
        description = "Issues and annuals to queue this run, each one an indexer search; rerun to queue the `remaining`."
    )]
    #[arg(long, default_value_t = default_want_limit())]
    #[serde(default = "default_want_limit")]
    pub(crate) limit: usize,
    #[orca(description = "Milliseconds to wait between searches (minimum 500).")]
    #[arg(long, default_value_t = default_want_pace_ms())]
    #[serde(default = "default_want_pace_ms")]
    pub(crate) pace_ms: u64,
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct SeriesSearchArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(description = "Series name to look up on ComicVine.")]
    #[arg(long)]
    pub(crate) query: String,
}

#[orca_tool(
    id = "01a267e5-fd35-79a4-8436-5976807bc132",
    domain = "mylar3",
    verb = "series.search",
    role = "read",
    description = "Search ComicVine through Mylar for series to add, with each candidate's ComicVine id."
)]
async fn mylar3_series_search(args: SeriesSearchArgs, _ctx: &ToolCtx) -> Result<SearchReport> {
    let m = connect(&args.name).await?;
    watchlist::search(&args.name, &m, &args.query).await
}

#[orca_struct(args)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct AddInclude {
    #[orca(description = "Also re-queue Snatched issues, which may still be downloading.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) include_snatched: bool,
    #[orca(description = "Also re-queue issues marked Ignored.")]
    #[arg(long)]
    #[serde(default)]
    pub(crate) include_ignored: bool,
}

#[orca_struct(args)]
#[derive(Debug)]
pub struct SeriesAddArgs {
    #[orca(description = "Registered mylar3 endpoint name.")]
    #[arg(long)]
    pub(crate) name: String,
    #[orca(
        description = "ComicVine volume ids (`12345`, `4050-12345`, or a ComicVine volume URL, scheme optional), repeated or comma-separated."
    )]
    #[arg(long = "id", required = true, num_args = 1..)]
    pub(crate) ids: Vec<String>,
    #[orca(
        description = "Queue each added series' Wanted, Skipped and Failed issues for search (Snatched and Ignored only with `--include-snatched`/`--include-ignored`), capped by `--limit` and paced by `--pace-ms`."
    )]
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    #[serde(default = "default_true")]
    pub(crate) want: bool,
    #[orca(
        description = "Issues to queue this run across all ids, each one an indexer search; rerun to queue the `remaining`."
    )]
    #[arg(long, default_value_t = default_want_limit())]
    #[serde(default = "default_want_limit")]
    pub(crate) limit: usize,
    #[orca(description = "Milliseconds to wait between searches (minimum 500).")]
    #[arg(long, default_value_t = default_want_pace_ms())]
    #[serde(default = "default_want_pace_ms")]
    pub(crate) pace_ms: u64,
    #[command(flatten)]
    #[serde(flatten)]
    pub(crate) include: AddInclude,
    #[orca(
        description = "New (not yet listed) series to add this run; extra new ids are reported `pending` for a re-run."
    )]
    #[arg(long, default_value_t = default_max_new())]
    #[serde(default = "default_max_new")]
    pub(crate) max_new: usize,
    #[orca(
        description = "Seconds this run may spend waiting on imports and searches (default 1200, at most 3000); ids left when it is reached are reported `pending`."
    )]
    #[arg(long, default_value_t = watchlist::DEFAULT_DEADLINE_SECS)]
    #[serde(default = "default_deadline_secs")]
    pub(crate) deadline_secs: u64,
}

const fn default_max_new() -> usize {
    5
}

const fn default_deadline_secs() -> u64 {
    watchlist::DEFAULT_DEADLINE_SECS
}

const fn default_true() -> bool {
    true
}

const fn default_want_limit() -> usize {
    50
}

const fn default_want_pace_ms() -> u64 {
    2000
}

fn want_pace(pace_ms: u64) -> std::time::Duration {
    std::time::Duration::from_millis(pace_ms).max(media::MIN_REQUEST_PACE)
}

fn want_budget(limit: usize, pace_ms: u64) -> Result<media::Budget> {
    let policy = media::SearchPolicy {
        request_pace_ms: pace_ms,
        ..media::SearchPolicy::default()
    };
    Ok(media::Budget::new(limit, &policy)?)
}

#[orca_tool(
    id = "01a267e5-fd35-769d-b9e7-7fe74df859cb",
    domain = "mylar3",
    verb = "series.add",
    role = "admin",
    execute_gated = false,
    dry_run_aware = true,
    description = "Add series to Mylar's watchlist by ComicVine id, skipping ones already on it, then want their issues; series loaded below ComicVine's issue count report a `shortfall`, series errors and refused issues are counted apart, and work cut off by `max_new`, the search limit or the run deadline is reported `pending` for a re-run."
)]
async fn mylar3_series_add(args: SeriesAddArgs, ctx: &ToolCtx) -> Result<AddReport> {
    require_admin("mylar3.series.add", ctx)?;
    let m = connect(&args.name).await?;
    watchlist::add(
        &args.name,
        &args.ids,
        watchlist::AddRun {
            m: &m,
            mode: watchlist::AddMode {
                want: args.want,
                execute: !ctx.dry_run(),
            },
            poll: watchlist::IMPORT_POLL,
            include: IssueInclude {
                snatched: args.include.include_snatched,
                ignored: args.include.include_ignored,
            },
            max_new: args.max_new,
            deadline: &time::Deadline::after(watchlist::run_deadline(args.deadline_secs)),
        },
        watchlist::WantBudget::new(args.limit, want_pace(args.pace_ms)),
    )
    .await
}

#[orca_tool(
    id = "01a267e5-fd35-70f6-a67c-da855f71b15f",
    domain = "mylar3",
    verb = "series.want",
    role = "admin",
    execute_gated = false,
    dry_run_aware = true,
    description = "Mark the issues and annuals of a series (or all series) not Downloaded/Archived/Snatched/Ignored Wanted and request a search for each; a `from`/`to` range selects issues only and leaves annuals out, counted in `annuals_excluded`."
)]
async fn mylar3_series_want(args: SeriesWantArgs, ctx: &ToolCtx) -> Result<WantReport> {
    require_admin("mylar3.series.want", ctx)?;
    let m = connect(&args.name).await?;
    series::want(
        &args.name,
        &m,
        series::WantRequest {
            series: args.series.as_deref(),
            all: args.all,
            from: args.from.as_deref(),
            to: args.to.as_deref(),
            include: IssueInclude {
                snatched: args.include.include_snatched,
                ignored: args.include.include_ignored,
            },
            execute: !ctx.dry_run(),
        },
        &mut want_budget(args.limit, args.pace_ms)?,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_toolkit::contract::config::{Config, Model, Ports};
    use plugin_toolkit::contract::CallerIdentity;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn ctx(role: Option<&str>) -> ToolCtx {
        let cfg = Arc::new(Config {
            anthropic_api_key: None,
            lmstudio_url: String::new(),
            ollama_url: String::new(),
            default_model: Model::LMStudio {
                id: String::new(),
                url: String::new(),
            },
            app_dir: PathBuf::from("/nonexistent"),
            memory_root: PathBuf::from("/nonexistent"),
            db_path: PathBuf::from("/nonexistent/orca.db"),
            ports: Ports::default(),
        });
        let ctx = ToolCtx::new(cfg);
        match role {
            Some(role) => ctx.with_auth(CallerIdentity {
                user_id: "u".into(),
                username: "op".into(),
                role: role.into(),
                can_mutate: true,
            }),
            None => ctx,
        }
    }

    fn dry_ctx(role: Option<&str>, dry_run: bool) -> ToolCtx {
        let mut ctx = ctx(role);
        ctx.set_dry_run(dry_run);
        ctx
    }

    #[test]
    fn writes_act_by_default_and_honour_dry_run() {
        let aware = plugin_toolkit::tool_registry::registered_tools()
            .iter()
            .filter(|t| t.dry_run_aware())
            .map(|t| t.name())
            .collect::<Vec<_>>();
        for n in [
            "mylar3.snatched.resolve",
            "mylar3.configure",
            "mylar3.backlog.process",
            "mylar3.series.add",
            "mylar3.series.want",
        ] {
            assert!(aware.contains(&n), "{n}");
        }
    }

    #[tokio::test]
    async fn configure_requires_admin_with_and_without_dry_run() {
        for (role, dry_run) in [
            (Some("user"), false),
            (Some("user"), true),
            (None, false),
            (None, true),
        ] {
            let args = ConfigureArgs {
                name: "m".into(),
                usenet_retention: None,
                torrent_client: None,
                torrent_url: None,
                torrent_username: None,
                torrent_password_secret: None,
                torrent_category: None,
                torrent_directory: None,
                failed_download_handling: None,
                failed_auto: None,
            };
            let err = mylar3_configure(args, &dry_ctx(role, dry_run))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.starts_with("mylar3.configure"), "{err}");
        }
    }

    #[test]
    fn torrent_provider_names() {
        assert_eq!(
            torrent_provider("qbittorrent").unwrap(),
            ClientProvider::Qbittorrent
        );
        assert_eq!(
            torrent_provider("watchdir").unwrap(),
            ClientProvider::Watchdir
        );
        assert!(torrent_provider("sabnzbd").is_err());
    }

    fn torrent_args(username: Option<&str>, secret: Option<&str>) -> ConfigureArgs {
        ConfigureArgs {
            name: "m".into(),
            usenet_retention: None,
            torrent_client: Some("qbittorrent".into()),
            torrent_url: Some("http://10.0.0.16:8080".into()),
            torrent_username: username.map(str::to_owned),
            torrent_password_secret: secret.map(str::to_owned),
            torrent_category: None,
            torrent_directory: None,
            failed_download_handling: None,
            failed_auto: None,
        }
    }

    fn vault(name: &str) -> Result<String> {
        match name {
            "mylar3.torrent_password" => Ok("DEFAULT".into()),
            "mylar3.m.torrent_password" => Ok("SCOPED".into()),
            other => bail!("no secret named '{other}'"),
        }
    }

    #[test]
    fn torrent_client_reads_the_plugin_scoped_secret_by_default() {
        let (c, secret) = torrent_client(&torrent_args(Some("admin"), None), false, vault)
            .unwrap()
            .unwrap();
        assert_eq!(secret.as_deref(), Some("mylar3.torrent_password"));
        assert_eq!(c.password.as_deref(), Some("DEFAULT"));
    }

    #[test]
    fn torrent_client_reads_an_explicit_secret() {
        let args = torrent_args(Some("admin"), Some("mylar3.m.torrent_password"));
        let (c, _) = torrent_client(&args, false, vault).unwrap().unwrap();
        assert_eq!(c.password.as_deref(), Some("SCOPED"));
    }

    #[test]
    fn torrent_client_fails_on_a_missing_secret() {
        let args = torrent_args(Some("admin"), Some("absent"));
        let err = torrent_client(&args, false, vault).unwrap_err().to_string();
        assert!(err.contains("absent"), "{err}");
    }

    #[test]
    fn torrent_client_dry_run_does_not_read_the_secret() {
        let args = torrent_args(Some("admin"), Some("absent"));
        let (c, secret) = torrent_client(&args, true, |_| bail!("read on dry run"))
            .unwrap()
            .unwrap();
        assert_eq!(secret.as_deref(), Some("absent"));
        assert_eq!(c.password.as_deref(), Some(DRY_RUN_PASSWORD));
    }

    #[test]
    fn torrent_client_without_username_sets_no_credentials() {
        let (c, secret) = torrent_client(&torrent_args(None, None), false, |_| {
            bail!("read without a username")
        })
        .unwrap()
        .unwrap();
        assert!(secret.is_none() && c.username.is_none() && c.password.is_none());
    }

    #[test]
    fn torrent_client_rejects_credentials_it_cannot_use_before_the_secret() {
        let no_read = |_: &str| -> Result<String> { bail!("secret read") };
        let mut args = torrent_args(Some("admin"), None);
        args.torrent_client = Some("watchdir".into());
        let err = torrent_client(&args, false, no_read)
            .unwrap_err()
            .to_string();
        assert!(err.contains("takes no torrent_username"), "{err}");
        let mut args = torrent_args(None, None);
        args.torrent_client = Some("deluge".into());
        let err = torrent_client(&args, false, no_read)
            .unwrap_err()
            .to_string();
        assert!(err.contains("needs torrent_username"), "{err}");
    }

    #[test]
    fn torrent_client_watchdir_uses_the_directory() {
        let mut args = torrent_args(None, None);
        args.torrent_client = Some("watchdir".into());
        args.torrent_directory = Some("/watch".into());
        let (c, _) = torrent_client(&args, false, vault).unwrap().unwrap();
        assert_eq!(c.provider, Some(ClientProvider::Watchdir));
        assert_eq!(c.directory.as_deref(), Some("/watch"));
        assert!(c.client_directory.is_none());
    }

    #[tokio::test]
    async fn backlog_requires_admin_with_and_without_dry_run() {
        for (role, dry_run) in [
            (Some("user"), false),
            (Some("user"), true),
            (None, false),
            (None, true),
        ] {
            let args = BacklogArgs {
                name: "m".into(),
                folder: "/downloads/complete".into(),
                stuck_hours: DEFAULT_STUCK_HOURS,
            };
            let err = mylar3_backlog_process(args, &dry_ctx(role, dry_run))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.starts_with("mylar3.backlog.process"), "{err}");
        }
    }

    #[tokio::test]
    async fn resolve_requires_admin_with_and_without_dry_run() {
        for (role, dry_run) in [
            (Some("user"), false),
            (Some("user"), true),
            (None, false),
            (None, true),
        ] {
            let args = ResolveArgs {
                name: "m".into(),
                stuck_hours: DEFAULT_STUCK_HOURS,
                include_missing: false,
                missing_after_days: reconcile::DEFAULT_MISSING_AFTER_DAYS,
            };
            let err = mylar3_snatched_resolve(args, &dry_ctx(role, dry_run))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.starts_with("mylar3.snatched.resolve"), "{err}");
        }
    }

    #[tokio::test]
    async fn issue_writes_require_admin() {
        for role in [Some("user"), None] {
            let args = || IssueArgs {
                name: "m".into(),
                issue_id: Some("1".into()),
                series: None,
                issue_number: None,
                annual: false,
            };
            let err = mylar3_issue_queue(args(), &ctx(role))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.starts_with("mylar3.issue.queue"), "{err}");
            let err = mylar3_issue_fail(args(), &ctx(role))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.starts_with("mylar3.issue.fail"), "{err}");
        }
    }

    #[tokio::test]
    async fn series_add_requires_admin_with_and_without_dry_run() {
        for (role, dry_run) in [
            (Some("user"), false),
            (Some("user"), true),
            (None, false),
            (None, true),
        ] {
            let args = SeriesAddArgs {
                name: "m".into(),
                ids: vec!["1".into()],
                want: true,
                limit: 50,
                pace_ms: 0,
                include: AddInclude::default(),
                max_new: 5,
                deadline_secs: 60,
            };
            let err = mylar3_series_add(args, &dry_ctx(role, dry_run))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.starts_with("mylar3.series.add"), "{err}");
        }
    }

    #[tokio::test]
    async fn series_want_requires_admin_with_and_without_dry_run() {
        for (role, dry_run) in [
            (Some("user"), false),
            (Some("user"), true),
            (None, false),
            (None, true),
        ] {
            let args = SeriesWantArgs {
                name: "m".into(),
                series: None,
                all: true,
                from: None,
                to: None,
                include: WantInclude::default(),
                limit: 50,
                pace_ms: 0,
            };
            let err = mylar3_series_want(args, &dry_ctx(role, dry_run))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.starts_with("mylar3.series.want"), "{err}");
        }
    }
}
