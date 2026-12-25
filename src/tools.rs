use plugin_toolkit::prelude::*;

use crate::acquisition::{ClientProvider, ConfiguredDownloadClient};
use crate::api::Mylar;
use crate::logs;
pub use crate::logs::LogsReport;
use crate::reconcile;
pub use crate::reconcile::ReconcileReport;
use crate::remediate;
pub use crate::remediate::{BacklogProcess, ConfigureReport};
use crate::status;
pub use crate::status::StatusReport;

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
pub struct Mylar3StatusArgs {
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
async fn mylar3_status(args: Mylar3StatusArgs, _ctx: &ToolCtx) -> Result<StatusReport> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_toolkit::contract::config::Config;
    use plugin_toolkit::contract::CallerIdentity;
    use std::path::Path;
    use std::sync::Arc;

    fn ctx(role: Option<&str>) -> ToolCtx {
        let cfg = Arc::new(Config::under(Path::new("/nonexistent")));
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
        for n in ["mylar3.configure", "mylar3.backlog.process"] {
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
}
