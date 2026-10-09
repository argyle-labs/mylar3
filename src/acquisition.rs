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
    /// A folder as Mylar's container sees it: where SABnzbd/NZBGet complete
    /// into (`sab_directory`, `nzbget_directory`), or the blackhole/watch
    /// folder (`blackhole_dir`, `local_watchdir`).
    pub directory: Option<String>,
    /// The folder a torrent client saves into, as the client sees it:
    /// `qbittorrent_folder`, `deluge_download_directory`,
    /// `transmission_directory`, `rtorrent_directory`.
    pub client_directory: Option<String>,
    pub priority: Option<String>,
}

/// Keeps secrets out of logs and panics.
impl std::fmt::Debug for ResolvedDownloadClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedDownloadClient")
            .field("provider", &self.provider)
            .field("name", &self.name)
            .field(
                "url",
                &self
                    .url
                    .as_deref()
                    .map(|u| if u.contains('@') { "<redacted>" } else { u }),
            )
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("category", &self.category)
            .field("directory", &self.directory)
            .field("client_directory", &self.client_directory)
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
    /// (the configparser values Mylar writes to `config.ini`, not proof the
    /// file write reached disk).
    pub verified: bool,
    /// What verification accepted without being sure of, e.g. Mylar ranking
    /// providers differently than predicted.
    pub notes: Vec<String>,
    pub dry_run: bool,
}

fn present(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// `priority` values Mylar's SABnzbd and NZBGet senders map (`search.py`,
/// `nzbget.py`); anything else sends no priority or fails the send.
const SAB_PRIORITIES: &[&str] = &["Default", "Low", "Normal", "High", "Paused"];
const NZBGET_PRIORITIES: &[&str] = &[
    "Default",
    "Normal",
    "Low",
    "High",
    "Very High",
    "Force",
    "Paused",
];

fn priority<'a>(value: Option<&'a str>, accepted: &[&str]) -> Result<Option<&'a str>> {
    match value {
        Some(p) if !accepted.contains(&p) => {
            bail!("priority must be one of {}", accepted.join(", "))
        }
        _ => Ok(value),
    }
}

/// Credentials belong in the username/password settings; in the url they
/// would be stored under a key no redaction covers.
fn refuse_userinfo(url: &str) -> Result<()> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        bail!("url must not carry credentials (user:pass@); give username and password");
    }
    Ok(())
}

fn http_url(url: &str) -> Result<Url> {
    let u = Url::parse(url).map_err(|_| anyhow!("url is not a valid URL"))?;
    if !matches!(u.scheme(), "http" | "https") {
        bail!("url must be http:// or https://");
    }
    if u.host_str().is_none() {
        bail!("url has no host");
    }
    Ok(u)
}

fn has_path(u: &Url) -> bool {
    !matches!(u.path(), "" | "/") || u.query().is_some()
}

/// `(nzbget_host, nzbget_port, nzbget_sub)`: Mylar builds NZBGet's URL as
/// `host:port` + the sub path + `/xmlrpc`.
fn nzbget_url(url: &str) -> Result<(String, String, String)> {
    let u = http_url(url)?;
    if u.query().is_some() || u.fragment().is_some() {
        bail!("NZBGet url must not carry a query or fragment");
    }
    let host = u.host_str().ok_or_else(|| anyhow!("url has no host"))?;
    let port = u
        .port_or_known_default()
        .ok_or_else(|| anyhow!("url has no port"))?;
    let sub = u.path().trim_end_matches('/').to_string();
    Ok((format!("{}://{host}", u.scheme()), port.to_string(), sub))
}

/// transmissionrpc uses a URL with a scheme verbatim, adding
/// `/transmission/rpc` only to a bare `host:port`.
fn transmission_url(url: &str) -> Result<String> {
    let u = http_url(url)?;
    if u.query().is_some() || u.fragment().is_some() {
        bail!("Transmission url must not carry a query or fragment");
    }
    Ok(if has_path(&u) {
        url.to_string()
    } else {
        format!("{}/transmission/rpc", url.trim_end_matches('/'))
    })
}

/// `(rtorrent_host, rtorrent_rpc_url)`: Mylar cleans the host to
/// `scheme://host:port/` and appends the rpc url. It prefixes `http://` to any
/// host not starting `https:`/`http://`, so other schemes cannot be stored.
fn rtorrent_url(ini: &ConfigIni, url: &str) -> Result<(String, Option<String>)> {
    if !url.contains("://") {
        bail!("rTorrent url needs an http:// or https:// scheme");
    }
    let u = http_url(url)?;
    if u.query().is_some() || u.fragment().is_some() {
        bail!("rTorrent url must not carry a query or fragment");
    }
    let host = u.host_str().ok_or_else(|| anyhow!("url has no host"))?;
    let base = match u.port() {
        Some(port) => format!("{}://{host}:{port}", u.scheme()),
        None => format!("{}://{host}", u.scheme()),
    };
    let rpc = u.path().trim_start_matches('/');
    Ok((base, stale_or(ini, "rtorrent_rpc_url", rpc)))
}

