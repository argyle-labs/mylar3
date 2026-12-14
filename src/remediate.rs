use plugin_toolkit::prelude::*;
use plugin_toolkit::scrub;
use plugin_toolkit::time::Timestamp;

use crate::acquisition::{self, ConfiguredDownloadClient};
use crate::api::{ConfigIni, Mylar, Wanted};
use crate::definitions::CONFIG_KEYS;
use crate::{secret, status};

const FORM_CHECKBOXES: &[&str] = &[
    "enable_https",
    "launch_browser",
    "backup_on_start",
    "keep_html_cache",
    "syno_fix",
    "auto_update",
    "annuals_on",
    "api_enabled",
    "nzb_startup_search",
    "enforce_perms",
    "sab_to_mylar",
    "torrent_local",
    "torrent_seedbox",
    "rtorrent_ssl",
    "rtorrent_verify",
    "rtorrent_startonload",
    "qbittorrent_ignore_ssl",
    "enable_torrents",
    "enable_rss",
    "experimental",
    "enable_torrent_search",
    "enable_32p",
    "enable_torznab",
    "newznab",
    "use_minsize",
    "use_maxsize",
    "ddump",
    "failed_download_handling",
    "sab_client_post_processing",
    "nzbget_client_post_processing",
    "failed_auto",
    "post_processing",
    "enable_check_folder",
    "enable_pre_scripts",
    "enable_snatch_script",
    "enable_extra_scripts",
    "enable_meta",
    "cbr2cbz_only",
    "ct_tag_cr",
    "ct_tag_cbl",
    "ct_cbz_overwrite",
    "cmtag_start_year_as_volume",
    "cmtag_volume",
    "setdefaultvolume",
    "rename_files",
    "replace_spaces",
    "zero_level",
    "sab_remove_completed",
    "sab_remove_failed",
    "lowercase_filenames",
    "autowant_upcoming",
    "autowant_all",
    "comic_cover_local",
    "cover_folder_local",
    "series_metadata_local",
    "alternate_latest_series_covers",
    "cvinfo",
    "snatchedtorrent_notify",
    "prowl_enabled",
    "prowl_onsnatch",
    "pushover_enabled",
    "pushover_onsnatch",
    "pushover_image",
    "mattermost_enabled",
    "mattermost_onsnatch",
    "boxcar_enabled",
    "boxcar_onsnatch",
    "pushbullet_enabled",
    "pushbullet_onsnatch",
    "telegram_enabled",
    "telegram_onsnatch",
    "telegram_image",
    "discord_enabled",
    "discord_onsnatch",
    "slack_enabled",
    "slack_onsnatch",
    "email_enabled",
    "email_enc",
    "email_ongrab",
    "email_onpost",
    "gotify_enabled",
    "gotify_server_url",
    "gotify_token",
    "gotify_onsnatch",
    "opds_enable",
    "opds_authentication",
    "opds_metainfo",
    "opds_pagesize",
    "enable_ddl",
    "enable_getcomics",
    "enable_airdcpp",
    "jd2_enable",
    "enable_external_server",
    "ddl_prefer_upscaled",
    "deluge_pause",
];

const PROVIDER_LISTS: &[(&str, &str, [&str; 6])] = &[
    (
        "extra_newznabs",
        "newznab",
        ["name", "host", "verify", "apikey", "uid", "enabled"],
    ),
    (
        "extra_torznabs",
        "torznab",
        ["name", "host", "verify", "apikey", "category", "enabled"],
    ),
];

const RETIRED_KEYS: &[&str] = &["host_return"];

const MYLAR_SECRETS: &[&str] = &[
    "extra_newznabs",
    "extra_torznabs",
    "comicvine_api",
    "prowl_keys",
    "pushover_userkey",
    "passkey_32p",
    "username_32p",
    "seedbox_pass",
    "tab_pass",
    "pp_sshpasswd",
];

const ENCRYPTED_PREFIX: &str = "^~$z$";

pub(crate) const DEFAULT_USENET_RETENTION: u32 = 6000;

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SettingChange {
    #[orca(description = "`config.ini` key.")]
    pub(crate) key: String,
    #[orca(description = "`None` when the key is absent from `config.ini`.")]
    pub(crate) current: Option<String>,
    pub(crate) target: String,
    pub(crate) reason: String,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigureReport {
    pub(crate) name: String,
    pub(crate) changes: Vec<SettingChange>,
    #[orca(description = "Drift this tool will not write, with what to set by hand.")]
    pub(crate) manual: Vec<String>,
    #[orca(description = "No changes and nothing manual.")]
    pub(crate) in_sync: bool,
    #[serde(flatten)]
    pub(crate) write: WriteOutcome,
    pub(crate) dry_run: bool,
}

#[orca_struct]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WriteOutcome {
    #[orca(description = "Mylar accepted the settings form.")]
    pub(crate) applied: bool,
    #[orca(description = "A re-read after the write shows every change and nothing else moved.")]
    pub(crate) verified: bool,
}

pub(crate) fn plan(
    ini: &ConfigIni,
    usenet_retention: Option<u32>,
    floor: u32,
) -> (Vec<SettingChange>, Vec<String>) {
    let mut changes = Vec::new();
    let mut manual = Vec::new();
    let current = ini.int("usenet_retention");
    let target = usenet_retention.map_or_else(
        || {
            current
                .is_none_or(|c| c < i64::from(floor))
                .then_some(floor)
        },
        |t| (current != Some(i64::from(t))).then_some(t),
    );
    if let Some(t) = usenet_retention.filter(|t| *t < floor) {
        manual.push(format!(
            "usenet_retention={t} hides Wanted issues released before its cutoff; {floor} \
             reaches the oldest"
        ));
    }
    if let Some(target) = target {
        changes.push(SettingChange {
            key: "usenet_retention".into(),
            current: ini.get("usenet_retention").map(str::to_owned),
            target: target.to_string(),
            reason: "sent to indexers as newznab maxage; older posts are never returned".into(),
        });
    }
    if ini.flag("newznab") == Some(true)
        && ini.int("nzb_downloader") == Some(3)
        && ini.get("sab_host").is_some()
    {
        let mapped = ini.get("sab_directory").is_some() || ini.flag("sab_to_mylar") == Some(true);
        if ini.get("sab_apikey").is_some() && mapped {
            changes.push(SettingChange {
                key: "nzb_downloader".into(),
                current: Some("3".into()),
                target: "0".into(),
                reason: "with no downloader Mylar aborts every NZB search; SABnzbd is configured"
                    .into(),
            });
        } else {
            manual.push(
                "nzb_downloader=3 (none) aborts every NZB search; set sab_apikey and \
                 sab_directory (or sab_to_mylar) for the SABnzbd at sab_host, then select \
                 SABnzbd"
                    .into(),
            );
        }
    }
    (changes, manual)
}

pub(crate) fn retention_floor(wanted: &Wanted, now: Timestamp) -> u32 {
    wanted
        .issues
        .iter()
        .chain(&wanted.annuals)
        .filter_map(status::issue_date)
        .min()
        .and_then(|d| status::covering_days(&d, now))
        .and_then(|d| u32::try_from(d).ok())
        .map_or(DEFAULT_USENET_RETENTION, |d| {
            d.max(DEFAULT_USENET_RETENTION)
        })
}

