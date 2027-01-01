use plugin_toolkit::prelude::*;

use crate::acquisition::{ClientProvider, ConfiguredDownloadClient};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TorrentClient {
    Qbittorrent,
    Deluge,
    Transmission,
    Rtorrent,
    Utorrent,
    Watchdir,
}

impl TorrentClient {
    const fn provider(self) -> ClientProvider {
        match self {
            Self::Qbittorrent => ClientProvider::Qbittorrent,
            Self::Deluge => ClientProvider::Deluge,
            Self::Transmission => ClientProvider::Transmission,
            Self::Rtorrent => ClientProvider::Rtorrent,
            Self::Utorrent => ClientProvider::Utorrent,
            Self::Watchdir => ClientProvider::Watchdir,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Qbittorrent => "qbittorrent",
            Self::Deluge => "deluge",
            Self::Transmission => "transmission",
            Self::Rtorrent => "rtorrent",
            Self::Utorrent => "utorrent",
            Self::Watchdir => "watchdir",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Torrent {
    pub(crate) client: TorrentClient,
    #[serde(default)]
    pub(crate) url: Option<String>,
    #[serde(default)]
    pub(crate) username: Option<String>,
    #[serde(default)]
    pub(crate) password_secret: Option<String>,
    #[serde(default)]
    pub(crate) category: Option<String>,
    #[serde(default)]
    pub(crate) directory: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(crate) struct Settings {
    #[serde(default)]
    pub(crate) usenet_retention: Option<u32>,
    #[serde(default)]
    pub(crate) torrent: Option<Torrent>,
    #[serde(default)]
    pub(crate) failed_download_handling: Option<bool>,
    #[serde(default)]
    pub(crate) failed_auto: Option<bool>,
}

impl Settings {
    pub(crate) fn parse(config: &str) -> Result<Self> {
        if config.trim().is_empty() {
            return Ok(Self::default());
        }
        plugin_toolkit::serde_json::from_str(config).context("mylar3 settings")
    }

    pub(crate) fn toggles(&self) -> Vec<(&'static str, bool)> {
        [
            ("failed_download_handling", self.failed_download_handling),
            ("failed_auto", self.failed_auto),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect()
    }
}

pub(crate) fn download_client(
    torrent: &Torrent,
    get_secret: impl Fn(&str) -> Result<String>,
) -> Result<ConfiguredDownloadClient> {
    let provider = torrent.client.provider();
    let username = torrent.username.as_deref().filter(|u| !u.is_empty());
    let password = match (provider, username, torrent.password_secret.as_deref()) {
        (ClientProvider::Watchdir, Some(_), _) => bail!("watchdir takes no username"),
        (ClientProvider::Deluge, None, _) => {
            bail!("deluge needs a username and its password_secret")
        }
        (_, Some(_), Some(secret)) => Some(get_secret(secret)?),
        (_, Some(_), None) => bail!("a torrent username needs its password_secret"),
        (_, None, _) => None,
    };
    let (directory, client_directory) = if provider == ClientProvider::Watchdir {
        (torrent.directory.clone(), None)
    } else {
        (None, torrent.directory.clone())
    };
    Ok(ConfiguredDownloadClient {
        provider: Some(provider),
        name: torrent.client.name().to_owned(),
        url: torrent.url.clone(),
        username: username.map(str::to_owned),
        password,
        category: torrent.category.clone(),
        directory,
        client_directory,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault(name: &str) -> Result<String> {
        match name {
            "op://orca/mylar3/torrent" => Ok("PW".into()),
            other => bail!("no secret named '{other}'"),
        }
    }

    fn torrent(client: TorrentClient, username: Option<&str>, secret: Option<&str>) -> Torrent {
        Torrent {
            client,
            url: Some("http://10.0.0.16:8080".into()),
            username: username.map(str::to_owned),
            password_secret: secret.map(str::to_owned),
            category: None,
            directory: Some("/watch".into()),
        }
    }

    #[test]
    fn parses_empty_and_json_settings() {
        assert_eq!(Settings::parse(" ").unwrap(), Settings::default());
        let s = Settings::parse(
            r#"{"usenet_retention":7000,"failed_auto":true,"torrent":{"client":"qbittorrent"}}"#,
        )
        .unwrap();
        assert_eq!(s.usenet_retention, Some(7000));
        assert_eq!(s.toggles(), vec![("failed_auto", true)]);
        assert_eq!(s.torrent.unwrap().client, TorrentClient::Qbittorrent);
        assert!(Settings::parse(r#"{"torrent":{"client":"sabnzbd"}}"#).is_err());
    }

    #[test]
    fn reads_the_password_from_its_secret_ref() {
        let t = torrent(
            TorrentClient::Qbittorrent,
            Some("admin"),
            Some("op://orca/mylar3/torrent"),
        );
        let c = download_client(&t, vault).unwrap();
        assert_eq!(c.password.as_deref(), Some("PW"));
        assert_eq!(c.client_directory.as_deref(), Some("/watch"));
        let t = torrent(TorrentClient::Qbittorrent, Some("admin"), Some("absent"));
        assert!(download_client(&t, vault)
            .unwrap_err()
            .to_string()
            .contains("absent"));
    }

    #[test]
    fn rejects_credentials_a_client_cannot_use_before_reading_a_secret() {
        let no_read = |_: &str| -> Result<String> { bail!("secret read") };
        let t = torrent(TorrentClient::Watchdir, Some("admin"), None);
        assert!(download_client(&t, no_read)
            .unwrap_err()
            .to_string()
            .contains("no username"));
        let t = torrent(TorrentClient::Deluge, None, None);
        assert!(download_client(&t, no_read)
            .unwrap_err()
            .to_string()
            .contains("needs a username"));
        let t = torrent(TorrentClient::Watchdir, None, None);
        let c = download_client(&t, no_read).unwrap();
        assert_eq!(c.directory.as_deref(), Some("/watch"));
        assert!(c.password.is_none());
    }
}
