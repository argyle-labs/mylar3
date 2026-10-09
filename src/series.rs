//! `mylar3.series.rescan` (sync issue statuses with the files on disk) and
//! `mylar3.series.rename` (rename matched files to Mylar's `file_format`).

use std::collections::BTreeMap;

use plugin_toolkit::prelude::*;
use plugin_toolkit::time::{sleep, Deadline};

use crate::api::{ComicDetail, Mylar};
use crate::issues::{read_retrying, Wait};

/// Statuses Mylar counts toward a series' Have: the issue has a file.
const HAVE: &[&str] = &["Downloaded", "Archived"];

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusCount {
    pub status: String,
    pub count: usize,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesCounts {
    /// Issues Downloaded or Archived.
    pub have: usize,
    pub total: usize,
    pub statuses: Vec<StatusCount>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesRescan {
    pub comic_id: String,
    pub comic_name: Option<String>,
    pub before: SeriesCounts,
    pub after: Option<SeriesCounts>,
    /// Two re-reads after the write matched within the wait.
    pub settled: bool,
    pub errors: Vec<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesRescanReport {
    pub name: String,
    pub series: Vec<SeriesRescan>,
    pub dry_run: bool,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesRename {
    pub comic_id: String,
    pub comic_name: Option<String>,
    /// Issue numbers Mylar holds a file for (Downloaded or Archived). Mylar
    /// renames those whose recorded file is in the series folder.
    pub with_files: Vec<String>,
    pub before: SeriesCounts,
    pub after: Option<SeriesCounts>,
    /// Mylar answered the rename with success.
    pub renamed: bool,
    /// Two re-reads after the rename and rescan matched within the wait.
    pub settled: bool,
    pub errors: Vec<String>,
}

#[orca_struct]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesRenameReport {
    pub name: String,
    pub file_format: Option<String>,
    /// Governs renaming during post-processing; `/manualRename` ignores it.
    pub rename_files: Option<bool>,
    pub series: Vec<SeriesRename>,
    pub dry_run: bool,
}

fn has_file(status: Option<&str>) -> bool {
    status.is_some_and(|s| HAVE.iter().any(|h| h.eq_ignore_ascii_case(s)))
}

fn counts(d: &ComicDetail) -> SeriesCounts {
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    for i in &d.issues {
        *by.entry(i.status.as_deref().unwrap_or("None")).or_default() += 1;
    }
    SeriesCounts {
        have: d
            .issues
            .iter()
            .filter(|i| has_file(i.status.as_deref()))
            .count(),
        total: d.issues.len(),
        statuses: by
            .into_iter()
            .map(|(status, count)| StatusCount {
                status: status.to_string(),
                count,
            })
            .collect(),
    }
}

/// Validated ids, first occurrence kept. Mylar splices them into its SQL
/// unescaped.
fn validate(comic_ids: &[String]) -> Result<Vec<&str>> {
    if comic_ids.is_empty() {
        bail!("comic_ids must list at least one ComicVine volume id");
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut ids = Vec::new();
    for id in comic_ids {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            bail!("comic_ids must be numeric ComicVine volume ids, got '{id}'");
        }
        if seen.insert(id.as_str()) {
            ids.push(id.as_str());
        }
    }
    Ok(ids)
}

/// Read every series before any write, refusing one Mylar does not track or
/// is still importing.
async fn read_all<'a>(m: &Mylar, ids: &[&'a str]) -> Result<Vec<(&'a str, ComicDetail)>> {
    let mut out = Vec::new();
    for id in ids {
        let d = m
            .comic(id)
            .await
            .with_context(|| format!("read ComicVine volume {id} from Mylar"))?;
        match d.comic.first() {
            None => bail!("ComicVine volume {id} is not in Mylar"),
            Some(c) if c.status.as_deref() == Some("Loading") => {
                bail!("ComicVine volume {id} is still importing; re-run once it finishes")
            }
            Some(_) => out.push((*id, d)),
        }
    }
    Ok(out)
}

/// Re-read until two reads `wait.settle` apart match, up to `wait.timeout`;
/// the latest read and whether it settled.
async fn settled(m: &Mylar, comic_id: &str, wait: Wait) -> Result<(ComicDetail, bool)> {
    let deadline = Deadline::after(wait.timeout);
    let mut last = read_retrying(m, comic_id, wait).await?;
    loop {
        if deadline.reached() {
            return Ok((last, false));
        }
        sleep(wait.settle).await;
        let d = read_retrying(m, comic_id, wait).await?;
        let loading = d.comic.first().and_then(|c| c.status.as_deref()) == Some("Loading");
        if d == last && !loading {
            return Ok((d, true));
        }
        last = d;
    }
}

/// After a write: settle and record the counts, or the read error.
async fn reread(
    m: &Mylar,
    comic_id: &str,
    wait: Wait,
    errors: &mut Vec<String>,
) -> (Option<SeriesCounts>, bool) {
    match settled(m, comic_id, wait).await {
        Ok((d, ok)) => (Some(counts(&d)), ok),
        Err(e) => {
            errors.push(format!("re-read after the write failed: {e:#}"));
            (None, false)
        }
    }
}

/// Report each series' status counts; with `execute`, run Mylar's file
/// recheck on each and report the counts once they settle.
pub async fn rescan(
    name: &str,
    m: &Mylar,
    comic_ids: &[String],
    execute: bool,
    wait: Wait,
) -> Result<SeriesRescanReport> {
    let ids = validate(comic_ids)?;
    let mut series = Vec::new();
    for (id, d) in read_all(m, &ids).await? {
        let mut item = SeriesRescan {
            comic_id: id.to_string(),
            comic_name: d.comic.first().and_then(|c| c.name.clone()),
            before: counts(&d),
            after: None,
            settled: false,
            errors: Vec::new(),
        };
        if execute {
            if let Err(e) = m.force_rescan(id).await {
                item.errors.push(format!("{e:#}"));
            }
            (item.after, item.settled) = reread(m, id, wait, &mut item.errors).await;
        }
        series.push(item);
    }
    Ok(SeriesRescanReport {
        name: name.to_string(),
        series,
        dry_run: !execute,
    })
}

/// Report each series' issues with files and the rename settings; with
/// `execute`, rename the files to `file_format`, rescan, and report the
/// counts once they settle.
pub async fn rename(
    name: &str,
    m: &Mylar,
    comic_ids: &[String],
    execute: bool,
    wait: Wait,
) -> Result<SeriesRenameReport> {
    let ids = validate(comic_ids)?;
    let ini = m
        .config()
        .await
        .context("read file_format and rename_files from Mylar")?;
    let file_format = ini.get("file_format").map(str::to_string);
    if execute && file_format.is_none() {
        bail!("Mylar's file_format is blank, so /manualRename would rename nothing");
    }
    let mut series = Vec::new();
    for (id, d) in read_all(m, &ids).await? {
        let mut item = SeriesRename {
            comic_id: id.to_string(),
            comic_name: d.comic.first().and_then(|c| c.name.clone()),
            with_files: d
                .issues
                .iter()
                .filter(|i| has_file(i.status.as_deref()))
                .filter_map(|i| i.number.clone())
                .collect(),
            before: counts(&d),
            after: None,
            renamed: false,
            settled: false,
            errors: Vec::new(),
        };
        if execute {
            match m.manual_rename(id).await {
                Ok(()) => item.renamed = true,
                Err(e) => item.errors.push(format!("{e:#}")),
            }
            // A failed rename may have moved some files before stopping, so
            // rescan either way.
            if let Err(e) = m.force_rescan(id).await {
                item.errors.push(format!("{e:#}"));
            }
            (item.after, item.settled) = reread(m, id, wait, &mut item.errors).await;
        }
        series.push(item);
    }
    Ok(SeriesRenameReport {
        name: name.to_string(),
        file_format,
        rename_files: ini.flag("rename_files"),
        series,
        dry_run: !execute,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_toolkit::serde_json::{json, Value};
    use std::time::Duration;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const FAST: Wait = Wait {
        interval: Duration::from_millis(10),
        settle: Duration::from_millis(10),
        timeout: Duration::from_millis(200),
    };

    fn detail(id: &str, status: &str, issues: &[(&str, &str, &str)]) -> Value {
        let comic = if status.is_empty() {
            json!([])
        } else {
            json!([{"id": id, "name": format!("Series {id}"), "status": status}])
        };
        let issues: Vec<Value> = issues
            .iter()
            .map(|(iid, n, s)| json!({"id": iid, "number": n, "status": s}))
            .collect();
        json!({"success": true, "data": {"comic": comic, "issues": issues, "annuals": []}})
    }

    /// Serve `reads` as successive `getComic` replies for `id`; the last repeats.
    async fn mount_reads(server: &MockServer, id: &str, reads: &[Value]) {
        for (i, body) in reads.iter().enumerate() {
            let mock = Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", "getComic"))
                .and(query_param("id", id))
                .respond_with(ResponseTemplate::new(200).set_body_json(body));
            if i + 1 < reads.len() {
                mock.up_to_n_times(1).mount(server).await;
            } else {
                mock.mount(server).await;
            }
        }
    }

    async fn mount_config(server: &MockServer, file_format: &str) {
        Mock::given(method("GET"))
            .and(path("/getConfig"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "aaData": [["file_format", file_format], ["rename_files", "True"]]
            })))
            .mount(server)
            .await;
    }

    async fn mount_rescan(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/forceRescan"))
            .respond_with(ResponseTemplate::new(200).set_body_string(""))
            .mount(server)
            .await;
    }

    async fn mount_rename(server: &MockServer, reply: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/manualRename"))
            .respond_with(reply)
            .mount(server)
            .await;
    }

    fn mylar(server: &MockServer) -> Mylar {
        Mylar::new(&server.uri(), "KEY", None)
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// Every request was a GET of `getComic` or of the `/getConfig` table.
    async fn assert_reads_only(server: &MockServer) {
        for r in server.received_requests().await.unwrap() {
            let cmds: Vec<String> = r
                .url
                .query_pairs()
                .filter(|(k, _)| k == "cmd")
                .map(|(_, v)| v.into_owned())
                .collect();
            let read = r.method.as_str() == "GET"
                && match r.url.path() {
                    "/getConfig" => true,
                    "/api" => matches!(cmds.as_slice(), [c] if c == "getComic"),
                    _ => false,
                };
            assert!(read, "dry run sent a non-read: {} {}", r.method, r.url);
        }
    }

    /// Web writes in order, as `route:ComicID`.
    async fn writes(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter_map(|r| {
                let key = match r.url.path() {
                    "/forceRescan" => "ComicID",
                    "/manualRename" => "comicid",
                    _ => return None,
                };
                let id = r
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.into_owned())?;
                Some(format!("{}:{id}", r.url.path().trim_start_matches('/')))
            })
            .collect()
    }

    fn statuses(c: &SeriesCounts) -> Vec<(&str, usize)> {
        c.statuses
            .iter()
            .map(|s| (s.status.as_str(), s.count))
            .collect()
    }

    #[tokio::test]
    async fn rescan_dry_run_reports_counts_and_only_reads() {
        let server = MockServer::start().await;
        mount_reads(
            &server,
            "4050",
            &[detail(
                "4050",
                "Active",
                &[
                    ("1", "1", "Downloaded"),
                    ("2", "2", "Archived"),
                    ("3", "3", "Skipped"),
                    ("4", "4", "Skipped"),
                ],
            )],
        )
        .await;
        mount_rescan(&server).await;
        let r = rescan("m", &mylar(&server), &ids(&["4050", "4050"]), false, FAST)
            .await
            .unwrap();
        assert!(r.dry_run);
        assert_eq!(r.series.len(), 1);
        let s = &r.series[0];
        assert_eq!(s.comic_name.as_deref(), Some("Series 4050"));
        assert_eq!((s.before.have, s.before.total), (2, 4));
        assert_eq!(
            statuses(&s.before),
            [("Archived", 1), ("Downloaded", 1), ("Skipped", 2)]
        );
        assert!(s.after.is_none());
        assert_reads_only(&server).await;
    }

    #[tokio::test]
    async fn rescan_execute_reports_before_and_settled_after() {
        let server = MockServer::start().await;
        let before = detail(
            "7",
            "Active",
            &[("1", "1", "Skipped"), ("2", "2", "Skipped")],
        );
        let mid = detail(
            "7",
            "Active",
            &[("1", "1", "Downloaded"), ("2", "2", "Skipped")],
        );
        let after = detail(
            "7",
            "Active",
            &[("1", "1", "Downloaded"), ("2", "2", "Downloaded")],
        );
        mount_reads(&server, "7", &[before, mid, after]).await;
        mount_reads(
            &server,
            "8",
            &[detail("8", "Active", &[("9", "1", "Wanted")])],
        )
        .await;
        mount_rescan(&server).await;
        let r = rescan("m", &mylar(&server), &ids(&["7", "8"]), true, FAST)
            .await
            .unwrap();
        assert!(!r.dry_run);
        let s = &r.series[0];
        assert_eq!(s.before.have, 0);
        let after = s.after.as_ref().unwrap();
        assert_eq!((after.have, after.total), (2, 2));
        assert!(s.settled && s.errors.is_empty());
        assert!(r.series[1].settled);
        assert_eq!(writes(&server).await, ["forceRescan:7", "forceRescan:8"]);
    }

    #[tokio::test]
    async fn rescan_records_a_login_page_and_still_rereads() {
        let server = MockServer::start().await;
        mount_reads(
            &server,
            "7",
            &[detail("7", "Active", &[("1", "1", "Skipped")])],
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/forceRescan"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>login</html>"))
            .mount(&server)
            .await;
        let r = rescan("m", &mylar(&server), &ids(&["7"]), true, FAST)
            .await
            .unwrap();
        let s = &r.series[0];
        assert!(s.errors[0].contains("forms login page"), "{:?}", s.errors);
        assert_eq!(s.after.as_ref().unwrap().have, 0);
    }

    #[tokio::test]
    async fn rescan_refuses_untracked_or_loading_series_before_writing() {
        let server = MockServer::start().await;
        mount_reads(&server, "7", &[detail("7", "Active", &[])]).await;
        mount_reads(&server, "8", &[detail("8", "", &[])]).await;
        mount_reads(&server, "9", &[detail("9", "Loading", &[])]).await;
        mount_rescan(&server).await;
        let m = mylar(&server);
        let err = rescan("m", &m, &ids(&["7", "8"]), true, FAST)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("8 is not in Mylar"), "{err}");
        let err = rescan("m", &m, &ids(&["9"]), true, FAST)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("still importing"), "{err}");
        assert!(writes(&server).await.is_empty());
    }

    #[tokio::test]
    async fn rejects_non_numeric_ids_before_calling_mylar() {
        let server = MockServer::start().await;
        let m = mylar(&server);
        for bad in [
            ids(&[]),
            ids(&["4050\" OR 1=1"]),
            ids(&["1", ""]),
            ids(&["4050-1"]),
        ] {
            assert!(rescan("m", &m, &bad, true, FAST).await.is_err());
            assert!(rename("m", &m, &bad, true, FAST).await.is_err());
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn rename_dry_run_reports_config_and_files_and_only_reads() {
        let server = MockServer::start().await;
        mount_config(&server, "$Series $Issue ($Year)").await;
        mount_reads(
            &server,
            "7",
            &[detail(
                "7",
                "Active",
                &[
                    ("1", "1", "Downloaded"),
                    ("2", "2", "Skipped"),
                    ("3", "3", "Archived"),
                ],
            )],
        )
        .await;
        mount_rename(
            &server,
            ResponseTemplate::new(200).set_body_json(json!({"status": "success"})),
        )
        .await;
        let r = rename("m", &mylar(&server), &ids(&["7"]), false, FAST)
            .await
            .unwrap();
        assert!(r.dry_run);
        assert_eq!(r.file_format.as_deref(), Some("$Series $Issue ($Year)"));
        assert_eq!(r.rename_files, Some(true));
        assert_eq!(r.series[0].with_files, ["1", "3"]);
        assert!(!r.series[0].renamed && r.series[0].after.is_none());
        assert_reads_only(&server).await;
    }

    #[tokio::test]
    async fn rename_execute_renames_then_rescans() {
        let server = MockServer::start().await;
        mount_config(&server, "$Series $Issue").await;
        mount_reads(
            &server,
            "7",
            &[detail("7", "Active", &[("1", "1", "Downloaded")])],
        )
        .await;
        mount_rename(
            &server,
            ResponseTemplate::new(200).set_body_json(json!({"status": "success"})),
        )
        .await;
        mount_rescan(&server).await;
        let r = rename("m", &mylar(&server), &ids(&["7"]), true, FAST)
            .await
            .unwrap();
        let s = &r.series[0];
        assert!(s.renamed && s.settled && s.errors.is_empty(), "{s:?}");
        assert_eq!(s.after.as_ref().unwrap().have, 1);
        assert_eq!(writes(&server).await, ["manualRename:7", "forceRescan:7"]);
    }

    #[tokio::test]
    async fn rename_empty_reply_is_a_failure_and_still_rescans() {
        let server = MockServer::start().await;
        mount_config(&server, "$Series $Issue").await;
        mount_reads(
            &server,
            "7",
            &[detail("7", "Active", &[("1", "1", "Downloaded")])],
        )
        .await;
        mount_rename(&server, ResponseTemplate::new(200).set_body_string("")).await;
        mount_rescan(&server).await;
        let r = rename("m", &mylar(&server), &ids(&["7"]), true, FAST)
            .await
            .unwrap();
        let s = &r.series[0];
        assert!(!s.renamed);
        assert!(s.errors[0].contains("stopped early"), "{:?}", s.errors);
        assert_eq!(writes(&server).await, ["manualRename:7", "forceRescan:7"]);
    }

    #[tokio::test]
    async fn rename_refuses_a_blank_file_format() {
        let server = MockServer::start().await;
        mount_config(&server, "").await;
        mount_reads(
            &server,
            "7",
            &[detail("7", "Active", &[("1", "1", "Downloaded")])],
        )
        .await;
        let err = rename("m", &mylar(&server), &ids(&["7"]), true, FAST)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("file_format is blank"), "{err}");
        assert!(writes(&server).await.is_empty());
    }

    #[tokio::test]
    async fn rename_401_names_the_web_login() {
        let server = MockServer::start().await;
        mount_config(&server, "$Series $Issue").await;
        mount_reads(
            &server,
            "7",
            &[detail("7", "Active", &[("1", "1", "Downloaded")])],
        )
        .await;
        mount_rename(&server, ResponseTemplate::new(401)).await;
        mount_rescan(&server).await;
        let r = rename("m", &mylar(&server), &ids(&["7"]), true, FAST)
            .await
            .unwrap();
        let err = &r.series[0].errors[0];
        assert!(err.contains("401") && err.contains("web_username"), "{err}");
    }
}
