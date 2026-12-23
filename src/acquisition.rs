use plugin_toolkit::prelude::*;
use plugin_toolkit::scrub;
use url::Url;

use crate::api::ConfigIni;
use crate::remediate::SettingChange;
use crate::secret;

pub(crate) fn category_map(media_type: &str) -> Option<&'static str> {
    (media_type == "comics").then_some("comics")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClientProvider {
    Qbittorrent,
    Deluge,
    Transmission,
    Rtorrent,
    Utorrent,
    Watchdir,
}

impl ClientProvider {
    const fn section(self) -> &'static str {
        match self {
            Self::Qbittorrent => "qBittorrent",
            Self::Deluge => "Deluge",
            Self::Transmission => "Transmission",
            Self::Rtorrent => "Rtorrent",
            Self::Utorrent => "uTorrent",
            Self::Watchdir => "Watchdir",
        }
    }

    const fn selector(self) -> (&'static str, &'static str) {
        match self {
            Self::Watchdir => ("torrent_downloader", "0"),
            Self::Utorrent => ("torrent_downloader", "1"),
            Self::Rtorrent => ("torrent_downloader", "2"),
            Self::Transmission => ("torrent_downloader", "3"),
            Self::Deluge => ("torrent_downloader", "4"),
            Self::Qbittorrent => ("torrent_downloader", "5"),
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct ConfiguredDownloadClient {
    pub(crate) provider: Option<ClientProvider>,
    pub(crate) name: String,
    pub(crate) url: Option<String>,
    pub(crate) username: Option<String>,
    pub(crate) password: Option<String>,
    pub(crate) api_key: Option<String>,
    pub(crate) category: Option<String>,
    pub(crate) directory: Option<String>,
    pub(crate) client_directory: Option<String>,
    pub(crate) priority: Option<String>,
}

impl std::fmt::Debug for ConfiguredDownloadClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfiguredDownloadClient")
            .field("provider", &self.provider)
            .field("name", &self.name)
            .field(
                "url",
                &self.url.as_deref().map(|u| {
                    if holds_credentials(u) {
                        scrub::REDACTED
                    } else {
                        u
                    }
                }),
            )
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| scrub::REDACTED))
            .field("api_key", &self.api_key.as_ref().map(|_| scrub::REDACTED))
            .field("category", &self.category)
            .field("directory", &self.directory)
            .field("client_directory", &self.client_directory)
            .field("priority", &self.priority)
            .finish()
    }
}

const ENCRYPTED: &[&str] = &[
    "sab_password",
    "sab_apikey",
    "nzbget_password",
    "utorrent_password",
    "transmission_password",
    "deluge_password",
    "qbittorrent_password",
    "rtorrent_password",
];

pub(crate) fn is_secret(key: &str) -> bool {
    ENCRYPTED.contains(&key) || scrub::is_sensitive_key(key)
}

const UNSET: &str = "None";

fn is_unset(v: &str) -> bool {
    matches!(v.trim(), "" | UNSET)
}

fn shown<'a>(key: &str, value: &'a str) -> &'a str {
    if (is_secret(key) && !is_unset(value)) || (key == "nzbget_sub" && path_holds_colon(value)) {
        scrub::REDACTED
    } else {
        value
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Setting {
    pub(crate) section: &'static str,
    pub(crate) key: &'static str,
    pub(crate) value: String,
}

impl std::fmt::Debug for Setting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Setting")
            .field("section", &self.section)
            .field("key", &self.key)
            .field("value", &shown(self.key, &self.value))
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mapping {
    pub(crate) settings: Vec<Setting>,
    pub(crate) ignored: Vec<String>,
}

fn refuse_control(name: &str, v: &str) -> Result<()> {
    if v.chars().any(char::is_control) {
        bail!("{name} must not contain control characters");
    }
    Ok(())
}

fn refuse_unset(name: &str, v: &str) -> Result<()> {
    if v == UNSET {
        bail!("{name} must not be \"None\"; Mylar reads that as unset");
    }
    Ok(())
}

fn present<'a>(name: &str, v: Option<&'a str>) -> Result<Option<&'a str>> {
    if let Some(v) = v {
        refuse_control(name, v)?;
    }
    let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    refuse_unset(name, v)?;
    Ok(Some(v))
}

fn present_secret<'a>(name: &str, v: Option<&'a str>) -> Result<Option<&'a str>> {
    let Some(v) = v else {
        return Ok(None);
    };
    if v.is_empty() {
        bail!("{name} is empty; leave it out to store none");
    }
    refuse_control(name, v)?;
    if v.trim() != v {
        bail!("{name} must not have leading or trailing whitespace");
    }
    refuse_unset(name, v)?;
    Ok(Some(v))
}

fn refuse_userinfo(url: &str) -> Result<()> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        bail!("url must not carry credentials (user:pass@); give username and password");
    }
    Ok(())
}

fn raw_path(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    rest.find('/')
        .and_then(|i| rest.get(i..))
        .unwrap_or_default()
}

fn path_holds_colon(path: &str) -> bool {
    path.contains(':') || path.to_ascii_lowercase().contains("%3a")
}

