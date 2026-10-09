//! mylar3 as an acquisition consumer (orca#796): it applies a download client
//! that orca core has already resolved, ids and secrets turned into plain
//! values, through [`write::apply`]. The types mirror the core contract until
//! the seam lands; indexers reach mylar3 through Prowlarr, not here.

use plugin_toolkit::prelude::*;
use plugin_toolkit::reqwest::Url;

use crate::api::{ConfigIni, Mylar};
use crate::write::{self, Providers, SettingChange, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Usenet,
    Torrent,
}

pub fn supported_protocols() -> &'static [Protocol] {
    &[Protocol::Usenet, Protocol::Torrent]
}

/// The client category mylar3 files its downloads under, per media type.
pub fn category_map(media_type: &str) -> Option<&'static str> {
    (media_type == "comics").then_some("comics")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientProvider {
    Sabnzbd,
    Nzbget,
    Blackhole,
    Qbittorrent,
    Deluge,
    Transmission,
    Rtorrent,
    Utorrent,
    Watchdir,
}

impl ClientProvider {
    pub fn protocol(self) -> Protocol {
        match self {
            ClientProvider::Sabnzbd | ClientProvider::Nzbget | ClientProvider::Blackhole => {
                Protocol::Usenet
            }
            _ => Protocol::Torrent,
        }
    }

    /// `nzb_downloader` / `torrent_downloader` value selecting this client.
    fn selector(self) -> (&'static str, &'static str) {
        match self {
            ClientProvider::Sabnzbd => ("nzb_downloader", "0"),
            ClientProvider::Nzbget => ("nzb_downloader", "1"),
            ClientProvider::Blackhole => ("nzb_downloader", "2"),
            ClientProvider::Watchdir => ("torrent_downloader", "0"),
            ClientProvider::Utorrent => ("torrent_downloader", "1"),
            ClientProvider::Rtorrent => ("torrent_downloader", "2"),
            ClientProvider::Transmission => ("torrent_downloader", "3"),
            ClientProvider::Deluge => ("torrent_downloader", "4"),
            ClientProvider::Qbittorrent => ("torrent_downloader", "5"),
        }
    }
}

/// A download client as core hands it over: every reference resolved, secrets
/// in plain text. Empty strings count as absent.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ResolvedDownloadClient {
    pub provider: Option<ClientProvider>,
    pub name: String,
    /// Base URL, e.g. `http://10.0.0.15:8080`.
    pub url: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub api_key: Option<String>,
    /// Client category or label; defaults to [`category_map`]`("comics")`.
    pub category: Option<String>,
    /// Folder the client completes into (or the blackhole/watch folder), as
    /// Mylar's container sees it.
    pub directory: Option<String>,
    pub priority: Option<String>,
}

/// Keeps secrets out of logs and panics.
impl std::fmt::Debug for ResolvedDownloadClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedDownloadClient")
            .field("provider", &self.provider)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("category", &self.category)
            .field("directory", &self.directory)
            .field("priority", &self.priority)
            .finish()
    }
}

