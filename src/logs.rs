use plugin_toolkit::prelude::*;
use plugin_toolkit::{scrub, serde_json};

use crate::api::{LogPage, Mylar};

pub(crate) const DEFAULT_LINES: usize = 200;
pub(crate) const MAX_LINES: usize = 2500;
pub(crate) const MAX_BYTES: usize = 7 * 1024 * 1024;

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogsReport {
    pub(crate) name: String,
    pub(crate) grep: Option<String>,
    #[orca(description = "Newest lines skipped before this page.")]
    pub(crate) offset: usize,
    #[orca(description = "Lines in Mylar's in-memory log matching `grep`.")]
    pub(crate) matched: usize,
    pub(crate) returned: usize,
    #[orca(description = "Lines were dropped to hold `lines` or the response size cap.")]
    pub(crate) truncated: bool,
    #[orca(description = "`<time> <level> <message>`, oldest first.")]
    pub(crate) lines: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LogQuery<'a> {
    pub(crate) name: &'a str,
    pub(crate) grep: Option<&'a str>,
    pub(crate) offset: usize,
    pub(crate) lines: usize,
}

pub(crate) async fn logs(m: &Mylar, query: LogQuery<'_>) -> Result<LogsReport> {
    let query = LogQuery {
        lines: query.lines.clamp(1, MAX_LINES),
        ..query
    };
    let ini = m
        .config()
        .await
        .context("read Mylar's settings to scrub the secrets it logs")?;
    let page = m
        .log(query.grep.unwrap_or_default(), query.offset, query.lines)
        .await?;
    Ok(build(query, page, &ini.secrets()))
}

fn scrub_secrets(msg: &str, secrets: &[&str]) -> String {
    secrets.iter().fold(msg.to_owned(), |out, s| {
        out.replace(s, scrub::REDACTED)
            .replace(&plugin_toolkit::url::encode(s), scrub::REDACTED)
    })
}