fn holds_credentials(url: &str) -> bool {
    url.contains('@') || path_holds_colon(raw_path(url))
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

fn transmission_url(url: &str) -> Result<String> {
    let u = http_url(url)?;
    if u.query().is_some() || u.fragment().is_some() {
        bail!("Transmission url must not carry a query or fragment");
    }
    Ok(if matches!(u.path(), "" | "/") {
        format!("{}/transmission/rpc", url.trim_end_matches('/'))
    } else {
        url.to_owned()
    })
}

fn rtorrent_url(url: &str) -> Result<(String, Option<String>)> {
    if !url.contains("://") {
        bail!("rTorrent url needs an http:// or https:// scheme");
    }
    let u = http_url(url)?;
    if u.query().is_some() || u.fragment().is_some() {
        bail!("rTorrent url must not carry a query or fragment");
    }
    let host = u.host_str().ok_or_else(|| anyhow!("url has no host"))?;
    let base = u.port().map_or_else(
        || format!("{}://{host}", u.scheme()),
        |port| format!("{}://{host}:{port}", u.scheme()),
    );
    let rpc = u.path().trim_start_matches('/');
    Ok((base, (!rpc.is_empty()).then(|| rpc.to_owned())))
}

fn utorrent_host(url: &str) -> Result<String> {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let u = http_url(&format!("{scheme}://{rest}"))?;
    if u.query().is_some() || u.fragment().is_some() {
        bail!("uTorrent url must not carry a query or fragment");
    }
    Ok(format!("{}://{rest}", u.scheme()))
}

fn deluge_host(url: &str) -> Result<String> {
    let with_scheme = if url.contains("://") {
        url.to_owned()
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

fn encrypts(ini: &ConfigIni) -> bool {
    ini.flag("encrypt_passwords") == Some(true)
}

fn encrypt(key: &str, value: &str) -> Result<String> {
    secret::encode(value).map_err(|e| anyhow!("encrypting {key}: {e}"))
}

pub(crate) fn map(ini: &ConfigIni, client: &ConfiguredDownloadClient) -> Result<Mapping> {
    let provider = client
        .provider
        .ok_or_else(|| anyhow!("download client '{}' has no provider", client.name))?;
    let url = present("url", client.url.as_deref())?;
    let username = present("username", client.username.as_deref())?;
    let password = present_secret("password", client.password.as_deref())?;
    let api_key = present_secret("api_key", client.api_key.as_deref())?;
    let category_given = present("category", client.category.as_deref())?;
    let directory = present("directory", client.directory.as_deref())?;
    let client_directory = present("client_directory", client.client_directory.as_deref())?;
    let priority_given = present("priority", client.priority.as_deref())?;
    let fields = AcquisitionFields {
        provider,
        url,
        username,
        password,
        category: category_given.or_else(|| category_map("comics")),
        directory,
        client_directory,
    };
    let section = provider.section();
    let mut settings = Vec::new();
    let mut used = vec!["provider", "name"];
    let mut put = |key: &'static str, value: Option<&str>, field: &'static str| {
        settings.push(Setting {
            section,
            key,
            value: value.unwrap_or(UNSET).to_owned(),
        });
        used.push(field);
    };
    torrent_settings(&fields, &mut put)?;
    let (selector, value) = provider.selector();
    settings.push(Setting {
        section: "Client",
        key: selector,
        value: value.to_owned(),
    });
    settings.push(Setting {
        section: "Torrents",
        key: "enable_torrents",
        value: "True".to_owned(),
    });
    if encrypts(ini) {
        for s in &mut settings {
            if ENCRYPTED.contains(&s.key) && s.value != UNSET {
                s.value = encrypt(s.key, &s.value)?;
            }
        }
    }
    let supplied = [
        ("url", url.is_some()),
        ("username", username.is_some()),
        ("password", password.is_some()),
        ("api_key", api_key.is_some()),
        ("category", category_given.is_some()),
        ("directory", directory.is_some()),
        ("client_directory", client_directory.is_some()),
        ("priority", priority_given.is_some()),
    ];
    let ignored = supplied
        .into_iter()
        .filter(|(field, given)| *given && !used.contains(field))
        .map(|(field, _)| field.to_owned())
        .collect();
    Ok(Mapping { settings, ignored })
}

#[derive(Clone, Copy)]
struct AcquisitionFields<'a> {
    provider: ClientProvider,
    url: Option<&'a str>,
    username: Option<&'a str>,
    password: Option<&'a str>,
    category: Option<&'a str>,
    directory: Option<&'a str>,
    client_directory: Option<&'a str>,
}

impl<'a> AcquisitionFields<'a> {
    fn url(&self) -> Result<&'a str> {
        let url = self
            .url
            .ok_or_else(|| anyhow!("{:?} needs a url", self.provider))?;
        refuse_userinfo(url)?;
        Ok(url)
    }

    fn directory(&self) -> Result<&'a str> {
        self.directory
            .ok_or_else(|| anyhow!("{:?} needs a directory", self.provider))
    }
}