pub(crate) fn plan_toggles(ini: &ConfigIni, toggles: &[(&str, bool)]) -> Vec<SettingChange> {
    toggles
        .iter()
        .filter(|(key, on)| ini.flag(key) != Some(*on))
        .map(|(key, on)| SettingChange {
            key: key.to_string(),
            current: ini.get(key).map(str::to_owned),
            target: if *on { "True" } else { "False" }.into(),
            reason: "requested".into(),
        })
        .collect()
}

pub(crate) fn plan_torrent(
    ini: &ConfigIni,
    client: &ConfiguredDownloadClient,
) -> Result<(Vec<SettingChange>, Vec<SettingChange>)> {
    let mut diff = acquisition::plan(ini, client)?;
    if client.username.is_none() && client.password.is_none() {
        diff.changes.retain(|c| {
            !(c.setting.key.ends_with("_username") || c.setting.key.ends_with("_password"))
        });
    }
    if !diff.ignored.is_empty() {
        bail!(
            "torrent client '{}' has no Mylar setting for [{}]",
            client.name,
            diff.ignored.join(", ")
        );
    }
    let report = diff.report();
    let shown = report.changes.into_iter().chain(report.clears).collect();
    let posted = diff
        .changes
        .iter()
        .map(|c| {
            let v = &c.setting.value;
            let target = if c.clears {
                String::new()
            } else {
                secret::decode(v).unwrap_or_else(|| v.clone())
            };
            SettingChange {
                key: c.setting.key.to_owned(),
                current: None,
                target,
                reason: String::new(),
            }
        })
        .collect();
    Ok((shown, posted))
}

pub(crate) fn form(ini: &ConfigIni, changes: &[SettingChange]) -> Result<Vec<(String, String)>> {
    if ini.flag("minimal_ini") != Some(false) {
        bail!("minimal_ini is not False: config.ini may omit default values, so the settings form cannot be re-posted unchanged");
    }
    let missing: Vec<&str> = FORM_CHECKBOXES
        .iter()
        .copied()
        .filter(|k| !ini.has(k))
        .collect();
    if !missing.is_empty() {
        bail!(
            "this Mylar's settings lack form checkboxes [{}]; its version does not match the form this tool re-posts",
            missing.join(", ")
        );
    }
    let unknown: Vec<&str> = ini
        .0
        .keys()
        .map(String::as_str)
        .filter(|k| CONFIG_KEYS.binary_search(k).is_err() && !RETIRED_KEYS.contains(k))
        .collect();
    if !unknown.is_empty() {
        bail!(
            "this Mylar's settings hold keys Mylar v0.11.0 does not define [{}]; its form may differ from the one this tool re-posts",
            unknown.join(", ")
        );
    }
    let mut fields: Vec<(String, String)> = changes
        .iter()
        .map(|c| (c.key.clone(), c.target.clone()))
        .collect();
    for key in FORM_CHECKBOXES {
        if !changes.iter().any(|c| c.key == *key) {
            fields.push((
                key.to_string(),
                ini.0.get(*key).cloned().unwrap_or_default(),
            ));
        }
    }
    for (ini_key, prefix, columns) in PROVIDER_LISTS {
        let Some(raw) = ini.get(ini_key) else {
            continue;
        };
        let parts: Vec<&str> = raw.split(", ").collect();
        if !parts.len().is_multiple_of(7) {
            bail!("{ini_key} does not split into 7-field provider rows; refusing to re-post it");
        }
        let mut ids = std::collections::BTreeSet::new();
        for row in parts.chunks(7) {
            let &[name, _, _, _, _, _, id] = row else {
                bail!(
                    "{ini_key} does not split into 7-field provider rows; refusing to re-post it"
                );
            };
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
                bail!("{ini_key} has a provider row with a non-numeric id; refusing to re-post it");
            }
            if !ids.insert(id) {
                bail!("{ini_key} has two provider rows with id {id}; refusing to re-post it");
            }
            if name.is_empty() {
                bail!("{ini_key} provider {id} has no name; re-posting would rename or delete it");
            }
            for (column, value) in columns.iter().zip(row) {
                fields.push((format!("{prefix}_{column}{id}"), value.to_string()));
            }
        }
    }
    if fields.iter().any(|(_, v)| v.starts_with(ENCRYPTED_PREFIX)) {
        bail!("a re-posted setting holds an encrypted value, which Mylar would encrypt again");
    }
    Ok(fields)
}

fn normalized(v: &str) -> std::borrow::Cow<'_, [u8]> {
    let Some(b64) = v.strip_prefix(ENCRYPTED_PREFIX) else {
        return v.as_bytes().into();
    };
    match base64_decode(b64) {
        Some(mut bytes) if bytes.len() >= 8 => {
            bytes.truncate(bytes.len() - 8);
            bytes.into()
        }
        _ => v.as_bytes().into(),
    }
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let [low, ..] = (acc >> bits).to_le_bytes();
            out.push(low);
        }
    }
    Some(out)
}

fn shown(key: &str, planned: &[SettingChange]) -> bool {
    let visible = (FORM_CHECKBOXES.contains(&key) && !key.starts_with("gotify_"))
        || planned.iter().any(|c| c.key == key);
    visible && !scrub::is_sensitive_key(key) && !MYLAR_SECRETS.contains(&key)
}

fn changed<'a>(
    before: &'a ConfigIni,
    after: &'a ConfigIni,
    planned: &[SettingChange],
) -> Vec<&'a str> {
    let keys: std::collections::BTreeSet<&String> = before.0.keys().chain(after.0.keys()).collect();
    keys.into_iter()
        .filter(|k| !planned.iter().any(|c| &c.key == *k))
        .filter(|k| {
            before.0.get(*k).map(|v| normalized(v)) != after.0.get(*k).map(|v| normalized(v))
        })
        .map(String::as_str)
        .collect()
}

fn diff(before: &ConfigIni, after: &ConfigIni, planned: &[SettingChange]) -> Vec<String> {
    changed(before, after, planned)
        .into_iter()
        .map(|k| {
            let show = |v: Option<&String>| match v {
                None => "unset".to_owned(),
                Some(_) if !shown(k, planned) => scrub::REDACTED.to_owned(),
                Some(v) => v.clone(),
            };
            format!("{k}: {} -> {}", show(before.0.get(k)), show(after.0.get(k)))
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ConfigureRequest<'a> {
    pub(crate) usenet_retention: Option<u32>,
    pub(crate) torrent: Option<&'a ConfiguredDownloadClient>,
    pub(crate) toggles: &'a [(&'a str, bool)],
    pub(crate) execute: bool,
}

struct ConfigurePlan<'a> {
    changes: Vec<SettingChange>,
    manual: Vec<String>,
    posted: Vec<SettingChange>,
    toggles: Vec<(&'a str, bool)>,
}

fn plan_request<'a>(
    before: &ConfigIni,
    req: &ConfigureRequest<'a>,
    floor: u32,
) -> Result<ConfigurePlan<'a>> {
    let (mut changes, mut manual) = plan(before, req.usenet_retention, floor);
    let explicit = req
        .toggles
        .iter()
        .any(|(k, _)| *k == "failed_download_handling");
    let mut toggles = req.toggles.to_vec();
    if !explicit {
        toggles.push(("failed_download_handling", true));
    }
    changes.extend(plan_toggles(before, &toggles));
    if !explicit {
        for c in changes
            .iter_mut()
            .filter(|c| c.key == "failed_download_handling")
        {
            c.reason = "off, Mylar keeps no failed list and re-grabs the same release after a \
                        failed download"
                .into();
            manual.push(
                "failed_download_handling was off in Mylar; orca turned it on (repeat-grab \
                 guard). Pass --failed-download-handling false to keep it off."
                    .into(),
            );
        }
    }
    let mut posted = changes.clone();
    if let Some(client) = req.torrent {
        let (shown, values) = plan_torrent(before, client)?;
        changes.extend(shown);
        posted.extend(values);
    }
    Ok(ConfigurePlan {
        changes,
        manual,
        posted,
        toggles,
    })
}