pub(crate) fn build(query: LogQuery<'_>, page: LogPage, secrets: &[&str]) -> LogsReport {
    let LogQuery {
        name,
        grep,
        offset,
        lines,
    } = query;
    let mut out = Vec::new();
    let mut bytes = 0;
    for (time, level, msg) in page.rows.into_iter().take(lines) {
        let line = scrub_secrets(&format!("{time} {level} {msg}"), secrets);
        bytes += serde_json::to_string(&line).map_or(line.len() * 6, |j| j.len()) + 1;
        if bytes > MAX_BYTES {
            break;
        }
        out.push(line);
    }
    out.reverse();
    LogsReport {
        name: name.to_owned(),
        grep: grep.map(str::to_owned),
        offset,
        matched: page.matched,
        returned: out.len(),
        truncated: offset + out.len() < page.matched,
        lines: out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::matchers::{method, path, query_param};
    use crate::mock::{Mock, MockServer, ResponseTemplate};
    use plugin_toolkit::serde_json;

    fn row(i: usize, msg: &str) -> (String, String, String) {
        (
            format!("2026-10-19 00:00:{i:02}"),
            "INFO".into(),
            msg.into(),
        )
    }

    fn config(server: &MockServer, rows: &(impl Serialize + Sync)) {
        Mock::given(method("GET"))
            .and(path("/getConfig"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "aaData": rows })),
            )
            .mount(server);
    }

    #[test]
    fn config_secrets_are_scrubbed_in_any_form() {
        crate::mock::run(async {
            let server = MockServer::start();
            config(
                &server,
                &serde_json::json!([["sab_apikey", "SAB/KEY+1"], ["sab_host", "h"]]),
            );
            Mock::given(method("GET"))
                .and(path("/getLog"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "iTotalDisplayRecords": 4,
                    "aaData": [
                        ["t", "INFO", "raw SAB/KEY+1 here"],
                        ["t", "INFO", "url http://sab/api?mode=queue&apikey=OTHER&x=1"],
                        ["t", "INFO", "encoded q=SAB%2FKEY%2B1"],
                        ["t", "INFO", "nested next=%2Fapi%3Fapikey%3DNESTED"]
                    ]
                })))
                .mount(&server);
            let m = Mylar::new(&server.uri(), "KEY", None);
            let r = logs(
                &m,
                LogQuery {
                    name: "m",
                    grep: None,
                    offset: 0,
                    lines: 10,
                },
            )
            .await
            .unwrap();
            let all = r.lines.join("\n");
            for leak in ["SAB/KEY+1", "SAB%2FKEY%2B1", "OTHER", "NESTED"] {
                assert!(!all.contains(leak), "{leak}: {all}");
            }
        });
    }

    #[test]
    fn offset_pages_back() {
        crate::mock::run(async {
            let server = MockServer::start();
            config(&server, &serde_json::json!([]));
            Mock::given(method("GET"))
                .and(path("/getLog"))
                .and(query_param("iDisplayStart", "2"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "iTotalDisplayRecords": 3, "aaData": [["t0", "INFO", "oldest"]]
                })))
                .mount(&server);
            let m = Mylar::new(&server.uri(), "KEY", None);
            let r = logs(
                &m,
                LogQuery {
                    name: "m",
                    grep: None,
                    offset: 2,
                    lines: 2,
                },
            )
            .await
            .unwrap();
            assert_eq!((r.offset, r.returned, r.truncated), (2, 1, false));
        });
    }

    #[test]
    fn tail_is_oldest_first_and_filtered_server_side() {
        crate::mock::run(async {
            let server = MockServer::start();
            config(&server, &serde_json::json!([]));
            Mock::given(method("GET"))
                .and(path("/getLog"))
                .and(query_param("sSearch", "sab"))
                .and(query_param("iDisplayLength", "2"))
                .and(query_param("sSortDir_0", "desc"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "iTotalDisplayRecords": 5, "iTotalRecords": 90,
                    "aaData": [["t2", "WARNING", "sab newest"], ["t1", "INFO", "sab older"]]
                })))
                .mount(&server);
            let m = Mylar::new(&server.uri(), "KEY", None);
            let r = logs(
                &m,
                LogQuery {
                    name: "m",
                    grep: Some("sab"),
                    offset: 0,
                    lines: 2,
                },
            )
            .await
            .unwrap();
            assert_eq!(r.lines, ["t1 INFO sab older", "t2 WARNING sab newest"]);
            assert_eq!((r.matched, r.returned, r.truncated), (5, 2, true));
        });
    }

    #[test]
    fn line_cap_is_clamped() {
        crate::mock::run(async {
            let server = MockServer::start();
            config(&server, &serde_json::json!([]));
            Mock::given(method("GET"))
                .and(path("/getLog"))
                .and(query_param("iDisplayLength", &MAX_LINES.to_string()))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "iTotalDisplayRecords": 0, "aaData": []
                })))
                .mount(&server);
            let m = Mylar::new(&server.uri(), "KEY", None);
            let r = logs(
                &m,
                LogQuery {
                    name: "m",
                    grep: None,
                    offset: 0,
                    lines: 1_000_000,
                },
            )
            .await
            .unwrap();
            assert_eq!(r.returned, 0);
            assert!(!r.truncated);
        });
    }

    const QUERY: LogQuery<'static> = LogQuery {
        name: "m",
        grep: None,
        offset: 0,
        lines: MAX_LINES,
    };

    #[test]
    fn response_stays_under_eight_mib() {
        let big = "x".repeat(1024 * 1024);
        let rows: Vec<_> = (0..20).map(|i| row(i, &big)).collect();
        let r = build(QUERY, LogPage { matched: 20, rows }, &[]);
        let size = serde_json::to_vec(&r).unwrap().len();
        assert!(size < 8 * 1024 * 1024, "{size}");
        assert!(r.truncated && r.returned == 6);
        assert!(r.lines.last().unwrap().starts_with("2026-10-19 00:00:00"));
    }

    #[test]
    fn json_escaping_counts_toward_the_cap() {
        let quotes = "\"".repeat(1024 * 1024);
        let rows: Vec<_> = (0..8).map(|i| row(i, &quotes)).collect();
        let r = build(QUERY, LogPage { matched: 8, rows }, &[]);
        let size = serde_json::to_vec(&r).unwrap().len();
        assert!(size < 8 * 1024 * 1024, "{size}");
        assert!(r.truncated);
    }
}
