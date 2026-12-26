use std::collections::BTreeMap;
use std::time::Duration;

use plugin_toolkit::prelude::*;
use plugin_toolkit::reqwest::header::HeaderValue;
use plugin_toolkit::reqwest::{Client as HttpClient, RequestBuilder};
use plugin_toolkit::scrub;
use plugin_toolkit::serde_json;

pub(crate) struct Mylar {
    http: HttpClient,
    base: String,
    api_key: String,
    web_auth: Option<(String, String)>,
}

#[derive(Debug, Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
pub(crate) struct MylarSeries {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default, rename = "totalIssues", deserialize_with = "lenient_count")]
    pub(crate) total_issues: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde", untagged)]
pub(crate) enum Scalar {
    Text(String),
    Number(serde_json::Number),
    Other(plugin_toolkit::serde::de::IgnoredAny),
}

fn lenient_count<'de, D: plugin_toolkit::serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<usize>, D::Error> {
    Ok(match Scalar::deserialize(d)? {
        Scalar::Number(n) => n.as_u64().and_then(|n| usize::try_from(n).ok()),
        Scalar::Text(s) => s.trim().parse().ok(),
        Scalar::Other(_) => None,
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
pub(crate) struct WantedIssue {
    #[serde(rename = "ComicName", default)]
    pub(crate) comic_name: Option<String>,
    #[serde(rename = "Issue_Number", default)]
    pub(crate) issue_number: Option<String>,
    #[serde(rename = "ReleaseDate", default)]
    pub(crate) release_date: Option<String>,
    #[serde(rename = "IssueDate", default)]
    pub(crate) issue_date: Option<String>,
    #[serde(rename = "ComicID", default)]
    pub(crate) comic_id: Option<String>,
    #[serde(rename = "IssueID", default)]
    pub(crate) issue_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
pub(crate) struct Wanted {
    #[serde(default)]
    pub(crate) issues: Vec<WantedIssue>,
    #[serde(default)]
    pub(crate) annuals: Vec<WantedIssue>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
pub(crate) struct BlockedProvider {
    pub(crate) provider: String,
    pub(crate) resume: String,
    #[serde(default)]
    pub(crate) reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
pub(crate) struct Snatch {
    #[serde(rename = "IssueID", default)]
    pub(crate) issue_id: Option<String>,
    #[serde(rename = "ComicName", default)]
    pub(crate) comic_name: Option<String>,
    #[serde(rename = "Issue_Number", default)]
    pub(crate) issue_number: Option<String>,
    #[serde(rename = "DateAdded", default)]
    pub(crate) date_added: Option<String>,
    #[serde(rename = "Status", default)]
    pub(crate) status: Option<String>,
    #[serde(rename = "Provider", default)]
    pub(crate) provider: Option<String>,
    #[serde(rename = "Hash", default)]
    pub(crate) hash: Option<String>,
    #[serde(rename = "ComicID", default)]
    pub(crate) comic_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
pub(crate) struct IssueState {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) number: Option<String>,
    #[serde(default)]
    pub(crate) status: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
pub(crate) struct ComicIssues {
    #[serde(default)]
    pub(crate) comic: Vec<MylarSeries>,
    #[serde(default)]
    pub(crate) issues: Vec<IssueState>,
    #[serde(default)]
    pub(crate) annuals: Vec<IssueState>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
pub(crate) struct ArcIssue {
    #[serde(rename = "StoryArc", default)]
    pub(crate) story_arc: Option<String>,
    #[serde(rename = "ComicName", default)]
    pub(crate) comic_name: Option<String>,
    #[serde(rename = "IssueNumber", default)]
    pub(crate) issue_number: Option<String>,
    #[serde(rename = "IssueDate", default)]
    pub(crate) issue_date: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
pub(crate) struct FoundComic {
    #[serde(default)]
    pub(crate) comicid: Option<Scalar>,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) comicyear: Option<Scalar>,
    #[serde(default)]
    pub(crate) publisher: Option<String>,
    #[serde(default)]
    pub(crate) issues: Option<Scalar>,
}

pub(crate) const FIND_COMIC_TIMEOUT: Duration = Duration::from_mins(3);

#[derive(Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
struct Envelope<T> {
    success: Option<bool>,
    data: Option<T>,
    error: Option<ApiError>,
}

#[derive(Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
struct ApiError {
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
struct ConfigTable {
    #[serde(rename = "aaData")]
    rows: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
struct LogTable {
    #[serde(rename = "iTotalDisplayRecords", default)]
    matched: usize,
    #[serde(rename = "aaData")]
    rows: Vec<(String, String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LogPage {
    pub(crate) matched: usize,
    pub(crate) rows: Vec<(String, String, String)>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct ConfigIni(pub BTreeMap<String, String>);

impl ConfigIni {
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.0
            .get(key)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty() && *v != "None")
    }

    pub(crate) fn secrets(&self) -> Vec<&str> {
        self.0
            .keys()
            .filter(|k| {
                let k = k.to_ascii_lowercase();
                [
                    "apikey", "api_key", "password", "passkey", "token", "secret",
                ]
                .iter()
                .any(|m| k.contains(m))
            })
            .filter_map(|k| self.get(k))
            .filter(|v| v.len() >= 4)
            .collect()
    }

    pub(crate) fn has(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    pub(crate) fn flag(&self, key: &str) -> Option<bool> {
        match self.get(key)?.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        }
    }

    pub(crate) fn int(&self, key: &str) -> Option<i64> {
        self.get(key)?.parse().ok()
    }
}

impl Mylar {
    pub(crate) fn new(base_url: &str, api_key: &str, web_auth: Option<(String, String)>) -> Self {
        Self {
            http: HttpClient::new(),
            base: base_url.trim_end_matches('/').to_owned(),
            api_key: api_key.to_owned(),
            web_auth,
        }
    }

    async fn api_raw(&self, cmd: &str, params: &[(&str, &str)]) -> Result<MylarResponseBody> {
        self.api_raw_within(cmd, params, None).await
    }

    async fn api_raw_within(
        &self,
        cmd: &str,
        params: &[(&str, &str)],
        timeout: Option<Duration>,
    ) -> Result<MylarResponseBody> {
        let what = format!("mylar {cmd}");
        let (status, body) = self.api_send(cmd, params, timeout).await?;
        self.success(&what, status, body)
    }

    async fn api_send(
        &self,
        cmd: &str,
        params: &[(&str, &str)],
        timeout: Option<Duration>,
    ) -> Result<(u16, MylarResponseBody)> {
        let mut query = vec![("apikey", self.api_key.as_str()), ("cmd", cmd)];
        query.extend_from_slice(params);
        let url = format!("{}/api?{}", self.base, form_encode(&query));
        let what = format!("mylar {cmd}");
        let mut req = self.http.get(url);
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        self.send(req, &what).await
    }

    async fn send(&self, req: RequestBuilder, what: &str) -> Result<(u16, MylarResponseBody)> {
        let resp = req
            .header("accept", HeaderValue::from_static("application/json"))
            .send()
            .await
            .map_err(|e| self.transport(what, &e.to_string()))?;
        let status = resp.status().as_u16();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| self.transport(what, &e.to_string()))?;
        Ok((status, MylarResponseBody::from_bytes(&bytes)))
    }

    fn success(
        &self,
        what: &str,
        status: u16,
        body: MylarResponseBody,
    ) -> Result<MylarResponseBody> {
        if !(200..300).contains(&status) {
            bail!(
                "{what}: HTTP {status}: {}",
                clip(&self.redact(&body.text()))
            );
        }
        Ok(body)
    }

    fn web(&self, req: RequestBuilder) -> Result<RequestBuilder> {
        let Some((user, pass)) = &self.web_auth else {
            return Ok(req);
        };
        let token = plugin_toolkit::base64::base64_encode(format!("{user}:{pass}").as_bytes());
        let value = format!("Basic {token}")
            .parse::<HeaderValue>()
            .map_err(|_| {
                anyhow!("web_username/web_password hold a character a header cannot carry")
            })?;
        Ok(req.header("authorization", value))
    }

    async fn api<T: for<'de> Deserialize<'de>>(
        &self,
        cmd: &str,
        params: &[(&str, &str)],
    ) -> Result<T> {
        let body = self.api_raw(cmd, params).await?;
        self.decode(cmd, body)
    }

    fn decode<T: for<'de> Deserialize<'de>>(
        &self,
        cmd: &str,
        body: MylarResponseBody,
    ) -> Result<T> {
        let json = match body {
            MylarResponseBody::Json { json } => json,
            MylarResponseBody::Text { text } => {
                bail!("mylar {cmd}: non-JSON reply: {}", clip(&self.redact(&text)))
            }
        };
        if json.get("success").is_some() {
            let env: Envelope<T> =
                serde_json::from_value(json).map_err(|e| anyhow!("decode mylar {cmd}: {e}"))?;
            if env.success != Some(true) {
                let msg = env.error.map(|e| e.message).unwrap_or_default();
                bail!("mylar {cmd} refused: {}", self.redact(&msg));
            }
            return env
                .data
                .ok_or_else(|| anyhow!("mylar {cmd}: success without data"));
        }
        serde_json::from_value(json).map_err(|e| anyhow!("decode mylar {cmd}: {e}"))
    }

    pub(crate) async fn index(&self) -> Result<Vec<MylarSeries>> {
        self.api("getIndex", &[]).await
    }

    pub(crate) async fn wanted(&self) -> Result<Wanted> {
        self.api("getWanted", &[]).await
    }

    pub(crate) async fn history(&self) -> Result<Vec<Snatch>> {
        self.api("getHistory", &[]).await
    }

    pub(crate) async fn comic(&self, comic_id: &str) -> Result<ComicIssues> {
        self.api("getComic", &[("id", comic_id)]).await
    }

    pub(crate) async fn story_arc(&self, story_arc_id: &str) -> Result<Vec<ArcIssue>> {
        self.api("getStoryArc", &[("id", story_arc_id)]).await
    }

    pub(crate) async fn force_process(&self, folder: &str) -> Result<String> {
        let body = self
            .api_raw(
                "forceProcess",
                &[("nzb_name", "Manual Run"), ("nzb_folder", folder)],
            )
            .await?;
        let text = match body {
            MylarResponseBody::Text { text } => text,
            MylarResponseBody::Json { json } => {
                if let Some(msg) = json
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                {
                    bail!("mylar forceProcess refused: {}", self.redact(msg));
                }
                json.as_str()
                    .map_or_else(|| json.to_string(), str::to_owned)
            }
        };
        if !text.starts_with("Successfully submitted") {
            bail!(
                "mylar forceProcess did not queue: {}",
                clip(&self.redact(&text))
            );
        }
        Ok(text)
    }

    pub(crate) async fn find_comic(&self, name: &str) -> Result<Vec<FoundComic>> {
        let (status, body) = self
            .api_send("findComic", &[("name", name)], Some(FIND_COMIC_TIMEOUT))
            .await
            .map_err(|e| {
                anyhow!(
                    "{e:#}; Mylar did not answer findComic (timed out after {}s, or unreachable). \
                     If Mylar is reachable, its search queue may be busy; retry once it drains",
                    FIND_COMIC_TIMEOUT.as_secs()
                )
            })?;
        let body = self.success("mylar findComic", status, body)?;
        self.decode("findComic", body)
    }

    pub(crate) async fn add_comic(&self, comic_id: &str) -> Result<()> {
        match self.api_raw("addComic", &[("id", comic_id)]).await? {
            MylarResponseBody::Json { json } => {
                if let Some(msg) = json
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                {
                    bail!("mylar addComic refused: {}", self.redact(msg));
                }
                if json
                    .get("success")
                    .is_some_and(|v| v.as_bool() == Some(true))
                {
                    return Ok(());
                }
                bail!(
                    "mylar addComic: unexpected reply: {}",
                    clip(&self.redact(&json.to_string()))
                )
            }
            MylarResponseBody::Text { text } => bail!(
                "mylar addComic: unexpected reply: {}",
                clip(&self.redact(&text))
            ),
        }
    }

    pub(crate) async fn refresh_comic(&self, comic_id: &str) -> Result<()> {
        self.api_ack("refreshComic", &[("id", comic_id)]).await
    }

    pub(crate) async fn force_search(&self) -> Result<()> {
        self.api_ack("forceSearch", &[]).await
    }

    async fn api_ack(&self, cmd: &str, params: &[(&str, &str)]) -> Result<()> {
        match self.api_raw(cmd, params).await? {
            MylarResponseBody::Json { json } => {
                if let Some(msg) = json
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                {
                    bail!("mylar {cmd} refused: {}", self.redact(msg));
                }
                if json
                    .get("success")
                    .is_some_and(|v| v.as_bool() == Some(false))
                {
                    bail!(
                        "mylar {cmd} refused: {}",
                        clip(&self.redact(&json.to_string()))
                    );
                }
                Ok(())
            }
            MylarResponseBody::Text { text }
                if text.trim_start().to_ascii_lowercase().starts_with("error") =>
            {
                bail!("mylar {cmd} refused: {}", clip(&self.redact(&text)))
            }
            MylarResponseBody::Text { .. } => Ok(()),
        }
    }

    pub(crate) async fn queue_issue(&self, issue_id: &str) -> Result<()> {
        let body = self.api_raw("queueIssue", &[("id", issue_id)]).await?;
        match body {
            MylarResponseBody::Text { text } if text.trim() == "OK" => Ok(()),
            MylarResponseBody::Json { json } => {
                if let Some(msg) = json
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                {
                    bail!("mylar queueIssue refused: {}", self.redact(msg));
                }
                bail!(
                    "mylar queueIssue: unexpected reply: {}",
                    clip(&self.redact(&json.to_string()))
                )
            }
            MylarResponseBody::Text { text } => bail!(
                "mylar queueIssue: unexpected reply: {}",
                clip(&self.redact(&text))
            ),
        }
    }

    pub(crate) async fn queue_annual(
        &self,
        comic_id: &str,
        issue_id: &str,
        number: &str,
        comic_name: Option<&str>,
    ) -> Result<()> {
        let mut query = vec![
            ("mode", "want_ann"),
            ("ComicID", comic_id),
            ("IssueID", issue_id),
            ("ComicIssue", number),
        ];
        if let Some(n) = comic_name {
            query.push(("ComicName", n));
        }
        self.web_get_empty("/queueit", &query).await
    }

    pub(crate) async fn queue_arc_issue(&self, issue: &ArcQueue<'_>) -> Result<()> {
        self.web_get_empty(
            "/queueit",
            &[
                ("mode", "readlist"),
                ("IssueArcID", issue.issue_arc_id),
                ("SARC", issue.story_arc),
                ("ComicName", issue.comic_name),
                ("ComicIssue", issue.number),
                ("ComicYear", issue.year),
            ],
        )
        .await
    }

    pub(crate) async fn failed_handling(&self, comic_id: &str, issue_id: &str) -> Result<()> {
        self.web_get_empty(
            "/failed_handling",
            &[("ComicID", comic_id), ("IssueID", issue_id)],
        )
        .await
    }

    async fn web_get_empty(&self, route: &str, query: &[(&str, &str)]) -> Result<()> {
        let what = format!("mylar {route}");
        let url = format!("{}{route}?{}", self.base, form_encode(query));
        let (status, body) = self.send(self.web(self.http.get(url))?, &what).await?;
        if status == 401 {
            return Err(basic_auth_required(&what));
        }
        match self.success(&what, status, body)? {
            MylarResponseBody::Text { text } if text.trim().is_empty() => Ok(()),
            MylarResponseBody::Text { .. } => Err(forms_login(&what)),
            MylarResponseBody::Json { json } => bail!(
                "{what}: unexpected reply: {}",
                clip(&self.redact(&json.to_string()))
            ),
        }
    }

    pub(crate) async fn config(&self) -> Result<ConfigIni> {
        let what = "mylar /getConfig";
        let url = format!(
            "{}/getConfig?{}",
            self.base,
            form_encode(&[("iDisplayStart", "0"), ("iDisplayLength", "100000")])
        );
        let (status, body) = self.send(self.web(self.http.get(url))?, what).await?;
        if status == 401 {
            return Err(basic_auth_required(what));
        }
        let body = self.success(what, status, body)?;
        match body {
            MylarResponseBody::Json { json } => {
                let table: ConfigTable = serde_json::from_value(json)
                    .map_err(|e| anyhow!("decode mylar /getConfig: {e}"))?;
                let mut ini = BTreeMap::new();
                for (k, v) in table.rows {
                    let key = k.to_ascii_lowercase();
                    if ini.insert(key.clone(), v).is_some() {
                        bail!(
                            "mylar /getConfig lists '{key}' twice; refusing to guess which applies"
                        );
                    }
                }
                Ok(ConfigIni(ini))
            }
            MylarResponseBody::Text { .. } => Err(forms_login(what)),
        }
    }

    pub(crate) async fn blocked_providers(&self) -> Result<Vec<BlockedProvider>> {
        let what = "mylar /blockProviders";
        let url = format!("{}/blockProviders", self.base);
        let (status, body) = self.send(self.web(self.http.get(url))?, what).await?;
        if status == 401 {
            return Err(basic_auth_required(what));
        }
        if status == 404 {
            return Ok(Vec::new());
        }
        match self.success(what, status, body)? {
            MylarResponseBody::Json { json } => serde_json::from_value(json)
                .map_err(|e| anyhow!("decode mylar /blockProviders: {e}")),
            MylarResponseBody::Text { .. } => Err(forms_login(what)),
        }
    }

    pub(crate) async fn log(&self, search: &str, offset: usize, lines: usize) -> Result<LogPage> {
        let what = "mylar /getLog";
        let offset = offset.to_string();
        let lines = lines.to_string();
        let url = format!(
            "{}/getLog?{}",
            self.base,
            form_encode(&[
                ("iDisplayStart", offset.as_str()),
                ("iDisplayLength", lines.as_str()),
                ("iSortCol_0", "0"),
                ("sSortDir_0", "desc"),
                ("sSearch", search),
            ])
        );
        let (status, body) = self.send(self.web(self.http.get(url))?, what).await?;
        if status == 401 {
            return Err(basic_auth_required(what));
        }
        match self.success(what, status, body)? {
            MylarResponseBody::Json { json } => {
                let table: LogTable = serde_json::from_value(json)
                    .map_err(|e| anyhow!("decode mylar /getLog: {e}"))?;
                Ok(LogPage {
                    matched: table.matched,
                    rows: table
                        .rows
                        .into_iter()
                        .map(|(t, l, m)| (t, l, self.redact_log(&m)))
                        .collect(),
                })
            }
            MylarResponseBody::Text { .. } => Err(forms_login(what)),
        }
    }

    pub(crate) async fn config_update(&self, fields: Vec<(String, String)>) -> Result<()> {
        let what = "mylar /configUpdate";
        let pairs: Vec<(&str, &str)> = fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let req = self
            .http
            .post(format!("{}/configUpdate", self.base))
            .header(
                "content-type",
                HeaderValue::from_static("application/x-www-form-urlencoded"),
            )
            .body(form_encode(&pairs));
        let (status, body) = self.send(self.web(req)?, what).await?;
        match self.success(what, status, body)? {
            MylarResponseBody::Text { text } if text.trim().is_empty() => Ok(()),
            MylarResponseBody::Text { text } => bail!(
                "mylar /configUpdate: unexpected reply: {}",
                clip(&self.redact(&text))
            ),
            MylarResponseBody::Json { json } => bail!(
                "mylar /configUpdate: unexpected reply: {}",
                clip(&self.redact(&json.to_string()))
            ),
        }
    }

    fn transport(&self, what: &str, e: &str) -> plugin_toolkit::anyhow::Error {
        anyhow!("{what}: {}", self.redact(e))
    }

    fn redact_log(&self, msg: &str) -> String {
        LOG_SECRET_MARKERS
            .iter()
            .fold(self.redact(msg), |out, marker| redact_query(&out, marker))
    }

    fn redact(&self, msg: &str) -> String {
        let mut secrets = vec![self.api_key.clone()];
        if let Some((user, pass)) = &self.web_auth {
            secrets.push(format!(
                "{}:{}@",
                plugin_toolkit::url::encode(user),
                plugin_toolkit::url::encode(pass)
            ));
            secrets.push(pass.clone());
        }
        let mut out = msg.to_owned();
        for s in secrets.iter().filter(|s| !s.is_empty()) {
            out = out.replace(s.as_str(), scrub::REDACTED);
            out = out.replace(&plugin_toolkit::url::encode(s), scrub::REDACTED);
        }
        redact_query(&out, "apikey=")
    }
}

#[expect(
    clippy::disallowed_types,
    reason = "Mylar replies with arbitrary JSON; each caller decodes it into a typed shape"
)]
enum MylarResponseBody {
    Json { json: serde_json::Value },
    Text { text: String },
}

impl MylarResponseBody {
    fn from_bytes(b: &[u8]) -> Self {
        match serde_json::from_slice(b) {
            Ok(json) if !b.is_empty() => Self::Json { json },
            _ => Self::Text {
                text: String::from_utf8_lossy(b).into_owned(),
            },
        }
    }

    fn text(&self) -> String {
        match self {
            Self::Json { json } => json.to_string(),
            Self::Text { text } => text.clone(),
        }
    }
}

#[orca_error]
pub(crate) enum WebUiError {
    #[orca(
        display = "{0}: 401 — the web UI uses basic auth; set the endpoint's web_username/web_password"
    )]
    BasicAuthRequired(String),
    #[orca(
        display = "{0} returned HTML (the forms login page): the web UI uses forms login (authentication=2), which needs a cookie session the toolkit HTTP client cannot establish"
    )]
    FormsLogin(String),
}

fn basic_auth_required(what: &str) -> plugin_toolkit::anyhow::Error {
    WebUiError::BasicAuthRequired(what.to_owned()).into()
}

fn forms_login(what: &str) -> plugin_toolkit::anyhow::Error {
    WebUiError::FormsLogin(what.to_owned()).into()
}

fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                plugin_toolkit::url::encode(k),
                plugin_toolkit::url::encode(v)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

const LOG_SECRET_MARKERS: &[&str] = &[
    "apikey': '",
    "api_key': '",
    "apikey\": \"",
    "api_key\": \"",
    "apikey\":\"",
    "api_key\":\"",
    "apikey':'",
    "api_key':'",
    "api_key=",
    "apikey%3D",
    "apikey%3d",
    "api_key%3D",
    "api_key%3d",
    "password': '",
    "password\": \"",
    "password=",
    "token': '",
    "token=",
];

pub(crate) fn redact_query(msg: &str, marker: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(i) = rest.find(marker) {
        let (head, tail) = rest.split_at(i + marker.len());
        out.push_str(head);
        let end = tail
            .find(|c: char| matches!(c, '&' | ')' | '"' | '\'') || c.is_whitespace())
            .unwrap_or(tail.len());
        if end > 0 {
            out.push_str(scrub::REDACTED);
        }
        rest = tail.get(end..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

pub(crate) struct ArcQueue<'a> {
    pub(crate) issue_arc_id: &'a str,
    pub(crate) story_arc: &'a str,
    pub(crate) comic_name: &'a str,
    pub(crate) number: &'a str,
    pub(crate) year: &'a str,
}

pub(crate) fn clip(s: &str) -> String {
    let s = s.trim();
    match s.char_indices().nth(200) {
        Some((i, _)) => format!("{}…", s.get(..i).unwrap_or(s)),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::matchers::{header, method, path, query_param};
    use crate::mock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> Mylar {
        Mylar::new(&format!("{}/", server.uri()), "KEY", None)
    }

    #[test]
    fn index_unwraps_success_envelope() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("apikey", "KEY"))
                .and(query_param("cmd", "getIndex"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "success": true, "data": [{"id": "1"}, {"id": "2"}]
                })))
                .mount(&server);
            assert_eq!(client(&server).index().await.unwrap().len(), 2);
        });
    }

    async fn add_comic_err(body: ResponseTemplate) -> String {
        let server = MockServer::start();
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "addComic"))
            .respond_with(body)
            .mount(&server);
        format!("{:#}", client(&server).add_comic("2").await.unwrap_err())
    }

    #[test]
    fn add_comic_accepts_only_the_success_envelope() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "addComic"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "success": true, "data": "Successfully queued up adding id: 2"
                })))
                .mount(&server);
            client(&server).add_comic("2").await.unwrap();
        });
    }

    #[test]
    fn add_comic_rejects_a_login_page() {
        crate::mock::run(async {
            let err = add_comic_err(
                ResponseTemplate::new(200)
                    .set_body_string("<html><title>Mylar - Login</title></html>"),
            )
            .await;
            assert!(
                err.contains("unexpected reply") && err.contains("Login"),
                "{err}"
            );
        });
    }

    #[test]
    fn add_comic_rejects_invalid_apikey_text_without_the_key() {
        crate::mock::run(async {
            let err = add_comic_err(
                ResponseTemplate::new(200).set_body_string("Invalid apikey KEY (apikey=KEY)"),
            )
            .await;
            assert!(err.contains("Invalid apikey"), "{err}");
            assert!(!err.contains("KEY"), "{err}");
        });
    }

    #[test]
    fn add_comic_rejects_json_without_success() {
        crate::mock::run(async {
            let err = add_comic_err(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": "x"})),
            )
            .await;
            assert!(err.contains("unexpected reply"), "{err}");
        });
    }

    #[test]
    fn wanted_reads_bare_payload() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "getWanted"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "issues": [{"ComicName": "Saga", "Issue_Number": "1",
                                "ReleaseDate": "2012-03-14", "IssueDate": "2012-05-01"}]
                })))
                .mount(&server);
            let w = client(&server).wanted().await.unwrap();
            assert_eq!(w.issues.len(), 1);
            assert_eq!(w.issues[0].release_date.as_deref(), Some("2012-03-14"));
            assert!(w.annuals.is_empty());
        });
    }

    #[test]
    fn refusal_surfaces_mylar_message() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/api"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "success": false, "error": {"code": 460, "message": "Incorrect API key"}
                })))
                .mount(&server);
            let err = client(&server).history().await.unwrap_err().to_string();
            assert!(err.contains("Incorrect API key"), "{err}");
        });
    }

    #[test]
    fn config_reads_settings_table_with_basic_auth() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/getConfig"))
                .and(header("authorization", "Basic YWRtaW46cEBzcw=="))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "iTotalDisplayRecords": 2, "iTotalRecords": 2,
                    "aaData": [["usenet_retention", "3500"], ["SAB_HOST", "None"]]
                })))
                .mount(&server);
            let m = Mylar::new(&server.uri(), "KEY", Some(("admin".into(), "p@ss".into())));
            let ini = m.config().await.unwrap();
            assert_eq!(ini.int("usenet_retention"), Some(3500));
            assert!(ini.has("sab_host"));
            assert_eq!(ini.get("sab_host"), None);
        });
    }

    #[test]
    fn blocked_providers_reads_the_web_blocklist() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/blockProviders"))
                .and(header("authorization", "Basic YWRtaW46cEBzcw=="))
                .respond_with(ResponseTemplate::new(200).set_body_string(
                    r#"[{"provider": "Prowlarr (torznab)", "resume": "2026-12-08 3:04:05 PM", "reason": "API Limit reached"}, {"provider": "DEM", "resume": "2026-12-08 4:00:00 PM", "reason": null}]"#,
                ))
                .mount(&server);
            let m = Mylar::new(&server.uri(), "KEY", Some(("admin".into(), "p@ss".into())));
            let blocks = m.blocked_providers().await.unwrap();
            assert_eq!(blocks.len(), 2);
            assert_eq!(blocks[0].provider, "Prowlarr (torznab)");
            assert_eq!(blocks[0].resume, "2026-12-08 3:04:05 PM");
            assert_eq!(blocks[0].reason.as_deref(), Some("API Limit reached"));
            assert_eq!(blocks[1].reason, None);
        });
    }

    #[test]
    fn blocked_providers_missing_route_is_empty() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/blockProviders"))
                .respond_with(ResponseTemplate::new(404).set_body_string("Not Found"))
                .mount(&server);
            assert!(client(&server)
                .blocked_providers()
                .await
                .unwrap()
                .is_empty());
        });
    }

    #[test]
    fn blocked_providers_keeps_server_errors() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/blockProviders"))
                .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
                .mount(&server);
            let err = client(&server)
                .blocked_providers()
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("HTTP 500"), "{err}");
        });
    }

    #[test]
    fn blocked_providers_names_forms_login() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/blockProviders"))
                .respond_with(ResponseTemplate::new(200).set_body_string("<html>login</html>"))
                .mount(&server);
            let err = client(&server)
                .blocked_providers()
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("forms login"), "{err}");
        });
    }

    #[test]
    fn config_names_forms_login() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/getConfig"))
                .respond_with(ResponseTemplate::new(200).set_body_string("<html>login</html>"))
                .mount(&server);
            let err = client(&server).config().await.unwrap_err().to_string();
            assert!(err.contains("forms login"), "{err}");
        });
    }

    #[test]
    fn config_names_basic_auth_on_401() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/getConfig"))
                .respond_with(ResponseTemplate::new(401))
                .mount(&server);
            let err = client(&server).config().await.unwrap_err().to_string();
            assert!(err.contains("web_username"), "{err}");
        });
    }

    #[test]
    fn force_process_sends_manual_run_and_checks_ack() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "forceProcess"))
                .and(query_param("nzb_name", "Manual Run"))
                .and(query_param("nzb_folder", "/downloads/completed/comics"))
                .respond_with(ResponseTemplate::new(200).set_body_string(
                    "Successfully submitted request for post-processing for Manual Run",
                ))
                .mount(&server);
            let ack = client(&server)
                .force_process("/downloads/completed/comics")
                .await
                .unwrap();
            assert!(ack.starts_with("Successfully submitted"));
        });
    }

    #[test]
    fn transport_errors_hide_the_api_key_and_web_login() {
        crate::mock::run(async {
            let m = Mylar::new(
                "http://127.0.0.1:1",
                "SECRETKEY123",
                Some(("admin".into(), "hunter2!".into())),
            );
            let err = format!("{:#}", m.index().await.unwrap_err());
            assert!(!err.contains("SECRETKEY123"), "{err}");
            let err = format!("{:#}", m.config().await.unwrap_err());
            assert!(!err.contains("hunter2"), "{err}");
            let err = format!("{:#}", m.config_update(vec![]).await.unwrap_err());
            assert!(!err.contains("hunter2"), "{err}");
        });
    }

    async fn find_comic_err(reply: ResponseTemplate) -> String {
        let server = MockServer::start();
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "findComic"))
            .respond_with(reply)
            .mount(&server);
        let m = Mylar::new(&format!("{}/", server.uri()), "SECRETKEY123", None);
        format!("{:#}", m.find_comic("Saga").await.unwrap_err())
    }

    #[test]
    fn find_comic_sends_its_timeout_to_the_host() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/api"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
                .mount(&server);
            let m = client(&server);
            m.find_comic("Saga").await.unwrap();
            m.index().await.unwrap();
            let reqs = server.received_requests();
            let timeout = |cmd: &str| {
                reqs.iter()
                    .find(|r| r.url.query_pairs().any(|(k, v)| k == "cmd" && v == cmd))
                    .unwrap()
                    .timeout_ms
            };
            assert_eq!(
                timeout("findComic"),
                Some(u64::try_from(FIND_COMIC_TIMEOUT.as_millis()).unwrap())
            );
            assert_eq!(FIND_COMIC_TIMEOUT.as_millis(), 180_000);
            assert_eq!(timeout("getIndex"), None);
        });
    }

    #[test]
    fn find_comic_http_status_has_no_busy_hint() {
        crate::mock::run(async {
            let err =
                find_comic_err(ResponseTemplate::new(401).set_body_string("apikey=SECRETKEY123"))
                    .await;
            assert!(err.contains("HTTP 401"), "{err}");
            assert!(!err.contains("search queue"), "{err}");
            assert!(!err.contains("SECRETKEY123"), "{err}");
        });
    }

    #[test]
    fn find_comic_bad_apikey_has_no_busy_hint() {
        crate::mock::run(async {
            let err = find_comic_err(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": false,
                "error": {"code": 460, "message": "Incorrect API key SECRETKEY123"}
            })))
            .await;
            assert!(err.contains("Incorrect API key"), "{err}");
            assert!(!err.contains("search queue"), "{err}");
            assert!(!err.contains("SECRETKEY123"), "{err}");
        });
    }

    #[test]
    fn reply_text_is_redacted() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "getIndex"))
                .respond_with(ResponseTemplate::new(200).set_body_string("bad key KEY"))
                .mount(&server);
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "forceProcess"))
                .respond_with(ResponseTemplate::new(200).set_body_string("?apikey=KEY failed"))
                .mount(&server);
            let m = client(&server);
            let err = m.index().await.unwrap_err().to_string();
            assert!(err.contains("bad key ***") && !err.contains("KEY"), "{err}");
            let err = m.force_process("/d").await.unwrap_err().to_string();
            assert!(!err.contains("KEY"), "{err}");
        });
    }

    #[test]
    fn log_lines_hide_keys_mylar_echoes() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/getLog"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "iTotalDisplayRecords": 1,
                    "aaData": [["t", "INFO", "sendtosab: {'output': 'json', 'apikey': 'SABSECRET', 'password': 'pw1'} url?apikey=KEY&x=1"]]
                })))
                .mount(&server);
            let page = client(&server).log("", 0, 10).await.unwrap();
            let msg = &page.rows[0].2;
            assert!(
                !msg.contains("SABSECRET") && !msg.contains("pw1") && !msg.contains("KEY"),
                "{msg}"
            );
            assert!(msg.contains("'apikey': '***'"), "{msg}");
        });
    }

    #[test]
    fn redact_query_blanks_every_apikey() {
        assert_eq!(
            redact_query("GET /api?apikey=abc&cmd=x (apikey=def)", "apikey="),
            "GET /api?apikey=***&cmd=x (apikey=***)"
        );
    }

    #[test]
    fn config_refuses_a_key_listed_twice() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("GET"))
                .and(path("/getConfig"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "aaData": [["SAB_HOST", "a"], ["sab_host", "b"]]
                })))
                .mount(&server);
            let err = client(&server).config().await.unwrap_err().to_string();
            assert!(err.contains("'sab_host' twice"), "{err}");
        });
    }

    #[test]
    fn config_update_rejects_a_non_empty_reply() {
        crate::mock::run(async {
            let server = MockServer::start();
            Mock::given(method("POST"))
                .and(path("/configUpdate"))
                .respond_with(ResponseTemplate::new(200).set_body_string("<html>login</html>"))
                .mount(&server);
            let err = client(&server)
                .config_update(vec![("a".into(), "b".into())])
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("unexpected reply"), "{err}");
        });
    }

    #[test]
    fn ini_flags_follow_getboolean() {
        let ini = ConfigIni(
            [("a", "True"), ("b", "0"), ("c", "None"), ("d", "maybe")]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
        );
        assert_eq!(ini.flag("a"), Some(true));
        assert_eq!(ini.flag("b"), Some(false));
        assert_eq!(ini.flag("c"), None);
        assert_eq!(ini.flag("d"), None);
        assert_eq!(ini.flag("missing"), None);
    }
}