pub(crate) async fn configure(
    name: &str,
    m: &Mylar,
    req: ConfigureRequest<'_>,
) -> Result<ConfigureReport> {
    let ConfigureRequest {
        usenet_retention,
        torrent,
        execute,
        ..
    } = req;
    if usenet_retention == Some(0) {
        bail!("usenet_retention must be at least 1 day");
    }
    let before = m
        .config()
        .await
        .context("read Mylar's settings to plan configure")?;
    let wanted = m
        .wanted()
        .await
        .context("read Mylar's Wanted list to size usenet_retention")?;
    let floor = retention_floor(&wanted, Timestamp::now());
    let ConfigurePlan {
        mut changes,
        manual,
        posted,
        toggles,
    } = plan_request(&before, &req, floor)?;
    let toggles = toggles.as_slice();
    if !execute {
        for c in changes.iter_mut().filter(|c| c.key.ends_with("_password")) {
            c.target = "will be set".into();
        }
    }
    let mut report = ConfigureReport {
        name: name.to_owned(),
        in_sync: changes.is_empty() && manual.is_empty(),
        changes,
        manual,
        write: WriteOutcome::default(),
        dry_run: !execute,
    };
    if !execute || report.changes.is_empty() {
        return Ok(report);
    }
    let fields = form(&before, &posted)?;
    let fresh = m
        .config()
        .await
        .context("re-read Mylar's settings before writing")?;
    let moved = diff(&before, &fresh, &[]);
    if !moved.is_empty() {
        bail!(
            "Mylar's settings changed since the plan was read: [{}]; nothing written, re-run",
            moved.join(", ")
        );
    }
    if let Err(e) = m.config_update(fields).await {
        match m.config().await {
            Ok(after) => {
                let moved = diff(&before, &after, &[]);
                bail!(
                    "{e:#}; settings now differ from before by: [{}]",
                    moved.join(", ")
                );
            }
            Err(re) => bail!("{e:#}; re-reading settings to see what changed failed: {re:#}"),
        }
    }
    report.write.applied = true;
    let after = m
        .config()
        .await
        .context("settings were submitted; re-read to verify failed")?;
    let mut drift = plan(&after, usenet_retention, floor).0;
    drift.extend(plan_toggles(&after, toggles));
    if let Some(client) = torrent {
        drift.extend(plan_torrent(&after, client)?.0);
    }
    verify(&before, &after, &drift, &report.changes)?;
    report.write.verified = true;
    Ok(report)
}

fn verify(
    before: &ConfigIni,
    after: &ConfigIni,
    drift: &[SettingChange],
    changes: &[SettingChange],
) -> Result<()> {
    let missed: Vec<&str> = drift
        .iter()
        .filter_map(|c| changes.iter().find(|p| p.key == c.key))
        .map(|c| c.key.as_str())
        .collect();
    let side_effects = diff(before, after, changes);
    if missed.is_empty() && side_effects.is_empty() {
        return Ok(());
    }
    let prior: Vec<String> = changed(before, after, changes)
        .into_iter()
        .filter(|k| shown(k, changes))
        .map(|k| format!("{k}={}", before.0.get(k).map_or("unset", String::as_str)))
        .collect();
    let mut parts = Vec::new();
    if !missed.is_empty() {
        parts.push(format!("[{}] still drift", missed.join(", ")));
    }
    if !side_effects.is_empty() {
        parts.push(format!(
            "other settings moved: [{}]",
            side_effects.join(", ")
        ));
    }
    if !prior.is_empty() {
        parts.push(format!(
            "prior values to restore by hand: [{}]",
            prior.join(", ")
        ));
    }
    bail!(
        "mylar3.configure submitted the settings form, but {}",
        parts.join("; ")
    )
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklogProcess {
    pub(crate) name: String,
    #[orca(description = "The requested folder with `.` and repeated or trailing `/` removed.")]
    pub(crate) folder: String,
    #[orca(
        description = "Mylar setting and path that contain `folder`, e.g. `sab_directory /downloads/complete`."
    )]
    pub(crate) allowed_by: String,
    #[orca(description = "Issues stuck at Snatched past the threshold before this call.")]
    pub(crate) stuck_snatched: usize,
    pub(crate) stuck_hours: u32,
    #[orca(description = "Mylar accepted the post-processing request.")]
    pub(crate) queued: bool,
    pub(crate) mylar_reply: Option<String>,
    pub(crate) dry_run: bool,
}

fn components(path: &str) -> Option<Vec<&str>> {
    if !path.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = path
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    (!parts.contains(&"..")).then_some(parts)
}

fn confining_components(root: &str) -> Option<Vec<&str>> {
    components(root).filter(|r| !r.is_empty())
}

pub(crate) fn check_folder(ini: &ConfigIni, folder: &str) -> Result<(String, String)> {
    let parts = components(folder).ok_or_else(|| {
        anyhow!("folder must be an absolute path without `..`, as Mylar's container sees it")
    })?;
    if parts.is_empty() {
        bail!("folder must not be `/`");
    }
    let resolved = format!("/{}", parts.join("/"));
    let dest = ini
        .get("destination_dir")
        .and_then(|d| components(d).map(|c| (d, c)))
        .ok_or_else(|| {
            anyhow!("destination_dir is unset or not an absolute path; cannot rule out the library")
        })?;
    if parts.starts_with(&dest.1) || dest.1.starts_with(&parts) {
        bail!(
            "{resolved} overlaps the library destination_dir {}; post-processing it would move library files",
            dest.0
        );
    }
    let roots: Vec<(&str, &str)> = ["sab_directory", "check_folder"]
        .into_iter()
        .filter_map(|k| ini.get(k).map(|v| (k, v)))
        .collect();
    for (key, root) in &roots {
        if confining_components(root).is_some_and(|r| parts.starts_with(&r)) {
            return Ok((resolved, format!("{key} {root}")));
        }
    }
    let known: Vec<String> = roots.iter().map(|(k, v)| format!("{k}={v}")).collect();
    bail!(
        "{resolved} is not inside sab_directory or check_folder [{}]",
        known.join(", ")
    )
}