/// `value` for `key`, or `""` to clear a saved value Mylar would otherwise
/// keep appending to a url given without a path.
fn stale_or(ini: &ConfigIni, key: &str, value: &str) -> Option<String> {
    if !value.is_empty() {
        Some(value.to_string())
    } else {
        ini.get(key).map(|_| String::new())
    }
}

/// Deluge's `host:port`: Mylar splits the setting on `:`, so no scheme and no
/// IPv6 literal.
fn host_port(url: &str) -> Result<String> {
    let with_scheme = if url.contains("://") {
        url.to_string()
    } else {
        format!("http://{url}")
    };
    let u = Url::parse(&with_scheme).map_err(|_| anyhow!("url is not host:port or a URL"))?;
    let host = u.host_str().ok_or_else(|| anyhow!("url has no host"))?;
    if host.starts_with('[') {
        bail!("Deluge's host cannot be an IPv6 literal; Mylar splits deluge_host on ':'");
    }
    if !matches!(u.path(), "" | "/") || u.query().is_some() || u.fragment().is_some() {
        bail!("Deluge url must be host:port, without a path, query or fragment");
    }
    // `Url` drops a scheme's default port, so read it from the text.
    let authority = with_scheme
        .split_once("://")
        .map_or("", |(_, rest)| rest)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let port = authority
        .rsplit_once(':')
        .map(|(_, port)| port)
        .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|p| p.parse::<u16>().ok())
        .ok_or_else(|| anyhow!("url has no port"))?;
    Ok(format!("{host}:{port}"))
}