fn torrent_settings(
    f: &AcquisitionFields<'_>,
    put: &mut impl FnMut(&'static str, Option<&str>, &'static str),
) -> Result<()> {
    match f.provider {
        ClientProvider::Qbittorrent => {
            let url = f.url()?;
            let u = http_url(url)?;
            if u.query().is_some() || u.fragment().is_some() {
                bail!("qBittorrent url must not carry a query or fragment");
            }
            put("qbittorrent_host", Some(url), "url");
            put("qbittorrent_username", f.username, "username");
            put("qbittorrent_password", f.password, "password");
            put("qbittorrent_label", f.category, "category");
            put("qbittorrent_folder", f.client_directory, "client_directory");
        }
        ClientProvider::Deluge => {
            let host = deluge_host(f.url()?)?;
            if f.username.is_none() || f.password.is_none() {
                bail!("Deluge needs a f.username and password");
            }
            put("deluge_host", Some(&host), "url");
            put("deluge_username", f.username, "username");
            put("deluge_password", f.password, "password");
            put("deluge_label", f.category, "category");
            put(
                "deluge_download_directory",
                Some(f.client_directory.unwrap_or("")),
                "client_directory",
            );
        }
        ClientProvider::Transmission => {
            put(
                "transmission_host",
                Some(&transmission_url(f.url()?)?),
                "url",
            );
            put("transmission_username", f.username, "username");
            put("transmission_password", f.password, "password");
            put(
                "transmission_directory",
                f.client_directory,
                "client_directory",
            );
        }
        ClientProvider::Rtorrent => {
            let (host, rpc) = rtorrent_url(f.url()?)?;
            put("rtorrent_host", Some(&host), "url");
            put("rtorrent_rpc_url", rpc.as_deref(), "url");
            put("rtorrent_username", f.username, "username");
            put("rtorrent_password", f.password, "password");
            put("rtorrent_label", f.category, "category");
            put("rtorrent_directory", f.client_directory, "client_directory");
        }
        ClientProvider::Utorrent => {
            put("utorrent_host", Some(&utorrent_host(f.url()?)?), "url");
            put("utorrent_username", f.username, "username");
            put("utorrent_password", f.password, "password");
            put("utorrent_label", f.category, "category");
        }
        ClientProvider::Watchdir => {
            put("local_watchdir", Some(f.directory()?), "directory");
            put("torrent_local", Some("True"), "directory");
        }
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ClientChange {
    pub(crate) setting: Setting,
    pub(crate) current: Option<String>,
    pub(crate) clears: bool,
}

impl std::fmt::Debug for ClientChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientChange")
            .field("setting", &self.setting)
            .field(
                "current",
                &self.current.as_deref().map(|v| shown(self.setting.key, v)),
            )
            .field("clears", &self.clears)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClientDiff {
    pub(crate) name: String,
    pub(crate) changes: Vec<ClientChange>,
    pub(crate) ignored: Vec<String>,
}

#[orca_struct]
#[orca(description = "[`ClientDiff::report`]'s output, secret values withheld.")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClientReport {
    #[orca(description = "Changes that set a value.")]
    pub(crate) changes: Vec<SettingChange>,
    #[orca(description = "Changes that unset a value Mylar reads as set now.")]
    pub(crate) clears: Vec<SettingChange>,
}

impl ClientDiff {
    pub(crate) fn report(&self) -> ClientReport {
        let (clears, changes): (Vec<&ClientChange>, Vec<&ClientChange>) =
            self.changes.iter().partition(|c| c.clears);
        let out = |changes: Vec<&ClientChange>| {
            changes
                .into_iter()
                .map(|c| {
                    let key = c.setting.key;
                    SettingChange {
                        key: key.to_owned(),
                        current: c.current.as_deref().map(|v| shown(key, v).to_owned()),
                        target: shown(key, &c.setting.value).to_owned(),
                        reason: format!("download client '{}'", self.name),
                    }
                })
                .collect()
        };
        ClientReport {
            changes: out(changes),
            clears: out(clears),
        }
    }
}

fn default(key: &str) -> Option<&'static str> {
    match key {
        "enable_torrents" | "torrent_local" => Some("False"),
        "torrent_downloader" => Some("0"),
        _ => None,
    }
}

fn utorrent_host_read(v: &str) -> String {
    let v = if v.starts_with("http") {
        v.to_owned()
    } else {
        format!("http://{v}")
    };
    let v = v.strip_suffix('/').unwrap_or(&v);
    v.strip_suffix("/gui").unwrap_or(v).to_owned()
}

fn canonical(key: &str, v: Option<&str>, encrypted: bool) -> Option<String> {
    let v = match v.map(str::trim).filter(|v| !is_unset(v)) {
        Some(v) => v,
        None => default(key)?,
    };
    let v = if encrypted && ENCRYPTED.contains(&key) {
        secret::decode(v).unwrap_or_else(|| v.to_owned())
    } else {
        v.to_owned()
    };
    match key {
        "utorrent_host" => Some(utorrent_host_read(&v)),
        "torrent_downloader" => Some(v.parse::<u8>().map_or(v, |n| n.to_string())),
        "enable_torrents" | "torrent_local" => Some(match v.to_ascii_lowercase().as_str() {
            "1" | "yes" | "true" | "on" => "True".to_owned(),
            "0" | "no" | "false" | "off" => "False".to_owned(),
            _ => v,
        }),
        _ => Some(v),
    }
}