pub(crate) async fn process_backlog(
    name: &str,
    m: &Mylar,
    folder: &str,
    stuck_hours: u32,
    execute: bool,
) -> Result<BacklogProcess> {
    let ini = m
        .config()
        .await
        .context("read Mylar's settings to check the folder")?;
    let (folder, allowed_by) = check_folder(&ini, folder)?;
    let history = status::current(m, m.history().await?, stuck_hours, Timestamp::now()).await?;
    let stuck = status::stuck(&history, stuck_hours, Timestamp::now()).count;
    let mylar_reply = if execute {
        Some(m.force_process(&folder).await?)
    } else {
        None
    };
    Ok(BacklogProcess {
        name: name.to_owned(),
        folder,
        allowed_by,
        stuck_snatched: stuck,
        stuck_hours,
        queued: mylar_reply.is_some(),
        mylar_reply,
        dry_run: !execute,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::matchers::{method, path, query_param};
    use crate::mock::{Mock, MockServer, ResponseTemplate};
    use plugin_toolkit::serde_json::json;

    const UPSTREAM_V0110: &str = r"['enable_https', 'launch_browser', 'backup_on_start', 'keep_html_cache', 'syno_fix', 'auto_update', 'annuals_on', 'api_enabled', 'nzb_startup_search',
'enforce_perms', 'sab_to_mylar', 'torrent_local', 'torrent_seedbox', 'rtorrent_ssl', 'rtorrent_verify', 'rtorrent_startonload', 'qbittorrent_ignore_ssl',
'enable_torrents', 'enable_rss', 'experimental', 'enable_torrent_search', 'enable_32p', 'enable_torznab',
'newznab', 'use_minsize', 'use_maxsize', 'ddump', 'failed_download_handling', 'sab_client_post_processing', 'nzbget_client_post_processing',
'failed_auto', 'post_processing', 'enable_check_folder', 'enable_pre_scripts', 'enable_snatch_script', 'enable_extra_scripts',
'enable_meta', 'cbr2cbz_only', 'ct_tag_cr', 'ct_tag_cbl', 'ct_cbz_overwrite', 'cmtag_start_year_as_volume', 'cmtag_volume', 'setdefaultvolume',
'rename_files', 'replace_spaces', 'zero_level', 'sab_remove_completed', 'sab_remove_failed',
'lowercase_filenames', 'autowant_upcoming', 'autowant_all', 'comic_cover_local', 'cover_folder_local', 'series_metadata_local', 'alternate_latest_series_covers', 'cvinfo', 'snatchedtorrent_notify',
'prowl_enabled', 'prowl_onsnatch', 'pushover_enabled', 'pushover_onsnatch', 'pushover_image', 'mattermost_enabled', 'mattermost_onsnatch', 'boxcar_enabled',
'boxcar_onsnatch', 'pushbullet_enabled', 'pushbullet_onsnatch', 'telegram_enabled', 'telegram_onsnatch', 'telegram_image', 'discord_enabled', 'discord_onsnatch', 'slack_enabled', 'slack_onsnatch',
'email_enabled', 'email_enc', 'email_ongrab', 'email_onpost', 'gotify_enabled', 'gotify_server_url', 'gotify_token', 'gotify_onsnatch', 'opds_enable', 'opds_authentication', 'opds_metainfo', 'opds_pagesize', 'enable_ddl',
'enable_getcomics', 'enable_airdcpp', 'jd2_enable', 'enable_external_server', 'ddl_prefer_upscaled', 'deluge_pause']";

    fn table(overrides: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut rows: Vec<(String, String)> = FORM_CHECKBOXES
            .iter()
            .map(|k| (k.to_string(), "False".to_owned()))
            .collect();
        for (k, v) in [
            ("minimal_ini", "False"),
            ("failed_download_handling", "True"),
            ("usenet_retention", "3500"),
            ("newznab", "True"),
            ("post_processing", "True"),
            ("api_enabled", "True"),
            ("gotify_server_url", "https://gotify.example"),
            ("gotify_token", "GTOKEN"),
            ("opds_pagesize", "30"),
            ("nzb_downloader", "0"),
            ("sab_host", "http://10.0.0.15:8080"),
            ("sab_apikey", "SABKEY"),
            ("sab_directory", "/downloads/complete"),
            ("check_folder", "None"),
            ("destination_dir", "/comics"),
            ("comicvine_api", "CVKEY"),
            (
                "extra_newznabs",
                "NZBGeek, https://api.nzbgeek.info, 0, KEY1, , 1, 1, DOGnzb, https://api.dognzb.cr, 1, KEY2, 7030#7020, 0, 4",
            ),
            ("extra_torznabs", "Jackett, http://10.0.0.16:9117/api, 0, TKEY, 7030#8000, 1, 6"),
        ] {
            set(&mut rows, k, v);
        }
        for (k, v) in overrides {
            set(&mut rows, k, v);
        }
        rows
    }

    fn set(rows: &mut Vec<(String, String)>, k: &str, v: &str) {
        match rows.iter_mut().find(|(key, _)| key == k) {
            Some(row) => row.1 = v.to_owned(),
            None => rows.push((k.to_owned(), v.to_owned())),
        }
    }

    fn unset(rows: &mut Vec<(String, String)>, k: &str) {
        rows.retain(|(key, _)| key != k);
    }

    fn ini(rows: &[(String, String)]) -> ConfigIni {
        ConfigIni(rows.iter().cloned().collect())
    }

    fn json_rows(rows: &[(String, String)]) -> impl Serialize {
        json!({ "aaData": rows.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>() })
    }

    fn server(reads: &[Vec<(String, String)>], update: ResponseTemplate) -> MockServer {
        let server = MockServer::start();
        for (i, rows) in reads.iter().enumerate() {
            let mock = Mock::given(method("GET"))
                .and(path("/getConfig"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json_rows(rows)));
            if i + 1 < reads.len() {
                mock.up_to_n_times(1).mount(&server);
            } else {
                mock.mount(&server);
            }
        }
        Mock::given(method("POST"))
            .and(path("/configUpdate"))
            .respond_with(update)
            .mount(&server);
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getHistory"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true,
                "data": [{"IssueID": "1", "DateAdded": "2020-01-01 00:00:00", "Status": "Snatched"}]
            })))
            .mount(&server);
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "getWanted"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"issues": []})))
            .mount(&server);
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "forceProcess"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "Successfully submitted request for post-processing for Manual Run",
            ))
            .mount(&server);
        server
    }

    fn ok() -> ResponseTemplate {
        ResponseTemplate::new(200)
    }

    fn mylar(server: &MockServer) -> Mylar {
        Mylar::new(&server.uri(), "KEY", None)
    }

    fn writes(server: &MockServer) -> usize {
        server
            .received_requests()
            .into_iter()
            .filter(|r| {
                r.url.path() == "/configUpdate"
                    || r.url
                        .query()
                        .is_some_and(|q| q.contains("cmd=forceProcess"))
            })
            .count()
    }

    fn posted_form(server: &MockServer) -> Vec<(String, String)> {
        let req = server
            .received_requests()
            .into_iter()
            .find(|r| r.url.path() == "/configUpdate")
            .expect("configUpdate posted");
        String::from_utf8(req.body)
            .unwrap()
            .split('&')
            .map(|pair| {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                let dec = |s: &str| plugin_toolkit::url::decode(&s.replace('+', " ")).unwrap();
                (dec(k), dec(v))
            })
            .collect()
    }

    fn change(key: &str, target: &str) -> SettingChange {
        SettingChange {
            key: key.into(),
            current: None,
            target: target.into(),
            reason: String::new(),
        }
    }

    #[test]
    fn checkbox_list_matches_upstream_v0110() {
        let mut upstream: Vec<&str> = UPSTREAM_V0110.split('\'').skip(1).step_by(2).collect();
        assert_eq!(upstream.len(), 95);
        let mut ours = FORM_CHECKBOXES.to_vec();
        upstream.sort_unstable();
        ours.sort_unstable();
        assert_eq!(ours, upstream);
    }

    #[test]
    fn dry_run_plans_retention_and_writes_nothing() {
        crate::mock::run(async {
            let server = server(&[table(&[])], ok());
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: None,
                    toggles: &[],
                    execute: false,
                },
            )
            .await
            .unwrap();
            assert!(r.dry_run && !r.write.applied && !r.in_sync);
            assert_eq!(r.changes.len(), 1);
            assert_eq!(r.changes[0].key, "usenet_retention");
            assert_eq!(r.changes[0].current.as_deref(), Some("3500"));
            assert_eq!(r.changes[0].target, "6000");
            assert_eq!(writes(&server), 0);
        });
    }

    #[test]
    fn execute_fixes_retention_and_reposts_the_whole_form() {
        crate::mock::run(async {
            let before = table(&[("keep_html_cache", "True"), ("jd2_enable", "True")]);
            let after = table(&[
                ("keep_html_cache", "True"),
                ("jd2_enable", "True"),
                ("usenet_retention", "6000"),
            ]);
            let server = server(&[before.clone(), before.clone(), after], ok());
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: None,
                    toggles: &[],
                    execute: true,
                },
            )
            .await
            .unwrap();
            assert!(r.write.applied && r.write.verified && !r.dry_run, "{r:?}");

            let form = posted_form(&server);
            let get = |k: &str| form.iter().find(|(f, _)| f == k).map(|(_, v)| v.as_str());
            assert_eq!(get("usenet_retention"), Some("6000"));
            let current = ini(&before);
            for key in FORM_CHECKBOXES {
                assert_eq!(get(key), current.0.get(*key).map(String::as_str), "{key}");
            }
            assert_eq!(get("newznab_name1"), Some("NZBGeek"));
            assert_eq!(get("newznab_uid1"), Some(""));
            assert_eq!(get("newznab_apikey4"), Some("KEY2"));
            assert_eq!(get("newznab_uid4"), Some("7030#7020"));
            assert_eq!(get("newznab_enabled4"), Some("0"));
            assert_eq!(get("torznab_name6"), Some("Jackett"));
            assert_eq!(get("torznab_host6"), Some("http://10.0.0.16:9117/api"));
            assert_eq!(get("torznab_verify6"), Some("0"));
            assert_eq!(get("torznab_apikey6"), Some("TKEY"));
            assert_eq!(get("torznab_category6"), Some("7030#8000"));
            assert_eq!(get("torznab_enabled6"), Some("1"));
            assert_eq!(get("sab_host"), None);
            assert_eq!(get("comicvine_api"), None);
        });
    }

    #[test]
    fn execute_in_sync_writes_nothing() {
        crate::mock::run(async {
            let server = server(&[table(&[("usenet_retention", "6000")])], ok());
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: None,
                    toggles: &[],
                    execute: true,
                },
            )
            .await
            .unwrap();
            assert!(r.in_sync && !r.dry_run && !r.write.applied);
            assert_eq!(writes(&server), 0);
        });
    }

    #[test]
    fn execute_fails_on_side_effects_with_redacted_diff_and_prior_values() {
        crate::mock::run(async {
            let before = table(&[]);
            let after = table(&[
                ("usenet_retention", "6000"),
                ("api_enabled", "False"),
                ("sab_apikey", "LEAKED"),
                ("gotify_token", "GLEAK"),
            ]);
            let server = server(&[before.clone(), before, after], ok());
            let err = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: None,
                    toggles: &[],
                    execute: true,
                },
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(err.contains("api_enabled: True -> False"), "{err}");
            assert!(err.contains("api_enabled=True"), "{err}");
            assert!(err.contains("sab_apikey: *** -> ***"), "{err}");
            assert!(err.contains("gotify_token: ***"), "{err}");
            for secret in ["SABKEY", "LEAKED", "GTOKEN", "GLEAK"] {
                assert!(!err.contains(secret), "{secret} in {err}");
            }
        });
    }

    #[test]
    fn execute_errors_when_the_change_does_not_land() {
        crate::mock::run(async {
            let server = server(&[table(&[])], ok());
            let err = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: None,
                    toggles: &[],
                    execute: true,
                },
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(err.contains("[usenet_retention] still drift"), "{err}");
            assert!(
                !err.contains("[]") && !err.contains("other settings"),
                "{err}"
            );
        });
    }

    #[test]
    fn execute_refuses_when_settings_move_after_the_plan() {
        crate::mock::run(async {
            let before = table(&[]);
            let moved = table(&[("post_processing", "False")]);
            let server = server(&[before, moved], ok());
            let err = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: None,
                    toggles: &[],
                    execute: true,
                },
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(err.contains("changed since the plan"), "{err}");
            assert!(err.contains("post_processing: True -> False"), "{err}");
            assert_eq!(writes(&server), 0);
        });
    }

    #[test]
    fn rejected_write_reports_what_moved() {
        crate::mock::run(async {
            let before = table(&[]);
            let after = table(&[("enable_rss", "True")]);
            let server = server(
                &[before.clone(), before, after],
                ResponseTemplate::new(200).set_body_string("<html>Traceback</html>"),
            );
            let err = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: None,
                    toggles: &[],
                    execute: true,
                },
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(err.contains("unexpected reply"), "{err}");
            assert!(err.contains("enable_rss: False -> True"), "{err}");
        });
    }

    fn qbit() -> ConfiguredDownloadClient {
        ConfiguredDownloadClient {
            provider: Some(acquisition::ClientProvider::Qbittorrent),
            name: "qbittorrent".into(),
            url: Some("http://10.0.0.16:8080".into()),
            username: Some("admin".into()),
            password: Some("QBPASS".into()),
            category: Some("comics".into()),
            ..Default::default()
        }
    }

    #[test]
    fn execute_switches_torrent_client_posting_plaintext_and_reporting_redacted() {
        crate::mock::run(async {
            let base = [
                ("usenet_retention", "6000"),
                ("encrypt_passwords", "True"),
                ("enable_torrents", "True"),
                ("torrent_downloader", "4"),
            ];
            let before = table(&base);
            let mut after = table(&base);
            for (k, v) in [
                ("torrent_downloader", "5"),
                ("qbittorrent_host", "http://10.0.0.16:8080"),
                ("qbittorrent_username", "admin"),
                ("qbittorrent_label", "comics"),
            ] {
                set(&mut after, k, v);
            }
            let stored = secret::encode("QBPASS").unwrap();
            set(&mut after, "qbittorrent_password", &stored);
            let server = server(&[before.clone(), before, after], ok());
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: Some(&qbit()),
                    toggles: &[],
                    execute: true,
                },
            )
            .await
            .unwrap();
            assert!(r.write.applied && r.write.verified, "{r:?}");
            let keys: Vec<&str> = r.changes.iter().map(|c| c.key.as_str()).collect();
            for k in [
                "torrent_downloader",
                "qbittorrent_host",
                "qbittorrent_username",
                "qbittorrent_password",
                "qbittorrent_label",
            ] {
                assert!(keys.contains(&k), "{k} in {keys:?}");
            }
            assert!(!format!("{r:?}").contains("QBPASS"));
            let posted = posted_form(&server);
            let get = |k: &str| {
                posted
                    .iter()
                    .find(|(key, _)| key == k)
                    .map(|(_, v)| v.as_str())
            };
            assert_eq!(get("qbittorrent_password"), Some("QBPASS"));
            assert_eq!(get("torrent_downloader"), Some("5"));
            assert_eq!(get("enable_torrents"), Some("True"));
        });
    }

    #[test]
    fn torrent_client_dry_run_writes_nothing() {
        crate::mock::run(async {
            let server = server(&[table(&[("usenet_retention", "6000")])], ok());
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: Some(&qbit()),
                    toggles: &[],
                    execute: false,
                },
            )
            .await
            .unwrap();
            assert!(r.dry_run && !r.in_sync && !r.write.applied);
            assert_eq!(writes(&server), 0);
        });
    }

    #[test]
    fn dry_run_reports_a_set_password_as_will_be_set_and_out_of_sync() {
        crate::mock::run(async {
            let mut rows = landed(&torrent_base(), &qbit());
            set(&mut rows, "qbittorrent_password", "STORED");
            let server = server(&[rows], ok());
            let mut client = qbit();
            client.password = Some("dry-run-placeholder".into());
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: Some(&client),
                    toggles: &[],
                    execute: false,
                },
            )
            .await
            .unwrap();
            let keys: Vec<&str> = r.changes.iter().map(|c| c.key.as_str()).collect();
            assert_eq!(keys, ["qbittorrent_password"], "{r:?}");
            assert_eq!(r.changes[0].target, "will be set");
            assert!(!r.in_sync && r.dry_run);
        });
    }

    fn landed(
        before: &[(String, String)],
        client: &ConfiguredDownloadClient,
    ) -> Vec<(String, String)> {
        let mut after = before.to_vec();
        for c in plan_torrent(&ini(before), client).unwrap().1 {
            set(&mut after, &c.key, &c.target);
        }
        after
    }

    fn torrent_base() -> Vec<(String, String)> {
        table(&[("usenet_retention", "6000"), ("torrent_downloader", "0")])
    }

    async fn execute_torrent(
        before: Vec<(String, String)>,
        after: Vec<(String, String)>,
        client: &ConfiguredDownloadClient,
    ) -> (Result<ConfigureReport>, Vec<(String, String)>) {
        let server = server(&[before.clone(), before, after], ok());
        let r = configure(
            "m",
            &mylar(&server),
            ConfigureRequest {
                usenet_retention: None,
                torrent: Some(client),
                toggles: &[],
                execute: true,
            },
        )
        .await;
        let form = if writes(&server) > 0 {
            posted_form(&server)
        } else {
            Vec::new()
        };
        (r, form)
    }

    fn field<'a>(form: &'a [(String, String)], k: &str) -> Option<&'a str> {
        form.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn execute_torrent_without_encrypt_passwords_stores_plaintext() {
        crate::mock::run(async {
            let before = torrent_base();
            let after = landed(&before, &qbit());
            assert_eq!(ini(&after).get("qbittorrent_password"), Some("QBPASS"));
            let (r, form) = execute_torrent(before, after, &qbit()).await;
            let r = r.unwrap();
            assert!(r.write.applied && r.write.verified, "{r:?}");
            assert_eq!(field(&form, "qbittorrent_password"), Some("QBPASS"));
        });
    }

    #[test]
    fn execute_catches_a_torrent_password_that_does_not_land() {
        crate::mock::run(async {
            let before = torrent_base();
            let mut after = landed(&before, &qbit());
            set(&mut after, "qbittorrent_password", "OTHER");
            let err = execute_torrent(before, after, &qbit())
                .await
                .0
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("qbittorrent_password") && err.contains("still drift"),
                "{err}"
            );
            assert!(!err.contains("QBPASS") && !err.contains("OTHER"), "{err}");
        });
    }

    #[test]
    fn execute_catches_a_torrent_downloader_that_does_not_land() {
        crate::mock::run(async {
            let before = torrent_base();
            let mut after = landed(&before, &qbit());
            set(&mut after, "torrent_downloader", "4");
            let err = execute_torrent(before, after, &qbit())
                .await
                .0
                .unwrap_err()
                .to_string();
            assert!(err.contains("[torrent_downloader] still drift"), "{err}");
        });
    }

    #[test]
    fn execute_applies_retention_and_torrent_together() {
        crate::mock::run(async {
            let before = table(&[("torrent_downloader", "4")]);
            let mut after = landed(&before, &qbit());
            set(&mut after, "usenet_retention", "6000");
            let server = server(&[before.clone(), before, after], ok());
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: Some(&qbit()),
                    toggles: &[],
                    execute: true,
                },
            )
            .await
            .unwrap();
            assert!(r.write.applied && r.write.verified, "{r:?}");
            let form = posted_form(&server);
            assert_eq!(field(&form, "usenet_retention"), Some("6000"));
            assert_eq!(field(&form, "torrent_downloader"), Some("5"));
            assert_eq!(writes(&server), 1);
        });
    }

    #[test]
    fn execute_posts_a_clear_as_empty() {
        crate::mock::run(async {
            let mut before = torrent_base();
            set(&mut before, "qbittorrent_folder", "/old");
            let after = landed(&before, &qbit());
            let (r, form) = execute_torrent(before, after, &qbit()).await;
            let r = r.unwrap();
            assert!(r.write.applied && r.write.verified, "{r:?}");
            assert_eq!(field(&form, "qbittorrent_folder"), Some(""));
        });
    }

    #[test]
    fn dry_run_report_withholds_the_password() {
        crate::mock::run(async {
            let server = server(&[torrent_base()], ok());
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: Some(&qbit()),
                    toggles: &[],
                    execute: false,
                },
            )
            .await
            .unwrap();
            assert!(r.changes.iter().any(|c| c.key == "qbittorrent_password"));
            assert!(!format!("{r:?}").contains("QBPASS"));
        });
    }

    #[test]
    fn execute_configures_every_other_torrent_client() {
        crate::mock::run(async {
            use acquisition::ClientProvider::*;
            for (provider, selector, prefix) in [
                (Deluge, "4", "deluge_"),
                (Transmission, "3", "transmission_"),
                (Rtorrent, "2", "rtorrent_"),
                (Utorrent, "1", "utorrent_"),
            ] {
                let client = ConfiguredDownloadClient {
                    provider: Some(provider),
                    name: format!("{provider:?}"),
                    url: Some("http://10.0.0.16:8080".into()),
                    username: Some("admin".into()),
                    password: Some("PASS".into()),
                    ..Default::default()
                };
                let before = torrent_base();
                let after = landed(&before, &client);
                let (r, form) = execute_torrent(before, after, &client).await;
                let r = r.unwrap();
                assert!(r.write.applied && r.write.verified, "{provider:?}: {r:?}");
                assert_eq!(
                    field(&form, "torrent_downloader"),
                    Some(selector),
                    "{provider:?}"
                );
                assert_eq!(field(&form, &format!("{prefix}password")), Some("PASS"));
                assert_eq!(field(&form, &format!("{prefix}username")), Some("admin"));
                assert!(!format!("{r:?}").contains("PASS\""), "{provider:?}: {r:?}");
            }
        });
    }

    #[test]
    fn omitted_username_leaves_stored_credentials_alone() {
        crate::mock::run(async {
            let mut before = torrent_base();
            set(&mut before, "qbittorrent_username", "admin");
            set(&mut before, "qbittorrent_password", "KEEP");
            let client = ConfiguredDownloadClient {
                username: None,
                password: None,
                ..qbit()
            };
            let after = landed(&before, &client);
            let (r, form) = execute_torrent(before, after, &client).await;
            let r = r.unwrap();
            assert!(r.write.applied && r.write.verified, "{r:?}");
            assert!(r
                .changes
                .iter()
                .all(|c| !c.key.ends_with("_username") && !c.key.ends_with("_password")));
            assert_eq!(field(&form, "qbittorrent_username"), None);
            assert_eq!(field(&form, "qbittorrent_password"), None);
        });
    }

    #[test]
    fn retention_only_raises_unless_explicit() {
        let at = |v: &str| ini(&table(&[("usenet_retention", v)]));
        assert!(plan(&at("12000"), None, DEFAULT_USENET_RETENTION)
            .0
            .is_empty());
        assert_eq!(
            plan(&at("3500"), None, DEFAULT_USENET_RETENTION).0[0].target,
            "6000"
        );
        assert_eq!(
            plan(&at("12000"), Some(4000), DEFAULT_USENET_RETENTION).0[0].target,
            "4000"
        );
        assert!(plan(&at("4000"), Some(4000), DEFAULT_USENET_RETENTION)
            .0
            .is_empty());
        let mut rows = table(&[]);
        unset(&mut rows, "usenet_retention");
        assert_eq!(
            plan(&ini(&rows), None, DEFAULT_USENET_RETENTION).0[0].target,
            "6000"
        );
    }

    #[test]
    fn retention_floor_covers_the_oldest_wanted() {
        let now = Timestamp::parse_rfc3339("2026-10-05T12:00:00Z").unwrap();
        let issue = |d: &str| crate::api::WantedIssue {
            comic_name: None,
            issue_number: None,
            release_date: Some(d.into()),
            issue_date: None,
            comic_id: None,
            issue_id: None,
        };
        let w = |dates: &[&str]| Wanted {
            issues: dates.iter().map(|d| issue(d)).collect(),
            annuals: vec![],
        };
        assert_eq!(retention_floor(&w(&[]), now), DEFAULT_USENET_RETENTION);
        assert_eq!(
            retention_floor(&w(&["2020-01-01"]), now),
            DEFAULT_USENET_RETENTION
        );
        assert_eq!(
            retention_floor(&w(&["2020-01-01", "1999-01-01"]), now),
            10141
        );
        let at6000 = ini(&table(&[("usenet_retention", "6000")]));
        let (c, manual) = plan(&at6000, None, 10141);
        assert_eq!(c[0].target, "10141");
        assert!(manual.is_empty());
        let (c, manual) = plan(&at6000, Some(7000), 10141);
        assert_eq!(c[0].target, "7000");
        assert!(manual[0].contains("10141"), "{manual:?}");
    }

    #[test]
    fn configure_turns_on_failed_handling_unless_told_otherwise() {
        crate::mock::run(async {
            let rows = table(&[
                ("usenet_retention", "6000"),
                ("failed_download_handling", "False"),
            ]);
            let server = server(&[rows], ok());
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: None,
                    toggles: &[],
                    execute: false,
                },
            )
            .await
            .unwrap();
            assert_eq!(r.changes.len(), 1);
            assert_eq!(r.changes[0].key, "failed_download_handling");
            assert_eq!(r.changes[0].target, "True");
            assert!(
                r.changes[0].reason.contains("re-grabs"),
                "{:?}",
                r.changes[0]
            );
            assert_eq!(r.manual.len(), 1, "{:?}", r.manual);
            assert!(
                r.manual[0].contains("--failed-download-handling false"),
                "{:?}",
                r.manual
            );
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: None,
                    toggles: &[("failed_download_handling", false)],
                    execute: false,
                },
            )
            .await
            .unwrap();
            assert!(r.in_sync, "{:?}", r.changes);
        });
    }

    #[test]
    fn configure_adds_no_failed_handling_note_when_already_on() {
        crate::mock::run(async {
            let rows = table(&[
                ("usenet_retention", "6000"),
                ("failed_download_handling", "True"),
            ]);
            let server = server(&[rows], ok());
            let r = configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: None,
                    torrent: None,
                    toggles: &[],
                    execute: false,
                },
            )
            .await
            .unwrap();
            assert!(r.manual.is_empty(), "{:?}", r.manual);
            assert!(r.in_sync, "{:?}", r.changes);
        });
    }

    #[test]
    fn zero_retention_is_rejected() {
        crate::mock::run(async {
            let server = server(&[table(&[])], ok());
            assert!(configure(
                "m",
                &mylar(&server),
                ConfigureRequest {
                    usenet_retention: Some(0),
                    torrent: None,
                    toggles: &[],
                    execute: false
                }
            )
            .await
            .is_err());
            assert_eq!(writes(&server), 0);
        });
    }

    #[test]
    fn downloader_switch_needs_sab_fully_set() {
        let base = [("nzb_downloader", "3"), ("usenet_retention", "6000")];
        let with = |extra: &[(&str, &str)]| {
            let mut rows = table(&base);
            for (k, v) in extra {
                set(&mut rows, k, v);
            }
            plan(&ini(&rows), None, DEFAULT_USENET_RETENTION)
        };
        let (changes, manual) = with(&[]);
        assert_eq!(changes[0].key, "nzb_downloader");
        assert!(manual.is_empty());

        let (changes, manual) = with(&[("sab_apikey", "None")]);
        assert!(changes.is_empty());
        assert!(manual[0].contains("sab_apikey"), "{manual:?}");

        let (changes, manual) = with(&[("sab_directory", "None"), ("sab_to_mylar", "False")]);
        assert!(changes.is_empty() && manual.len() == 1);

        let (changes, _) = with(&[("sab_directory", "None"), ("sab_to_mylar", "True")]);
        assert_eq!(changes[0].key, "nzb_downloader");

        let (changes, manual) = with(&[("sab_host", "None")]);
        assert!(changes.is_empty() && manual.is_empty());
    }

    #[test]
    fn form_refuses_version_skew() {
        let c = [change("usenet_retention", "6000")];
        let mut rows = table(&[]);
        unset(&mut rows, "deluge_pause");
        let err = form(&ini(&rows), &c).unwrap_err().to_string();
        assert!(err.contains("deluge_pause"), "{err}");

        let mut rows = table(&[]);
        for k in [
            "keep_html_cache",
            "qbittorrent_ignore_ssl",
            "enable_airdcpp",
            "jd2_enable",
        ] {
            unset(&mut rows, k);
        }
        let err = form(&ini(&rows), &c).unwrap_err().to_string();
        assert!(
            err.contains("[keep_html_cache, qbittorrent_ignore_ssl, enable_airdcpp, jd2_enable]"),
            "{err}"
        );

        let rows = table(&[("host_return", "x"), ("nzbsu_apikey", "x")]);
        let err = form(&ini(&rows), &c).unwrap_err().to_string();
        assert!(err.contains("[nzbsu_apikey]"), "{err}");
        assert!(FORM_CHECKBOXES
            .iter()
            .all(|k| CONFIG_KEYS.binary_search(k).is_ok()));

        let mut rows = table(&[]);
        unset(&mut rows, "minimal_ini");
        assert!(form(&ini(&rows), &c)
            .unwrap_err()
            .to_string()
            .contains("minimal_ini"));
        let rows = table(&[("minimal_ini", "True")]);
        assert!(form(&ini(&rows), &c)
            .unwrap_err()
            .to_string()
            .contains("minimal_ini"));
    }

    #[test]
    fn form_accepts_an_upgraded_instance() {
        let c = [change("usenet_retention", "6000")];
        let mut rows = table(&[]);
        for k in CONFIG_KEYS {
            if !rows.iter().any(|(key, _)| key == k) {
                rows.push((k.to_string(), "None".to_owned()));
            }
        }
        set(&mut rows, "host_return", "None");
        let fields = form(&ini(&rows), &c).unwrap();
        assert!(!fields.iter().any(|(k, _)| k == "host_return"));
        assert!(RETIRED_KEYS
            .iter()
            .all(|k| CONFIG_KEYS.binary_search(k).is_err()));
    }

    #[test]
    fn form_refuses_providers_it_cannot_repost() {
        let c = [change("usenet_retention", "6000")];
        let refuse = |list: &str, v: &str| {
            form(&ini(&table(&[(list, v)])), &c)
                .unwrap_err()
                .to_string()
        };
        assert!(refuse("extra_newznabs", "a, b, c").contains("7-field"));
        let err = refuse("extra_torznabs", "a, b, 0, k, 8000, 1, SECRETID");
        assert!(
            err.contains("non-numeric id") && !err.contains("SECRETID"),
            "{err}"
        );
        let err = refuse(
            "extra_newznabs",
            "a, http://a, 0, k, , 1, 3, b, http://b, 0, k, , 1, 3",
        );
        assert!(err.contains("two provider rows with id 3"), "{err}");
        assert!(refuse("extra_newznabs", ", , 0, k, , 1, 3").contains("no name"));
        assert!(refuse("extra_newznabs", ", http://a, 0, k, , 1, 3").contains("no name"));
        let err = refuse(
            "extra_newznabs",
            "a, http://a, 0, ^~$z$S0VZMXNhbHRzYWx0, , 1, 3",
        );
        assert!(err.contains("encrypted"), "{err}");
    }

    #[test]
    fn diff_redacts_everything_but_checkboxes_and_planned_keys() {
        let planned = [change("usenet_retention", "6000")];
        let before = ini(&table(&[]));
        let after = ini(&table(&[
            ("usenet_retention", "6000"),
            ("enable_rss", "True"),
            ("sab_apikey", "NEWKEY"),
            ("comicvine_api", "CV2"),
            ("gotify_server_url", "https://other"),
            ("extra_newznabs", "x, http://x, 0, K9, , 1, 1"),
            ("sab_host", "http://10.0.0.99:8080"),
        ]));
        let d = diff(&before, &after, &planned).join("\n");
        assert!(d.contains("enable_rss: False -> True"), "{d}");
        assert!(!d.contains("usenet_retention"), "{d}");
        for key in [
            "sab_apikey",
            "comicvine_api",
            "gotify_server_url",
            "extra_newznabs",
            "sab_host",
        ] {
            assert!(d.contains(&format!("{key}: *** -> ***")), "{key}: {d}");
        }
        for leak in [
            "SABKEY",
            "NEWKEY",
            "CVKEY",
            "CV2",
            "gotify.example",
            "other",
            "K9",
            "KEY1",
        ] {
            assert!(!d.contains(leak), "{leak}: {d}");
        }
        assert!(shown("usenet_retention", &planned));
    }

    #[test]
    fn re_encryption_is_not_a_change() {
        let before = ini(&table(&[("sab_apikey", "^~$z$S0VZMXNhbHRzYWx0")]));
        let resalted = ini(&table(&[("sab_apikey", "^~$z$S0VZMXBlcHBlcjEy")]));
        assert!(diff(&before, &resalted, &[]).is_empty());
        let a = ini(&table(&[("sab_apikey", "^~$z$/3NhbHRzYWx0")]));
        let b = ini(&table(&[("sab_apikey", "^~$z$/nNhbHRzYWx0")]));
        assert_eq!(diff(&a, &b, &[]).len(), 1);
        let rekeyed = ini(&table(&[("sab_apikey", "^~$z$S0VZMnNhbHRzYWx0")]));
        assert_eq!(
            diff(&before, &rekeyed, &[]),
            vec!["sab_apikey: *** -> ***".to_owned()]
        );
    }

    #[test]
    fn backlog_dry_run_shows_the_checked_folder() {
        crate::mock::run(async {
            let server = server(&[table(&[])], ok());
            let r = process_backlog(
                "m",
                &mylar(&server),
                "/downloads/complete//./comics/",
                24,
                false,
            )
            .await
            .unwrap();
            assert!(r.dry_run && !r.queued);
            assert_eq!(r.folder, "/downloads/complete/comics");
            assert_eq!(r.allowed_by, "sab_directory /downloads/complete");
            assert_eq!(r.stuck_snatched, 1);
            assert_eq!(writes(&server), 0);
        });
    }

    #[test]
    fn backlog_execute_queues_manual_run() {
        crate::mock::run(async {
            let server = server(&[table(&[])], ok());
            let r = process_backlog("m", &mylar(&server), "/downloads/complete", 24, true)
                .await
                .unwrap();
            assert!(r.queued && !r.dry_run);
            assert_eq!(writes(&server), 1);
        });
    }

    #[test]
    fn backlog_folder_checks() {
        let rows = table(&[("check_folder", "/watch")]);
        let ok = |f: &str| check_folder(&ini(&rows), f);
        assert_eq!(ok("/watch/x").unwrap().1, "check_folder /watch");
        for bad in [
            "downloads",
            "/",
            "//",
            "/downloads/complete/../../comics",
            "/elsewhere",
        ] {
            assert!(ok(bad).is_err(), "{bad}");
        }
        let lib = table(&[
            ("sab_directory", "/data"),
            ("destination_dir", "/data/comics"),
        ]);
        let err = check_folder(&ini(&lib), "/data/comics/new")
            .unwrap_err()
            .to_string();
        assert!(err.contains("destination_dir"), "{err}");
        assert!(check_folder(&ini(&lib), "/data/comics").is_err());
        assert!(check_folder(&ini(&lib), "/data").is_err());
        assert!(check_folder(&ini(&lib), "/data/complete").is_ok());

        let slash = table(&[("sab_directory", "/"), ("check_folder", "None")]);
        assert!(check_folder(&ini(&slash), "/downloads/complete").is_err());

        let mut no_dest = table(&[]);
        unset(&mut no_dest, "destination_dir");
        let err = check_folder(&ini(&no_dest), "/downloads/complete")
            .unwrap_err()
            .to_string();
        assert!(err.contains("destination_dir"), "{err}");
    }

    #[test]
    fn backlog_rejects_before_any_write() {
        crate::mock::run(async {
            let server = server(&[table(&[])], ok());
            assert!(process_backlog("m", &mylar(&server), "/comics", 24, true)
                .await
                .is_err());
            assert_eq!(writes(&server), 0);
        });
    }

    #[test]
    fn toggles_plan_only_what_differs() {
        let rows = [
            ("failed_download_handling", "False"),
            ("failed_auto", "True"),
        ];
        let ini = ConfigIni(
            rows.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
        let c = plan_toggles(
            &ini,
            &[("failed_download_handling", true), ("failed_auto", true)],
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].key, "failed_download_handling");
        assert_eq!(c[0].current.as_deref(), Some("False"));
        assert_eq!(c[0].target, "True");
        assert!(plan_toggles(&ini, &[("failed_auto", true)]).is_empty());
    }
}