/// `(key, value)` settings, in posting order.
type Targets = Vec<(&'static str, String)>;

/// The settings `client` maps to, plus the supplied fields with no mylar3
/// setting.
fn targets(ini: &ConfigIni, client: &ResolvedDownloadClient) -> Result<(Targets, Vec<String>)> {
    use ClientProvider::*;
    let provider = client
        .provider
        .ok_or_else(|| anyhow!("download client '{}' has no provider", client.name))?;
    let url = present(&client.url);
    let need_url = || -> Result<&str> {
        let url = url.ok_or_else(|| anyhow!("{provider:?} needs a url"))?;
        refuse_userinfo(url)?;
        Ok(url)
    };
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
            let url = need_url()?;
            http_url(url)?;
            put("sab_host", Some(url), "url");
            let key =
                present(&client.api_key).ok_or_else(|| anyhow!("Sabnzbd needs an api_key"))?;
            put("sab_apikey", Some(key), "api_key");
            put("sab_username", present(&client.username), "username");
            put("sab_password", present(&client.password), "password");
            put("sab_category", category.as_deref(), "category");
            put(
                "sab_priority",
                priority(present(&client.priority), SAB_PRIORITIES)?,
                "priority",
            );
            if let Some(dir) = present(&client.directory) {
                put("sab_directory", Some(dir), "directory");
                put("sab_to_mylar", Some("True"), "directory");
            }
        }
        Nzbget => {
            let (host, port, sub) = nzbget_url(need_url()?)?;
            put("nzbget_host", Some(&host), "url");
            put("nzbget_port", Some(&port), "url");
            put(
                "nzbget_sub",
                stale_or(ini, "nzbget_sub", &sub).as_deref(),
                "url",
            );
            put("nzbget_username", present(&client.username), "username");
            put("nzbget_password", present(&client.password), "password");
            put("nzbget_category", category.as_deref(), "category");
            put(
                "nzbget_priority",
                priority(present(&client.priority), NZBGET_PRIORITIES)?,
                "priority",
            );
            put("nzbget_directory", present(&client.directory), "directory");
        }
        Blackhole => put("blackhole_dir", Some(need_dir()?), "directory"),
        Qbittorrent => {
            let url = need_url()?;
            http_url(url)?;
            put("qbittorrent_host", Some(url), "url");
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
                present(&client.client_directory),
                "client_directory",
            );
        }
        Deluge => {
            let host = host_port(need_url()?)?;
            // deluge.py refuses to connect without both.
            if present(&client.username).is_none() || present(&client.password).is_none() {
                bail!("Deluge needs a username and password");
            }
            put("deluge_host", Some(&host), "url");
            put("deluge_username", present(&client.username), "username");
            put("deluge_password", present(&client.password), "password");
            put("deluge_label", category.as_deref(), "category");
            put(
                "deluge_download_directory",
                present(&client.client_directory),
                "client_directory",
            );
        }
        Transmission => {
            put(
                "transmission_host",
                Some(&transmission_url(need_url()?)?),
                "url",
            );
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
                present(&client.client_directory),
                "client_directory",
            );
        }
        Rtorrent => {
            let (host, rpc) = rtorrent_url(ini, need_url()?)?;
            put("rtorrent_host", Some(&host), "url");
            put("rtorrent_rpc_url", rpc.as_deref(), "url");
            put("rtorrent_username", present(&client.username), "username");
            put("rtorrent_password", present(&client.password), "password");
            put("rtorrent_label", category.as_deref(), "category");
            put(
                "rtorrent_directory",
                present(&client.client_directory),
                "client_directory",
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
        (
            "client_directory",
            present(&client.client_directory).is_some(),
        ),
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
    let (targets, ignored) = targets(ini, client)?;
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

    fn try_targets(c: &ResolvedDownloadClient) -> Result<(Targets, Vec<String>)> {
        targets(&ini(&table(&[])), c)
    }

    fn targets_of(c: &ResolvedDownloadClient) -> Vec<(&'static str, String)> {
        try_targets(c).unwrap().0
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
        // A trailing slash is equivalent to none.
        let diff = plan(&ini, &sab("http://10.0.0.15:8080/", "SABKEY")).unwrap();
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
    fn nzbget_splits_the_port_and_maps_the_path_to_its_sub() {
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
            try_targets(&c).unwrap_err().to_string()
        };
        let c = ResolvedDownloadClient {
            url: Some("https://nzb.example:6789/nzbget/".into()),
            ..client(ClientProvider::Nzbget)
        };
        assert!(targets_of(&c).contains(&("nzbget_sub", "/nzbget".to_string())));
        let saved = ini_with(&[("nzbget_sub", "/nzbget")]);
        assert!(!keys(&plan(&saved, &c).unwrap())
            .iter()
            .any(|(k, _)| *k == "nzbget_sub"));
        assert!(bad("https://nzb.example:6789/?x=1").contains("query"));
        assert!(bad("ftp://nzb.example:6789").contains("http"));
    }

    fn deluge(url: &str) -> ResolvedDownloadClient {
        ResolvedDownloadClient {
            url: Some(url.into()),
            username: Some("localclient".into()),
            password: Some("PW".into()),
            ..client(ClientProvider::Deluge)
        }
    }

    #[test]
    fn deluge_stores_bare_host_port_and_needs_credentials() {
        for url in ["http://10.0.0.20:58846", "10.0.0.20:58846"] {
            let c = deluge(url);
            assert_eq!(
                targets_of(&c)[0],
                ("deluge_host", "10.0.0.20:58846".to_string()),
                "{url}"
            );
        }
        for url in [
            "10.0.0.20",
            "10.0.0.20:",
            "http://10.0.0.20:",
            "http://10.0.0.20",
        ] {
            let err = try_targets(&deluge(url)).unwrap_err().to_string();
            assert!(err.contains("port"), "{url}: {err}");
        }
        for url in [
            "http://10.0.0.20:58846/x",
            "10.0.0.20:58846?a=1",
            "10.0.0.20:58846#f",
        ] {
            let err = try_targets(&deluge(url)).unwrap_err().to_string();
            assert!(err.contains("without a path"), "{url}: {err}");
        }
        assert_eq!(
            targets_of(&deluge("http://10.0.0.20:80"))[0].1,
            "10.0.0.20:80"
        );
        assert_eq!(targets_of(&deluge("10.0.0.20:80"))[0].1, "10.0.0.20:80");
        for url in ["http://[fd00::20]:58846", "[fd00::20]:58846"] {
            let err = try_targets(&deluge(url)).unwrap_err().to_string();
            assert!(err.contains("IPv6"), "{url}: {err}");
        }
        for c in [
            ResolvedDownloadClient {
                username: None,
                ..deluge("10.0.0.20:58846")
            },
            ResolvedDownloadClient {
                password: Some(" ".into()),
                ..deluge("10.0.0.20:58846")
            },
        ] {
            assert!(try_targets(&c)
                .unwrap_err()
                .to_string()
                .contains("username and password"));
        }
    }

    #[test]
    fn torrent_clients_select_themselves_and_enable_torrents() {
        let c = ResolvedDownloadClient {
            url: Some("http://10.0.0.16:8080".into()),
            username: Some("admin".into()),
            password: Some("PW".into()),
            client_directory: Some("/downloads/torrents".into()),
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
                provider: Some(provider),
                ..deluge("http://h:1")
            };
            assert!(
                targets_of(&c).contains(&("torrent_downloader", value.to_string())),
                "{provider:?}"
            );
        }
    }

    #[test]
    fn transmission_gets_its_rpc_path_unless_one_is_given() {
        let host = |url: &str| {
            let c = ResolvedDownloadClient {
                url: Some(url.into()),
                ..client(ClientProvider::Transmission)
            };
            targets_of(&c)[0].1.clone()
        };
        assert_eq!(
            host("http://10.0.0.15:9091"),
            "http://10.0.0.15:9091/transmission/rpc"
        );
        assert_eq!(
            host("http://10.0.0.15:9091/"),
            "http://10.0.0.15:9091/transmission/rpc"
        );
        assert_eq!(
            host("https://t.example/custom/rpc"),
            "https://t.example/custom/rpc"
        );
        for url in ["http://t:9091?x=1", "http://t:9091/rpc#f"] {
            let c = ResolvedDownloadClient {
                url: Some(url.into()),
                ..client(ClientProvider::Transmission)
            };
            let err = try_targets(&c).unwrap_err().to_string();
            assert!(err.contains("query or fragment"), "{url}: {err}");
        }
    }

    #[test]
    fn rtorrent_splits_the_rpc_path_out_of_the_host() {
        let c = |url: &str| ResolvedDownloadClient {
            url: Some(url.into()),
            ..client(ClientProvider::Rtorrent)
        };
        let t = targets_of(&c("https://rt.example:8443/user/RPC2"));
        assert_eq!(
            t[0],
            ("rtorrent_host", "https://rt.example:8443".to_string())
        );
        assert_eq!(t[1], ("rtorrent_rpc_url", "user/RPC2".to_string()));
        let t = targets_of(&c("http://10.0.0.17:5000"));
        assert_eq!(t[0], ("rtorrent_host", "http://10.0.0.17:5000".to_string()));
        assert!(!t.iter().any(|(k, _)| *k == "rtorrent_rpc_url"));
        let err = try_targets(&c("scgi://10.0.0.17:5000"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("http"), "{err}");

        let saved = ini_with(&[("rtorrent_rpc_url", "RPC2")]);
        let (t, _) = targets(&saved, &c("http://10.0.0.17:5000")).unwrap();
        assert!(t.contains(&("rtorrent_rpc_url", String::new())), "{t:?}");
        let diff = plan(&saved, &c("http://10.0.0.17:5000/RPC2")).unwrap();
        assert!(!keys(&diff).iter().any(|(k, _)| *k == "rtorrent_rpc_url"));
        assert!(try_targets(&c("10.0.0.17:5000"))
            .unwrap_err()
            .to_string()
            .contains("scheme"));
    }

    #[test]
    fn urls_refuse_credentials_and_need_http_where_mylar_does() {
        let err = |provider: ClientProvider, url: &str| {
            let c = ResolvedDownloadClient {
                provider: Some(provider),
                url: Some(url.into()),
                ..sab("http://unused", "K")
            };
            try_targets(&c).unwrap_err().to_string()
        };
        for provider in [
            ClientProvider::Sabnzbd,
            ClientProvider::Nzbget,
            ClientProvider::Qbittorrent,
            ClientProvider::Deluge,
            ClientProvider::Transmission,
            ClientProvider::Rtorrent,
            ClientProvider::Utorrent,
        ] {
            for url in ["http://user:PW@h:1", "user:PW@h:1"] {
                let e = err(provider, url);
                assert!(
                    e.contains("credentials") && !e.contains("PW"),
                    "{provider:?}: {e}"
                );
            }
        }
        for provider in [
            ClientProvider::Sabnzbd,
            ClientProvider::Qbittorrent,
            ClientProvider::Transmission,
        ] {
            assert!(err(provider, "ftp://h:1").contains("http"), "{provider:?}");
            assert!(
                err(provider, "h.example:1").contains("http"),
                "{provider:?}"
            );
        }
        let c = ResolvedDownloadClient {
            url: Some("http://user:PW@h:1".into()),
            ..client(ClientProvider::Sabnzbd)
        };
        assert!(!format!("{c:?}").contains("PW"));
    }

    #[test]
    fn priorities_must_be_words_mylar_maps() {
        let with = |provider: ClientProvider, p: &str| {
            let c = ResolvedDownloadClient {
                provider: Some(provider),
                url: Some("http://h:1".into()),
                priority: Some(p.into()),
                ..sab("http://unused", "K")
            };
            try_targets(&c)
        };
        assert!(with(ClientProvider::Sabnzbd, "High").is_ok());
        assert!(with(ClientProvider::Sabnzbd, "Force").is_err());
        assert!(with(ClientProvider::Sabnzbd, "high").is_err());
        assert!(with(ClientProvider::Nzbget, "Very High").is_ok());
        assert!(with(ClientProvider::Nzbget, "Force").is_ok());
        let err = with(ClientProvider::Nzbget, "2").unwrap_err().to_string();
        assert!(err.contains("Very High"), "{err}");
    }

    #[tokio::test]
    async fn nzbget_clears_a_saved_sub_path_it_would_keep() {
        let c = ResolvedDownloadClient {
            url: Some("http://nzb:6789".into()),
            ..client(ClientProvider::Nzbget)
        };
        assert!(!targets_of(&c).iter().any(|(k, _)| *k == "nzbget_sub"));

        let before = table(&[("nzbget_sub", "/nzbget")]);
        let diff = plan(&ini(&before), &c).unwrap();
        let sub = diff.changes.iter().find(|c| c.key == "nzbget_sub").unwrap();
        assert_eq!(sub.target, "");
        assert_eq!(sub.current.as_deref(), Some("/nzbget"));

        // process_kwargs stores an empty value for a None-default key as None.
        let mut after = before.clone();
        for (k, v) in [
            ("nzbget_sub", "None"),
            ("nzbget_host", "http://nzb"),
            ("nzbget_port", "6789"),
            ("nzbget_category", "comics"),
            ("nzb_downloader", "1"),
        ] {
            set(&mut after, k, v);
        }
        let srv = server(&[before.clone(), after], ok()).await;
        let r = apply(&mylar(&srv), &diff, true).await.unwrap();
        assert!(r.verified);
        let form = posted_form(&srv).await;
        assert!(form.contains(&("nzbget_sub".to_string(), String::new())));

        let srv = server(std::slice::from_ref(&before), ok()).await;
        let err = apply(&mylar(&srv), &diff, true)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("nzbget_sub: wanted it cleared, Mylar stored /nzbget"),
            "{err}"
        );
    }

    #[test]
    fn directories_split_by_whose_view_they_are() {
        let c = ResolvedDownloadClient {
            url: Some("http://q:8080".into()),
            directory: Some("/mylar/downloads".into()),
            client_directory: Some("/data/torrents".into()),
            ..client(ClientProvider::Qbittorrent)
        };
        let (t, ignored) = try_targets(&c).unwrap();
        assert!(t.contains(&("qbittorrent_folder", "/data/torrents".to_string())));
        assert_eq!(ignored, vec!["directory".to_string()]);

        let c = ResolvedDownloadClient {
            client_directory: Some("/data/complete".into()),
            ..sab("http://s:8080", "K")
        };
        let (t, ignored) = try_targets(&c).unwrap();
        assert!(t.contains(&("sab_directory", "/downloads/complete".to_string())));
        assert_eq!(ignored, vec!["client_directory".to_string()]);
    }

    #[test]
    fn folder_clients_need_a_directory_and_report_ignored_fields() {
        let c = ResolvedDownloadClient {
            url: Some("http://unused:1".into()),
            directory: Some("/watch".into()),
            ..client(ClientProvider::Watchdir)
        };
        let (t, ignored) = try_targets(&c).unwrap();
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
        assert!(try_targets(&client(ClientProvider::Blackhole))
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
            try_targets(&c).unwrap().1,
            vec!["category".to_string(), "priority".to_string()]
        );
    }

    #[test]
    fn refuses_incomplete_clients() {
        let no_provider = ResolvedDownloadClient {
            name: "x".into(),
            ..Default::default()
        };
        assert!(try_targets(&no_provider)
            .unwrap_err()
            .to_string()
            .contains("no provider"));
        let no_key = ResolvedDownloadClient {
            url: Some("http://s:8080".into()),
            ..client(ClientProvider::Sabnzbd)
        };
        assert!(try_targets(&no_key)
            .unwrap_err()
            .to_string()
            .contains("api_key"));
        let blank_key = ResolvedDownloadClient {
            api_key: Some("  ".into()),
            ..no_key.clone()
        };
        assert!(try_targets(&blank_key).is_err());
        assert!(try_targets(&client(ClientProvider::Qbittorrent))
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