pub(crate) fn plan(ini: &ConfigIni, client: &ConfiguredDownloadClient) -> Result<ClientDiff> {
    let mapping = map(ini, client)?;
    let encrypted = encrypts(ini);
    let changes = mapping
        .settings
        .into_iter()
        .filter_map(|setting| {
            let current = ini.0.get(setting.key).cloned();
            let stored = canonical(setting.key, current.as_deref(), encrypted);
            let target = canonical(setting.key, Some(&setting.value), encrypted);
            (stored != target).then(|| ClientChange {
                clears: target.is_none(),
                setting,
                current,
            })
        })
        .collect();
    Ok(ClientDiff {
        name: client.name.clone(),
        changes,
        ignored: mapping.ignored,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(provider: ClientProvider) -> ConfiguredDownloadClient {
        ConfiguredDownloadClient {
            provider: Some(provider),
            name: "dl".into(),
            ..Default::default()
        }
    }

    fn qbit(url: &str, password: &str) -> ConfiguredDownloadClient {
        ConfiguredDownloadClient {
            url: Some(url.into()),
            password: Some(password.into()),
            ..client(ClientProvider::Qbittorrent)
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

    fn try_map(c: &ConfiguredDownloadClient) -> Result<Mapping> {
        map(&ini(&[]), c)
    }

    fn values(c: &ConfiguredDownloadClient) -> Vec<(&'static str, &'static str, String)> {
        try_map(c)
            .unwrap()
            .settings
            .into_iter()
            .map(|s| (s.section, s.key, s.value))
            .collect()
    }

    fn value(c: &ConfiguredDownloadClient, key: &str) -> String {
        values(c)
            .into_iter()
            .find(|(_, k, _)| *k == key)
            .unwrap_or_else(|| panic!("{key} not mapped"))
            .2
    }

    fn err(c: &ConfiguredDownloadClient) -> String {
        try_map(c).unwrap_err().to_string()
    }

    #[test]
    fn category_defaults_for_comics_only() {
        assert_eq!(category_map("comics"), Some("comics"));
        assert_eq!(category_map("movies"), None);
    }

    #[test]
    fn urls_refuse_credentials() {
        for provider in [
            ClientProvider::Qbittorrent,
            ClientProvider::Deluge,
            ClientProvider::Transmission,
            ClientProvider::Rtorrent,
            ClientProvider::Utorrent,
        ] {
            for url in ["http://user:PW@h:1", "user:PW@h:1"] {
                let c = ConfiguredDownloadClient {
                    provider: Some(provider),
                    ..qbit(url, "K")
                };
                let e = err(&c);
                assert!(
                    e.contains("credentials") && !e.contains("PW"),
                    "{provider:?}: {e}"
                );
            }
        }
    }

    #[test]
    fn secrets_are_encrypted_when_mylar_encrypts_them() {
        let c = ConfiguredDownloadClient {
            username: Some("me".into()),
            ..qbit("http://10.0.0.16:8080", "PW")
        };
        let on = map(&ini(&[("encrypt_passwords", "True")]), &c).unwrap();
        let get = |m: &Mapping, key: &str| {
            m.settings
                .iter()
                .find(|s| s.key == key)
                .unwrap()
                .value
                .clone()
        };
        let stored = get(&on, "qbittorrent_password");
        assert!(stored.starts_with("^~$z$"), "{stored}");
        assert_eq!(secret::decode(&stored).as_deref(), Some("PW"));
        assert_eq!(get(&on, "qbittorrent_username"), "me");
        assert_eq!(get(&on, "qbittorrent_host"), "http://10.0.0.16:8080");

        let unset = ConfiguredDownloadClient {
            password: None,
            ..c.clone()
        };
        let unset = map(&ini(&[("encrypt_passwords", "True")]), &unset).unwrap();
        assert_eq!(get(&unset, "qbittorrent_password"), "None");
        let off = map(&ini(&[("encrypt_passwords", "False")]), &c).unwrap();
        assert_eq!(get(&off, "qbittorrent_password"), "PW");
    }

    #[test]
    fn encrypt_passwords_reads_as_getboolean() {
        let c = qbit("http://10.0.0.16:8080", "PW");
        let password = |flag: &str| {
            map(&ini(&[("encrypt_passwords", flag)]), &c)
                .unwrap()
                .settings
                .into_iter()
                .find(|s| s.key == "qbittorrent_password")
                .unwrap()
                .value
        };
        for on in ["True", " true ", "1", "ON", "yes"] {
            assert!(password(on).starts_with("^~$z$"), "{on}");
        }
        for off in ["False", "0", "no", "None", "maybe"] {
            assert_eq!(password(off), "PW", "{off}");
        }
    }

    type Set = fn(&mut ConfiguredDownloadClient, Option<String>);

    const FIELDS: [(&str, Set); 7] = [
        ("url", |c, v| c.url = v),
        ("username", |c, v| c.username = v),
        ("password", |c, v| c.password = v),
        ("api_key", |c, v| c.api_key = v),
        ("category", |c, v| c.category = v),
        ("directory", |c, v| c.directory = v),
        ("priority", |c, v| c.priority = v),
    ];

    #[test]
    fn control_characters_are_refused_without_echoing_the_value() {
        for (name, set) in FIELDS {
            for bad in [
                "pa\nSECRETPW",
                "pa\tSECRETPW",
                "SECRETPW\n",
                "pa\u{7f}SECRETPW",
            ] {
                let mut c = qbit("http://10.0.0.16:8080", "K");
                set(&mut c, Some(bad.into()));
                let e = err(&c);
                assert!(
                    e.contains(name) && e.contains("control") && !e.contains("SECRETPW"),
                    "{name} {bad:?}: {e}"
                );
            }
        }
    }

    #[test]
    fn a_literal_none_is_refused_in_any_field() {
        for (name, set) in FIELDS {
            for provider in [ClientProvider::Qbittorrent, ClientProvider::Watchdir] {
                let mut c = ConfiguredDownloadClient {
                    provider: Some(provider),
                    directory: Some("/watch".into()),
                    ..qbit("http://10.0.0.16:8080", "K")
                };
                let none = if name == "password" || name == "api_key" {
                    "None"
                } else {
                    " None "
                };
                set(&mut c, Some(none.into()));
                let e = err(&c);
                assert!(e.contains(name) && e.contains("None"), "{name}: {e}");
            }
        }
        let c = ConfiguredDownloadClient {
            username: Some("none".into()),
            category: Some("NONE".into()),
            ..qbit("http://10.0.0.16:8080", "K")
        };
        assert_eq!(value(&c, "qbittorrent_username"), "none");
        assert_eq!(value(&c, "qbittorrent_label"), "NONE");
    }

    #[test]
    fn secrets_are_taken_verbatim_or_refused() {
        let with_key = |key: &str| ConfiguredDownloadClient {
            api_key: Some(key.into()),
            ..qbit("http://10.0.0.16:8080", "K")
        };
        for (name, c) in [
            ("password", qbit("http://10.0.0.16:8080", " PW")),
            ("api_key", with_key("K\t")),
            ("password", qbit("http://10.0.0.16:8080", "")),
            ("api_key", with_key("")),
        ] {
            let e = err(&c);
            assert!(e.contains(name) && !e.contains("PW"), "{name}: {e}");
        }
        let c = ConfiguredDownloadClient {
            username: Some("  me  ".into()),
            ..qbit("http://10.0.0.16:8080", "p w")
        };
        assert_eq!(value(&c, "qbittorrent_password"), "p w");
        assert_eq!(value(&c, "qbittorrent_username"), "me");
    }

    #[test]
    fn debug_withholds_secrets_and_shows_the_rest() {
        let c = ConfiguredDownloadClient {
            username: Some("someuser".into()),
            api_key: Some("KEY123".into()),
            ..qbit("http://10.0.0.16:8080", "PW123")
        };
        let m = try_map(&c).unwrap();
        for dbg in [format!("{c:?}"), format!("{m:?}")] {
            assert!(!dbg.contains("PW123") && !dbg.contains("KEY123"), "{dbg}");
            assert!(dbg.contains(scrub::REDACTED), "{dbg}");
            assert!(
                dbg.contains("someuser") && dbg.contains("10.0.0.16:8080"),
                "{dbg}"
            );
        }
        for url in [
            "http://user:PW9@h:1",
            "http://10.0.0.16:8080/a:PW9",
            "http://10.0.0.16:8080/a%3aPW9",
            "10.0.0.16:8080/a:PW9?x=1",
        ] {
            let c = ConfiguredDownloadClient {
                url: Some(url.into()),
                ..c.clone()
            };
            assert!(!format!("{c:?}").contains("PW9"), "{url}");
        }

        for key in ENCRYPTED {
            let s = Setting {
                section: "S",
                key,
                value: "SECRETVALUE".into(),
            };
            assert!(!format!("{s:?}").contains("SECRETVALUE"), "{key}");
            let unset = Setting {
                value: UNSET.into(),
                ..s
            };
            assert!(format!("{unset:?}").contains(UNSET), "{key}");
        }
        let plain = Setting {
            section: "qBittorrent",
            key: "qbittorrent_host",
            value: "http://h".into(),
        };
        assert!(format!("{plain:?}").contains("http://h"));
    }

    #[test]
    fn reports_supplied_fields_with_no_setting() {
        let c = ConfiguredDownloadClient {
            url: Some("http://unused:1".into()),
            directory: Some("/watch".into()),
            priority: Some("High".into()),
            ..client(ClientProvider::Watchdir)
        };
        assert_eq!(
            try_map(&c).unwrap().ignored,
            vec!["url".to_owned(), "priority".to_owned()]
        );
    }

    #[test]
    fn refuses_incomplete_clients() {
        let no_provider = ConfiguredDownloadClient {
            name: "x".into(),
            ..Default::default()
        };
        assert!(err(&no_provider).contains("no provider"));
        assert!(err(&client(ClientProvider::Qbittorrent)).contains("url"));
        assert!(err(&client(ClientProvider::Watchdir)).contains("directory"));
    }

    fn deluge(url: &str) -> ConfiguredDownloadClient {
        ConfiguredDownloadClient {
            url: Some(url.into()),
            username: Some("localclient".into()),
            password: Some("PW".into()),
            ..client(ClientProvider::Deluge)
        }
    }

    #[test]
    fn deluge_stores_bare_host_port_and_needs_credentials() {
        for url in ["http://10.0.0.20:58846", "10.0.0.20:58846"] {
            assert_eq!(
                value(&deluge(url), "deluge_host"),
                "10.0.0.20:58846",
                "{url}"
            );
        }
        for url in [
            "10.0.0.20",
            "10.0.0.20:",
            "http://10.0.0.20:",
            "http://10.0.0.20",
        ] {
            let e = err(&deluge(url));
            assert!(e.contains("port"), "{url}: {e}");
        }
        for url in [
            "http://10.0.0.20:58846/x",
            "10.0.0.20:58846?a=1",
            "10.0.0.20:58846#f",
        ] {
            let e = err(&deluge(url));
            assert!(e.contains("without a path"), "{url}: {e}");
        }
        assert_eq!(
            value(&deluge("http://10.0.0.20:80"), "deluge_host"),
            "10.0.0.20:80"
        );
        assert_eq!(
            value(&deluge("10.0.0.20:80"), "deluge_host"),
            "10.0.0.20:80"
        );
        for url in ["http://[fd00::20]:58846", "[fd00::20]:58846"] {
            let e = err(&deluge(url));
            assert!(e.contains("IPv6"), "{url}: {e}");
        }
        for c in [
            ConfiguredDownloadClient {
                username: None,
                ..deluge("10.0.0.20:58846")
            },
            ConfiguredDownloadClient {
                password: None,
                ..deluge("10.0.0.20:58846")
            },
        ] {
            assert!(err(&c).contains("username and password"));
        }
        assert_eq!(
            value(&deluge("10.0.0.20:58846"), "deluge_download_directory"),
            ""
        );
    }

    #[test]
    fn torrent_clients_select_themselves_and_enable_torrents() {
        let c = ConfiguredDownloadClient {
            url: Some("http://10.0.0.16:8080".into()),
            username: Some("admin".into()),
            password: Some("PW".into()),
            client_directory: Some("/downloads/torrents".into()),
            ..client(ClientProvider::Qbittorrent)
        };
        let s = |key, value: &str| ("qBittorrent", key, value.to_owned());
        assert_eq!(
            values(&c),
            vec![
                s("qbittorrent_host", "http://10.0.0.16:8080"),
                s("qbittorrent_username", "admin"),
                s("qbittorrent_password", "PW"),
                s("qbittorrent_label", "comics"),
                s("qbittorrent_folder", "/downloads/torrents"),
                ("Client", "torrent_downloader", "5".to_owned()),
                ("Torrents", "enable_torrents", "True".to_owned()),
            ]
        );
        for (provider, selected) in [
            (ClientProvider::Utorrent, "1"),
            (ClientProvider::Rtorrent, "2"),
            (ClientProvider::Transmission, "3"),
            (ClientProvider::Deluge, "4"),
        ] {
            let c = ConfiguredDownloadClient {
                provider: Some(provider),
                ..deluge("http://10.0.0.16:1")
            };
            assert_eq!(value(&c, "torrent_downloader"), selected, "{provider:?}");
            assert_eq!(value(&c, "enable_torrents"), "True", "{provider:?}");
        }
    }

    #[test]
    fn utorrent_host_keeps_its_path_and_gets_a_lowercase_scheme() {
        let host = |url: &str| {
            value(
                &ConfiguredDownloadClient {
                    url: Some(url.into()),
                    ..client(ClientProvider::Utorrent)
                },
                "utorrent_host",
            )
        };
        for (url, stored) in [
            ("10.0.0.18:8080", "http://10.0.0.18:8080"),
            ("10.0.0.18:8080/gui/", "http://10.0.0.18:8080/gui/"),
            ("HTTP://10.0.0.18:8080/", "http://10.0.0.18:8080/"),
            ("httpbox:8080", "http://httpbox:8080"),
            (
                "http://10.0.0.18:8080/gui/gui",
                "http://10.0.0.18:8080/gui/gui",
            ),
            (
                "https://u.example/utorrent/gui//",
                "https://u.example/utorrent/gui//",
            ),
        ] {
            assert_eq!(host(url), stored, "{url}");
        }
        let refused = |url: &str| {
            err(&ConfiguredDownloadClient {
                url: Some(url.into()),
                ..client(ClientProvider::Utorrent)
            })
        };
        for url in ["http://10.0.0.18:8080/gui/?token=x", "10.0.0.18:8080#f"] {
            assert!(refused(url).contains("query or fragment"), "{url}");
        }
        assert!(refused("ftp://10.0.0.18:21").contains("http://"));
    }

    #[test]
    fn torrent_fields_refuse_control_characters_the_url_parser_drops() {
        let qbit = ConfiguredDownloadClient {
            url: Some("http://10.0.0.16:8080/q\tb".into()),
            ..client(ClientProvider::Qbittorrent)
        };
        let transmission = ConfiguredDownloadClient {
            url: Some("http://10.0.0.15:9091/custom\n/rpc".into()),
            ..client(ClientProvider::Transmission)
        };
        let dir = ConfiguredDownloadClient {
            url: Some("http://10.0.0.16:8080".into()),
            client_directory: Some("/data/\ntorrents".into()),
            ..client(ClientProvider::Qbittorrent)
        };
        let watch = ConfiguredDownloadClient {
            directory: Some("/watch\r".into()),
            ..client(ClientProvider::Watchdir)
        };
        for (field, c) in [
            ("url", qbit),
            ("url", transmission),
            ("client_directory", dir),
            ("directory", watch),
        ] {
            let e = err(&c);
            assert!(e.contains(field) && e.contains("control"), "{field}: {e}");
        }
    }

    #[test]
    fn qbittorrent_url_refuses_a_query_or_fragment() {
        for url in ["http://10.0.0.16:8080/?x=1", "http://10.0.0.16:8080#f"] {
            let c = ConfiguredDownloadClient {
                url: Some(url.into()),
                ..client(ClientProvider::Qbittorrent)
            };
            assert!(err(&c).contains("query or fragment"), "{url}");
        }
    }

    fn transmission(url: &str) -> ConfiguredDownloadClient {
        ConfiguredDownloadClient {
            url: Some(url.into()),
            ..client(ClientProvider::Transmission)
        }
    }

    #[test]
    fn transmission_gets_its_rpc_path_unless_one_is_given() {
        let host = |url: &str| value(&transmission(url), "transmission_host");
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
            let e = err(&transmission(url));
            assert!(e.contains("query or fragment"), "{url}: {e}");
        }
        let c = transmission("http://10.0.0.15:9091");
        assert_eq!(value(&c, "transmission_username"), "None");
        assert_eq!(value(&c, "transmission_directory"), "None");
    }

    #[test]
    fn rtorrent_splits_the_rpc_path_out_of_the_host() {
        let c = |url: &str| ConfiguredDownloadClient {
            url: Some(url.into()),
            ..client(ClientProvider::Rtorrent)
        };
        let rt = c("https://rt.example:8443/user/RPC2");
        assert_eq!(value(&rt, "rtorrent_host"), "https://rt.example:8443");
        assert_eq!(value(&rt, "rtorrent_rpc_url"), "user/RPC2");
        let rt = c("http://10.0.0.17:5000/");
        assert_eq!(value(&rt, "rtorrent_host"), "http://10.0.0.17:5000");
        assert_eq!(value(&rt, "rtorrent_rpc_url"), "None");
        assert!(err(&c("scgi://10.0.0.17:5000")).contains("http"));
        assert!(err(&c("10.0.0.17:5000")).contains("scheme"));
        assert!(err(&c("http://10.0.0.17:5000/RPC2?x=1")).contains("query"));
    }

    #[test]
    fn torrent_urls_need_http_where_mylar_does() {
        for provider in [ClientProvider::Qbittorrent, ClientProvider::Transmission] {
            for url in ["ftp://h:1", "h.example:1"] {
                let c = ConfiguredDownloadClient {
                    provider: Some(provider),
                    url: Some(url.into()),
                    ..Default::default()
                };
                assert!(err(&c).contains("http"), "{provider:?} {url}");
            }
        }
    }

    #[test]
    fn directories_split_by_whose_view_they_are() {
        let c = ConfiguredDownloadClient {
            url: Some("http://10.0.0.16:8080".into()),
            directory: Some("/mylar/downloads".into()),
            client_directory: Some("/data/torrents".into()),
            ..client(ClientProvider::Qbittorrent)
        };
        assert_eq!(value(&c, "qbittorrent_folder"), "/data/torrents");
        assert_eq!(try_map(&c).unwrap().ignored, vec!["directory".to_owned()]);
    }

    #[test]
    fn watchdir_needs_a_directory_and_reports_ignored_fields() {
        let c = ConfiguredDownloadClient {
            url: Some("http://unused:1".into()),
            directory: Some("/watch".into()),
            ..client(ClientProvider::Watchdir)
        };
        let m = try_map(&c).unwrap();
        assert_eq!(
            values(&c),
            vec![
                ("Watchdir", "local_watchdir", "/watch".to_owned()),
                ("Watchdir", "torrent_local", "True".to_owned()),
                ("Client", "torrent_downloader", "0".to_owned()),
                ("Torrents", "enable_torrents", "True".to_owned()),
            ]
        );
        assert_eq!(m.ignored, vec!["url".to_owned()]);
        assert!(err(&client(ClientProvider::Watchdir)).contains("directory"));

        let c = ConfiguredDownloadClient {
            category: Some("comics".into()),
            priority: Some("High".into()),
            ..transmission("http://10.0.0.15:9091")
        };
        assert_eq!(
            try_map(&c).unwrap().ignored,
            vec!["category".to_owned(), "priority".to_owned()]
        );
    }

    #[test]
    fn torrent_passwords_are_encrypted_when_mylar_encrypts_them() {
        let on = ini(&[("encrypt_passwords", "True")]);
        for provider in [
            ClientProvider::Qbittorrent,
            ClientProvider::Deluge,
            ClientProvider::Transmission,
            ClientProvider::Rtorrent,
            ClientProvider::Utorrent,
        ] {
            let c = ConfiguredDownloadClient {
                provider: Some(provider),
                ..deluge("http://10.0.0.16:1")
            };
            let m = map(&on, &c).unwrap();
            let pw = m
                .settings
                .iter()
                .find(|s| s.key.ends_with("_password"))
                .unwrap();
            assert_eq!(
                secret::decode(&pw.value).as_deref(),
                Some("PW"),
                "{provider:?}"
            );
            assert!(!format!("{m:?}").contains(&pw.value), "{provider:?}");
        }
    }

    fn changed(saved: &[(&str, &str)], c: &ConfiguredDownloadClient) -> Vec<(String, String)> {
        plan(&ini(saved), c)
            .unwrap()
            .changes
            .into_iter()
            .map(|c| (c.setting.key.to_owned(), c.setting.value))
            .collect()
    }

    const QBIT_SAVED: &[(&str, &str)] = &[
        ("qbittorrent_host", "http://10.0.0.16:8080"),
        ("qbittorrent_username", "None"),
        ("qbittorrent_password", "PW"),
        ("qbittorrent_label", "comics"),
        ("torrent_downloader", "5"),
        ("enable_torrents", "True"),
    ];

    #[test]
    fn a_client_already_stored_plans_nothing() {
        let c = qbit("http://10.0.0.16:8080", "PW");
        assert!(plan(&ini(QBIT_SAVED), &c).unwrap().changes.is_empty());

        let mut saved = QBIT_SAVED.to_vec();
        saved.retain(|(k, _)| *k != "qbittorrent_username");
        assert!(changed(&saved, &c).is_empty());
    }

    #[test]
    fn forms_mylar_reads_alike_are_not_rewritten() {
        let c = qbit("http://10.0.0.16:8080", "PW");
        let with = |key: &str, v: &str| {
            let mut saved = QBIT_SAVED.to_vec();
            saved.retain(|(k, _)| *k != key);
            saved.push((key, v));
            changed(&saved, &c)
        };
        for (key, saved) in [
            ("enable_torrents", "true"),
            ("enable_torrents", "yes"),
            ("torrent_downloader", "05"),
        ] {
            assert!(with(key, saved).is_empty(), "{key}={saved}");
        }
        assert_eq!(
            with("qbittorrent_host", "http://10.0.0.17:8080"),
            vec![(
                "qbittorrent_host".to_owned(),
                "http://10.0.0.16:8080".to_owned()
            )]
        );
    }

    #[test]
    fn a_stale_value_is_cleared_to_none() {
        let q = qbit("http://10.0.0.16:8080", "PW");
        let diff = plan(&ini(&[("qbittorrent_folder", "/old")]), &q).unwrap();
        let folder = diff
            .changes
            .iter()
            .find(|c| c.setting.key == "qbittorrent_folder")
            .unwrap();
        assert_eq!(folder.setting.value, "None");
        assert_eq!(folder.current.as_deref(), Some("/old"));
        assert!(folder.clears);
        let host = diff
            .changes
            .iter()
            .find(|c| c.setting.key == "qbittorrent_host")
            .unwrap();
        assert!(!host.clears);
        let report = diff.report();
        assert_eq!(
            report.clears.iter().map(|c| &c.key).collect::<Vec<_>>(),
            ["qbittorrent_folder"]
        );
        assert!(!report.changes.iter().any(|c| c.key == "qbittorrent_folder"));
        assert!(report.changes.iter().any(|c| c.key == "qbittorrent_host"));
        for saved in ["None", "", " "] {
            let diff = plan(&ini(&[("qbittorrent_folder", saved)]), &q).unwrap();
            assert!(
                !diff
                    .changes
                    .iter()
                    .any(|c| c.setting.key == "qbittorrent_folder"),
                "{saved:?}"
            );
        }

        let rt = ConfiguredDownloadClient {
            url: Some("http://10.0.0.17:5000".into()),
            ..client(ClientProvider::Rtorrent)
        };
        assert!(changed(&[("rtorrent_rpc_url", "RPC2")], &rt)
            .contains(&("rtorrent_rpc_url".to_owned(), "None".to_owned())));
        let d = deluge("10.0.0.20:58846");
        assert!(changed(&[("deluge_download_directory", "/old")], &d)
            .contains(&("deluge_download_directory".to_owned(), String::new())));
        assert!(!changed(&[("deluge_download_directory", "")], &d)
            .iter()
            .any(|(k, _)| k == "deluge_download_directory"));
    }

    #[test]
    fn encrypted_values_compare_by_plaintext_only_when_mylar_decrypts() {
        let c = ConfiguredDownloadClient {
            username: Some("me".into()),
            ..qbit("http://10.0.0.16:8080", "PW")
        };
        let stored = secret::encode("PW").unwrap();
        let mut saved = QBIT_SAVED.to_vec();
        saved.retain(|(k, _)| *k != "qbittorrent_password" && *k != "qbittorrent_username");
        saved.push(("qbittorrent_password", &stored));
        saved.push(("qbittorrent_username", "me"));
        let off = changed(&saved, &c);
        assert_eq!(
            off,
            vec![("qbittorrent_password".to_owned(), "PW".to_owned())]
        );
        let mut yes = saved.clone();
        yes.push(("encrypt_passwords", "yes"));
        assert!(changed(&yes, &c).is_empty());
        let mut unparsed = saved.clone();
        unparsed.push(("encrypt_passwords", "maybe"));
        assert_eq!(changed(&unparsed, &c).len(), 1);

        saved.push(("encrypt_passwords", "True"));
        assert!(changed(&saved, &c).is_empty());

        let username = secret::encode("me").unwrap();
        let mut encoded_name = saved.clone();
        encoded_name.retain(|(k, _)| *k != "qbittorrent_username");
        encoded_name.push(("qbittorrent_username", &username));
        assert_eq!(
            changed(&encoded_name, &c),
            vec![("qbittorrent_username".to_owned(), "me".to_owned())]
        );

        let other = ConfiguredDownloadClient {
            password: Some("NEWPW".into()),
            ..c
        };
        let diff = changed(&saved, &other);
        assert_eq!(diff.len(), 1, "{diff:?}");
        assert_eq!(diff[0].0, "qbittorrent_password");
        assert_eq!(secret::decode(&diff[0].1).as_deref(), Some("NEWPW"));
    }

    #[test]
    fn a_missing_key_reads_as_its_mylar_default() {
        let c = qbit("http://10.0.0.16:8080", "PW");
        let mut saved = QBIT_SAVED.to_vec();
        saved.retain(|(k, _)| *k != "torrent_downloader");
        assert_eq!(
            changed(&saved, &c),
            vec![("torrent_downloader".to_owned(), "5".to_owned())]
        );

        let watch = ConfiguredDownloadClient {
            directory: Some("/watch".into()),
            ..client(ClientProvider::Watchdir)
        };
        assert_eq!(
            changed(&[("local_watchdir", "/watch")], &watch),
            vec![
                ("torrent_local".to_owned(), "True".to_owned()),
                ("enable_torrents".to_owned(), "True".to_owned()),
            ]
        );
        let diff = plan(&ini(&[("local_watchdir", "/watch")]), &watch).unwrap();
        assert!(diff
            .changes
            .iter()
            .all(|c| !c.clears && c.current.is_none()));
    }

    #[test]
    fn utorrent_host_compares_as_utorrent_py_builds_it() {
        let c = |url: &str| ConfiguredDownloadClient {
            url: Some(url.into()),
            ..client(ClientProvider::Utorrent)
        };
        let host = |saved: &str, url: &str| {
            changed(
                &[
                    ("utorrent_host", saved),
                    ("utorrent_label", "comics"),
                    ("torrent_downloader", "1"),
                    ("enable_torrents", "True"),
                ],
                &c(url),
            )
        };
        for saved in [
            "10.0.0.18:8080",
            "http://10.0.0.18:8080/",
            "http://10.0.0.18:8080/gui",
            "http://10.0.0.18:8080/gui/",
        ] {
            assert!(host(saved, "10.0.0.18:8080").is_empty(), "{saved}");
        }
        assert!(host("http://10.0.0.18:8080/gui", "http://10.0.0.18:8080/").is_empty());
        assert_eq!(
            host("http://10.0.0.18:8080/gui/gui", "http://10.0.0.18:8080/gui"),
            vec![(
                "utorrent_host".to_owned(),
                "http://10.0.0.18:8080/gui".to_owned()
            )]
        );
    }

    #[test]
    fn report_and_debug_withhold_secrets_and_show_the_rest() {
        let saved = [
            ("qbittorrent_host", "http://10.0.0.17:8080"),
            ("qbittorrent_password", "OLDPW"),
        ];
        let diff = plan(&ini(&saved), &qbit("http://10.0.0.16:8080", "NEWPW")).unwrap();
        let report = diff.report();
        let json = plugin_toolkit::serde_json::to_string(&report).unwrap();
        for out in [format!("{diff:?}"), format!("{report:?}"), json] {
            for secret in ["OLDPW", "NEWPW"] {
                assert!(!out.contains(secret), "{secret} in {out}");
            }
            assert!(out.contains(scrub::REDACTED), "{out}");
            assert!(
                out.contains("10.0.0.17:8080") && out.contains("10.0.0.16:8080"),
                "{out}"
            );
        }
        let get = |key: &str| report.changes.iter().find(|c| c.key == key).unwrap();
        let pw = get("qbittorrent_password");
        assert_eq!(pw.target, scrub::REDACTED);
        assert_eq!(pw.current.as_deref(), Some(scrub::REDACTED));
        assert!(!report
            .changes
            .iter()
            .any(|c| c.key == "qbittorrent_username"));
        assert_eq!(
            get("qbittorrent_host").current.as_deref(),
            Some("http://10.0.0.17:8080")
        );
        assert_eq!(pw.reason, "download client 'dl'");

        let cleared = ConfiguredDownloadClient {
            password: None,
            ..qbit("http://10.0.0.16:8080", "PW")
        };
        let report = plan(&ini(&saved), &cleared).unwrap().report();
        let pw = report
            .clears
            .iter()
            .find(|c| c.key == "qbittorrent_password")
            .unwrap();
        assert_eq!(pw.target, "None");
        assert_eq!(pw.current.as_deref(), Some(scrub::REDACTED));
    }
}