/// [`plan`]'s result: the settings to write, planned against `before`.
#[derive(Debug, Clone)]
pub struct ClientDiff {
    pub name: String,
    pub changes: Vec<SettingChange>,
    /// Fields the client supplied that mylar3 has no setting for.
    pub ignored: Vec<String>,
    before: ConfigIni,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientApply {
    pub name: String,
    /// Secret keys' values are redacted.
    pub changes: Vec<SettingChange>,
    pub ignored: Vec<String>,
    pub in_sync: bool,
    /// Mylar accepted the settings form.
    pub applied: bool,
    /// A re-read after the write shows every change and nothing else moved
    /// (Mylar's in-memory settings, not proof of the `config.ini` write).
    pub verified: bool,
    /// What verification accepted without being sure of, e.g. Mylar ranking
    /// providers differently than predicted.
    pub notes: Vec<String>,
    pub dry_run: bool,
}

fn present(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// `http(s)://host[:port]` split for NZBGet, which stores the port apart.
fn split_port(url: &str) -> Result<(String, String)> {
    let u = Url::parse(url).map_err(|_| anyhow!("url is not a valid URL"))?;
    if !matches!(u.scheme(), "http" | "https") {
        bail!("url must be http:// or https://");
    }
    if u.path() != "/" && !u.path().is_empty() {
        bail!("url must not carry a path; mylar3's nzbget_sub is not set by this tool");
    }
    let host = u.host_str().ok_or_else(|| anyhow!("url has no host"))?;
    let port = u
        .port_or_known_default()
        .ok_or_else(|| anyhow!("url has no port"))?;
    Ok((format!("{}://{host}", u.scheme()), port.to_string()))
}

/// Deluge's `host:port`: Mylar splits the setting on `:`, so no scheme.
fn host_port(url: &str) -> Result<String> {
    let with_scheme = if url.contains("://") {
        url.to_string()
    } else {
        format!("http://{url}")
    };
    let u = Url::parse(&with_scheme).map_err(|_| anyhow!("url is not host:port or a URL"))?;
    let host = u.host_str().ok_or_else(|| anyhow!("url has no host"))?;
    let port = u.port().ok_or_else(|| anyhow!("url has no port"))?;
    Ok(format!("{host}:{port}"))
}

/// `(key, value)` settings, in posting order.
type Targets = Vec<(&'static str, String)>;

/// The settings `client` maps to, plus the supplied fields with no mylar3
/// setting.
fn targets(client: &ResolvedDownloadClient) -> Result<(Targets, Vec<String>)> {
    use ClientProvider::*;
    let provider = client
        .provider
        .ok_or_else(|| anyhow!("download client '{}' has no provider", client.name))?;
    let url = present(&client.url);
    let need_url = || url.ok_or_else(|| anyhow!("{provider:?} needs a url"));
    let need_dir =
        || present(&client.directory).ok_or_else(|| anyhow!("{provider:?} needs a directory"));
    let category = present(&client.category)
        .map(str::to_string)
        .or_else(|| category_map("comics").map(str::to_string));
    let mut t: Vec<(&'static str, String)> = Vec::new();
    let mut used = vec!["provider", "name"];
    let mut put = |key: &'static str, value: Option<&str>, field: &'static str| {
        if let Some(v) = value {
            t.push((key, v.to_string()));
            used.push(field);
        }
    };
    match provider {
        Sabnzbd => {
            put("sab_host", Some(need_url()?), "url");
            let key =
                present(&client.api_key).ok_or_else(|| anyhow!("Sabnzbd needs an api_key"))?;
            put("sab_apikey", Some(key), "api_key");
            put("sab_username", present(&client.username), "username");
            put("sab_password", present(&client.password), "password");
            put("sab_category", category.as_deref(), "category");
            put("sab_priority", present(&client.priority), "priority");
            if let Some(dir) = present(&client.directory) {
                put("sab_directory", Some(dir), "directory");
                put("sab_to_mylar", Some("True"), "directory");
            }
        }
        Nzbget => {
            let (host, port) = split_port(need_url()?)?;
            put("nzbget_host", Some(&host), "url");
            put("nzbget_port", Some(&port), "url");
            put("nzbget_username", present(&client.username), "username");
            put("nzbget_password", present(&client.password), "password");
            put("nzbget_category", category.as_deref(), "category");
            put("nzbget_priority", present(&client.priority), "priority");
            put("nzbget_directory", present(&client.directory), "directory");
        }
        Blackhole => put("blackhole_dir", Some(need_dir()?), "directory"),
        Qbittorrent => {
            put("qbittorrent_host", Some(need_url()?), "url");
            put(
                "qbittorrent_username",
                present(&client.username),
                "username",
            );
            put(
                "qbittorrent_password",
                present(&client.password),
                "password",
            );
            put("qbittorrent_label", category.as_deref(), "category");
            put(
                "qbittorrent_folder",
                present(&client.directory),
                "directory",
            );
        }
        Deluge => {
            put("deluge_host", Some(&host_port(need_url()?)?), "url");
            put("deluge_username", present(&client.username), "username");
            put("deluge_password", present(&client.password), "password");
            put("deluge_label", category.as_deref(), "category");
            put(
                "deluge_download_directory",
                present(&client.directory),
                "directory",
            );
        }
        Transmission => {
            put("transmission_host", Some(need_url()?), "url");
            put(
                "transmission_username",
                present(&client.username),
                "username",
            );
            put(
                "transmission_password",
                present(&client.password),
                "password",
            );
            put(
                "transmission_directory",
                present(&client.directory),
                "directory",
            );
        }
        Rtorrent => {
            put("rtorrent_host", Some(need_url()?), "url");
            put("rtorrent_username", present(&client.username), "username");
            put("rtorrent_password", present(&client.password), "password");
            put("rtorrent_label", category.as_deref(), "category");
            put(
                "rtorrent_directory",
                present(&client.directory),
                "directory",
            );
        }
        Utorrent => {
            put("utorrent_host", Some(need_url()?), "url");
            put("utorrent_username", present(&client.username), "username");
            put("utorrent_password", present(&client.password), "password");
            put("utorrent_label", category.as_deref(), "category");
        }
        Watchdir => {
            put("local_watchdir", Some(need_dir()?), "directory");
            put("torrent_local", Some("True"), "directory");
        }
    }
    let (selector, value) = provider.selector();
    t.push((selector, value.to_string()));
    if provider.protocol() == Protocol::Torrent {
        t.push(("enable_torrents", "True".to_string()));
    }
    let supplied = [
        ("url", present(&client.url).is_some()),
        ("username", present(&client.username).is_some()),
        ("password", present(&client.password).is_some()),
        ("api_key", present(&client.api_key).is_some()),
        ("category", present(&client.category).is_some()),
        ("directory", present(&client.directory).is_some()),
        ("priority", present(&client.priority).is_some()),
    ];
    let ignored = supplied
        .into_iter()
        .filter(|(field, given)| *given && !used.contains(field))
        .map(|(field, _)| field.to_string())
        .collect();
    Ok((t, ignored))
}

/// The settings `client` changes, against Mylar's current `ini`.
pub fn plan(ini: &ConfigIni, client: &ResolvedDownloadClient) -> Result<ClientDiff> {
    let (targets, ignored) = targets(client)?;
    let changes = targets
        .into_iter()
        .filter(|(key, value)| !write::is_stored(ini, key, value))
        .map(|(key, value)| SettingChange {
            key: key.to_string(),
            current: ini.get(key).map(str::to_string),
            target: value,
            reason: format!("download client '{}'", client.name),
        })
        .collect();
    Ok(ClientDiff {
        name: client.name.clone(),
        changes,
        ignored,
        before: ini.clone(),
    })
}

/// Report `diff`; with `execute`, write it through [`write::apply`].
pub async fn apply(m: &Mylar, diff: &ClientDiff, execute: bool) -> Result<ClientApply> {
    let mut report = ClientApply {
        name: diff.name.clone(),
        changes: diff.changes.iter().map(SettingChange::redacted).collect(),
        ignored: diff.ignored.clone(),
        in_sync: diff.changes.is_empty(),
        applied: false,
        verified: false,
        notes: Vec::new(),
        dry_run: !execute,
    };
    if !execute || diff.changes.is_empty() {
        return Ok(report);
    }
    let w = Write {
        changes: diff.changes.clone(),
        providers: Providers::parse(&diff.before)?,
    };
    report.notes = write::apply(m, &diff.before, &w).await?;
    report.applied = true;
    report.verified = true;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::*;
    use plugin_toolkit::scrub;

    fn client(provider: ClientProvider) -> ResolvedDownloadClient {
        ResolvedDownloadClient {
            provider: Some(provider),
            name: "dl".into(),
            ..Default::default()
        }
    }

    fn sab(url: &str, key: &str) -> ResolvedDownloadClient {
        ResolvedDownloadClient {
            url: Some(url.into()),
            api_key: Some(key.into()),
            directory: Some("/downloads/complete".into()),
            ..client(ClientProvider::Sabnzbd)
        }
    }

    fn keys(diff: &ClientDiff) -> Vec<(&str, &str)> {
        diff.changes
            .iter()
            .map(|c| (c.key.as_str(), c.target.as_str()))
            .collect()
    }

    fn targets_of(c: &ResolvedDownloadClient) -> Vec<(&'static str, String)> {
        targets(c).unwrap().0
    }

    #[test]
    fn contract_basics() {
        assert_eq!(
            supported_protocols(),
            &[Protocol::Usenet, Protocol::Torrent]
        );
        assert_eq!(category_map("comics"), Some("comics"));
        assert_eq!(category_map("movies"), None);
    }

    #[test]
    fn sab_plan_changes_only_what_differs_in_stored_form() {
        let ini = ini(&table(&[]));
        // Same host without scheme and with a trailing slash stores identically.
        let diff = plan(&ini, &sab("10.0.0.15:8080/", "SABKEY")).unwrap();
        assert_eq!(
            keys(&diff),
            vec![("sab_category", "comics"), ("sab_to_mylar", "True")]
        );
        assert!(diff.ignored.is_empty());

        let encrypted = ini_with(&[("sab_apikey", "^~$z$S0VZMXNhbHRzYWx0")]);
        let diff = plan(&encrypted, &sab("http://10.0.0.15:8080", "KEY1")).unwrap();
        assert!(!keys(&diff).iter().any(|(k, _)| *k == "sab_apikey"));
    }

    fn ini_with(overrides: &[(&str, &str)]) -> ConfigIni {
        ini(&table(overrides))
    }

    #[test]
    fn nzbget_splits_the_port_and_refuses_paths() {
        let c = ResolvedDownloadClient {
            url: Some("https://nzb.example:6789".into()),
            username: Some("nzb".into()),
            password: Some("PW".into()),
            ..client(ClientProvider::Nzbget)
        };
        assert_eq!(
            targets_of(&c),
            vec![
                ("nzbget_host", "https://nzb.example".to_string()),
                ("nzbget_port", "6789".to_string()),
                ("nzbget_username", "nzb".to_string()),
                ("nzbget_password", "PW".to_string()),
                ("nzbget_category", "comics".to_string()),
                ("nzb_downloader", "1".to_string()),
            ]
        );
        let bad = |url: &str| {
            let c = ResolvedDownloadClient {
                url: Some(url.into()),
                ..client(ClientProvider::Nzbget)
            };
            targets(&c).unwrap_err().to_string()
        };
        assert!(bad("https://nzb.example:6789/nzbget").contains("path"));
        assert!(bad("ftp://nzb.example:6789").contains("http"));
    }

    #[test]
    fn deluge_stores_bare_host_port() {
        for url in ["http://10.0.0.20:58846", "10.0.0.20:58846"] {
            let c = ResolvedDownloadClient {
                url: Some(url.into()),
                ..client(ClientProvider::Deluge)
            };
            assert_eq!(
                targets_of(&c)[0],
                ("deluge_host", "10.0.0.20:58846".to_string()),
                "{url}"
            );
        }
        let c = ResolvedDownloadClient {
            url: Some("10.0.0.20".into()),
            ..client(ClientProvider::Deluge)
        };
        assert!(targets(&c).unwrap_err().to_string().contains("port"));
    }

    #[test]
    fn torrent_clients_select_themselves_and_enable_torrents() {
        let c = ResolvedDownloadClient {
            url: Some("http://10.0.0.16:8080".into()),
            username: Some("admin".into()),
            password: Some("PW".into()),
            directory: Some("/downloads/torrents".into()),
            ..client(ClientProvider::Qbittorrent)
        };
        assert_eq!(
            targets_of(&c),
            vec![
                ("qbittorrent_host", "http://10.0.0.16:8080".to_string()),
                ("qbittorrent_username", "admin".to_string()),
                ("qbittorrent_password", "PW".to_string()),
                ("qbittorrent_label", "comics".to_string()),
                ("qbittorrent_folder", "/downloads/torrents".to_string()),
                ("torrent_downloader", "5".to_string()),
                ("enable_torrents", "True".to_string()),
            ]
        );
        for (provider, value) in [
            (ClientProvider::Utorrent, "1"),
            (ClientProvider::Rtorrent, "2"),
            (ClientProvider::Transmission, "3"),
            (ClientProvider::Deluge, "4"),
        ] {
            let c = ResolvedDownloadClient {
                url: Some("http://h:1".into()),
                ..client(provider)
            };
            assert!(
                targets_of(&c).contains(&("torrent_downloader", value.to_string())),
                "{provider:?}"
            );
        }
    }

    #[test]
    fn folder_clients_need_a_directory_and_report_ignored_fields() {
        let c = ResolvedDownloadClient {
            url: Some("http://unused:1".into()),
            directory: Some("/watch".into()),
            ..client(ClientProvider::Watchdir)
        };
        let (t, ignored) = targets(&c).unwrap();
        assert_eq!(
            t,
            vec![
                ("local_watchdir", "/watch".to_string()),
                ("torrent_local", "True".to_string()),
                ("torrent_downloader", "0".to_string()),
                ("enable_torrents", "True".to_string()),
            ]
        );
        assert_eq!(ignored, vec!["url".to_string()]);
        assert!(targets(&client(ClientProvider::Blackhole))
            .unwrap_err()
            .to_string()
            .contains("directory"));

        let c = ResolvedDownloadClient {
            url: Some("http://t:9091".into()),
            category: Some("comics".into()),
            priority: Some("High".into()),
            ..client(ClientProvider::Transmission)
        };
        assert_eq!(
            targets(&c).unwrap().1,
            vec!["category".to_string(), "priority".to_string()]
        );
    }

    #[test]
    fn refuses_incomplete_clients() {
        let no_provider = ResolvedDownloadClient {
            name: "x".into(),
            ..Default::default()
        };
        assert!(targets(&no_provider)
            .unwrap_err()
            .to_string()
            .contains("no provider"));
        let no_key = ResolvedDownloadClient {
            url: Some("http://s:8080".into()),
            ..client(ClientProvider::Sabnzbd)
        };
        assert!(targets(&no_key)
            .unwrap_err()
            .to_string()
            .contains("api_key"));
        let blank_key = ResolvedDownloadClient {
            api_key: Some("  ".into()),
            ..no_key.clone()
        };
        assert!(targets(&blank_key).is_err());
        assert!(targets(&client(ClientProvider::Qbittorrent))
            .unwrap_err()
            .to_string()
            .contains("url"));
    }

    #[test]
    fn debug_withholds_secrets() {
        let c = ResolvedDownloadClient {
            password: Some("PW123".into()),
            ..sab("http://s", "KEY123")
        };
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("PW123") && !dbg.contains("KEY123"), "{dbg}");
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn client_diff_debug_withholds_secrets() {
        let diff = plan(&ini(&table(&[])), &sab("http://s:8080", "NEWSECRET")).unwrap();
        let dbg = format!("{diff:?}");
        for secret in ["NEWSECRET", "SABKEY", "CVKEY", "KEY1", "TKEY", "GTOKEN"] {
            assert!(!dbg.contains(secret), "{secret} in {dbg}");
        }
    }

    #[tokio::test]
    async fn dry_run_writes_nothing_and_redacts_secrets() {
        let before = table(&[]);
        let server = server(std::slice::from_ref(&before), ok()).await;
        let diff = plan(&ini(&before), &sab("http://10.0.0.99:8080", "NEWSECRET")).unwrap();
        let r = apply(&mylar(&server), &diff, false).await.unwrap();
        assert!(r.dry_run && !r.applied && !r.in_sync);
        let key = r.changes.iter().find(|c| c.key == "sab_apikey").unwrap();
        assert_eq!(key.target, scrub::REDACTED);
        assert_eq!(key.current.as_deref(), Some(scrub::REDACTED));
        let host = r.changes.iter().find(|c| c.key == "sab_host").unwrap();
        assert_eq!(host.target, "http://10.0.0.99:8080");
        assert_eq!(writes(&server).await, 0);
    }

    #[tokio::test]
    async fn execute_posts_exactly_the_client_fields() {
        let before = table(&[]);
        let after = table(&[
            ("sab_host", "http://10.0.0.99:8080/"),
            ("sab_apikey", "NEWSECRET"),
            ("sab_category", "comics"),
            ("sab_to_mylar", "True"),
        ]);
        let server = server(&[before.clone(), after], ok()).await;
        let diff = plan(&ini(&before), &sab("http://10.0.0.99:8080/", "NEWSECRET")).unwrap();
        let r = apply(&mylar(&server), &diff, true).await.unwrap();
        assert!(r.applied && r.verified);

        let form = posted_form(&server).await;
        let b = ini(&before);
        let planned = ["sab_host", "sab_apikey", "sab_category", "sab_to_mylar"];
        for (k, v) in &form {
            if k.starts_with("newznab_") || k.starts_with("torznab_") {
                continue;
            }
            match k.as_str() {
                "sab_host" => assert_eq!(v, "http://10.0.0.99:8080/"),
                "sab_apikey" => assert_eq!(v, "NEWSECRET"),
                "sab_category" => assert_eq!(v, "comics"),
                "sab_to_mylar" => assert_eq!(v, "True"),
                _ => assert_eq!(Some(v), b.0.get(k), "{k} re-posted changed"),
            }
        }
        for k in planned {
            assert_eq!(form.iter().filter(|(f, _)| f == k).count(), 1, "{k}");
        }
        assert!(form.contains(&("newznab_apikey4".to_string(), "KEY2".to_string())));
    }

    #[tokio::test]
    async fn execute_failure_withholds_the_secret() {
        let before = table(&[]);
        let server = server(std::slice::from_ref(&before), ok()).await;
        let diff = plan(&ini(&before), &sab("http://10.0.0.15:8080", "NEWSECRET")).unwrap();
        let err = apply(&mylar(&server), &diff, true)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("sab_apikey (value withheld)"), "{err}");
        assert!(
            !err.contains("NEWSECRET") && !err.contains("SABKEY"),
            "{err}"
        );
    }

    #[test]
    fn saved_value_in_posted_form_is_in_sync() {
        let saved = ini_with(&[
            ("sab_host", "http://10.0.0.15:8080/"),
            ("sab_category", "comics"),
            ("sab_to_mylar", "True"),
        ]);
        let diff = plan(&saved, &sab("http://10.0.0.15:8080", "SABKEY")).unwrap();
        assert!(diff.changes.is_empty(), "{:?}", keys(&diff));
    }

    #[tokio::test]
    async fn execute_reports_write_notes() {
        let order = |o: &str| {
            table(&[
                (
                    "extra_newznabs",
                    "NZBGeek, https://api.nzbgeek.info, 0, KEY1, , 1, 1, DOGnzb, https://api.dognzb.cr, 1, KEY2, 7030#7020, 1, 4",
                ),
                ("provider_order", o),
            ])
        };
        let before = order("0, NZBGeek, 1, DOGnzb");
        let mut after = order("0, DOGnzb, 1, NZBGeek");
        for (k, v) in [
            ("sab_host", "http://10.0.0.99:8080"),
            ("sab_apikey", "NEWSECRET"),
            ("sab_category", "comics"),
            ("sab_to_mylar", "True"),
        ] {
            set(&mut after, k, v);
        }
        let server = server(&[before.clone(), after], ok()).await;
        let diff = plan(&ini(&before), &sab("http://10.0.0.99:8080", "NEWSECRET")).unwrap();
        let r = apply(&mylar(&server), &diff, true).await.unwrap();
        assert!(r.verified, "{r:?}");
        assert_eq!(r.notes.len(), 1, "{:?}", r.notes);
        assert!(r.notes[0].contains("same providers"), "{:?}", r.notes);
    }

    #[tokio::test]
    async fn in_sync_client_writes_nothing_on_execute() {
        let before = table(&[("sab_category", "comics"), ("sab_to_mylar", "True")]);
        let server = server(std::slice::from_ref(&before), ok()).await;
        let diff = plan(&ini(&before), &sab("http://10.0.0.15:8080", "SABKEY")).unwrap();
        let r = apply(&mylar(&server), &diff, true).await.unwrap();
        assert!(r.in_sync && !r.applied);
        assert_eq!(writes(&server).await, 0);
    }
}
