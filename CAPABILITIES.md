# mylar3 — ServiceBackend contract

Pure-Rust plugin (**no bash/compose/provision scripts**) driven by the single
generic `service.*` surface. Runtimes: **docker,podman,lxc**.

## Per-plugin code (the only work this repo owns)
- [x] `provider` / `runtimes` / `default_port` / `capabilities` / `data_paths` — declarative descriptor
- [ ] `workload_spec(runtime)` — *what* to run; `deploy_target` renders it to a container / LXC / VM
- [ ] `configure` — apply mylar3 config via its upstream API
- [ ] `status` — health + rich diagnostics returned in the typed `ServiceStatus.info`

> Declarative descriptor is implemented and the plugin **registers + loads live**
> in orca today (`service.list` shows it). `workload_spec`/`configure`/`status`
> are being filled in per plugin.

## Tools (`mylar3.`)
- [x] endpoint registry `mylar3.{list,detail,create,update,delete}` — routes + api_key (secret) + web login (password secret)
- [x] `status` — usenet retention vs oldest Wanted issue, completed-download handling, issues stuck at Snatched, search delay, torrent search without a client; `--deep` also audits every watchlist series (one `getComic` each, reusing the status `getIndex`): issues and annuals `series.want` can queue (annuals counted apart; issues lacking an IssueID and annuals lacking an IssueID or number named as unqueueable) and series that could not be read are findings, numbering gaps and renumbered/sparse series are informational notes (sparse series still count as incomplete in the audit totals)
- [x] `configure` — converge `usenet_retention` to reach the oldest Wanted issue (at least 6000), `failed_download_handling` on, and `nzb_downloader` when SABnzbd is set but unused, through the web settings form, plus `failed_download_handling` / `failed_auto` on request; executes by default, `dryRun` previews
- [x] `snatched.reconcile` — classify each stuck Snatched grab against SABnzbd's history (completed, failed, pending, missing, name mismatch)
- [x] `snatched.resolve` — fail every stuck grab SABnzbd reports failed (`--include-missing` adds grabs absent from SAB's queue and every-category history, older than `--missing-after-days` (default 14) and still Snatched in Mylar; the rest are `review` rows) through `issue.fail`, and list completed ones with their SAB folder for `backlog.process`; executes by default, `dryRun` previews
- [x] `backlog.process` — queue Mylar's post-processor over a folder inside `sab_directory`/`check_folder`, clear of the library; executes by default, `dryRun` previews
- [x] `issue.queue` — mark an issue Wanted, search requested (API `queueIssue`), by IssueID or series + issue number (`getIndex` + `getComic`); `--annual` queues the series' annual via web `/queueit?mode=want_ann`; a story-arc id (`StoryArcID_IssueArcID`) + series + issue number queues via web `/queueit?mode=readlist` after `getStoryArc`, and a bare story-arc id is refused; executes by default, `dryRun` previews
- [x] `issue.fail` — fail an issue's Snatched release (web `/failed_handling`) so Mylar's search skips it; the issue stays Failed, and with `failed_auto` Mylar requests a search skipping that release; re-reads the issue and errors if unchanged; refuses annuals, story-arc ids, `failed_download_handling` off, or no Snatched grab
- [x] `wanted.list` — Wanted issues and annuals with ComicID/IssueID (API `getWanted`), paged
- [x] `series.audit` — per watchlist series (or one `--series`): issue count, counts by status, missing issues (not Downloaded/Archived/Snatched/Ignored), Snatched issues as in-flight and Ignored issues listed apart (not holes), gaps in non-negative whole issue numbers as `from`/`to` ranges (at most 50, with `truncated`; a span over 2x the issue count plus 10 is reported as `renumbered_or_sparse` instead and marks the series incomplete, except a series with fewer than 10 numbers, no known total and a span of at most 100 still lists its gaps, and with a known total up to 3 numbers past that span are reported as `outliers` while gaps in the rest are listed); annuals in a separate `annuals` section with the same count, by-status, missing, in-flight, ignored and `no_id` treatment but no gap logic (their numbering is its own sequence), and a missing annual makes the series incomplete; plus a fleet summary with separate `missing_annuals`/`in_flight_annuals`/`ignored_annuals`/`no_id_annuals` totals (API `getIndex` + `getComic`, no ComicVine); `status --deep` reports the totals
- [x] `series.want` — mark every issue and annual of `--series` or `--all` not Downloaded/Archived (Failed included) Wanted and request a search (issues via API `queueIssue`, annuals via the web `queueit` `want_ann` route, rows marked `annual: true`; annuals without an IssueID or number are error rows), optional `--from`/`--to` issue range that selects regular issues only and leaves every annual out, since annuals number their own sequence, and reports how many wantable annuals it left out as `annuals_excluded` (plain integers or decimals; `½` and `1/2` count as 0.5; wantable issues whose number a range cannot place are listed as `unranged` with number and status, not queued); Snatched and Ignored issues and annuals are skipped unless `--include-snatched`/`--include-ignored`; at most `--limit` issues and annuals combined per run (default 50), `--pace-ms` between searches (default 2000, minimum 500), reports `wantable`/`selected`/`remaining` so reruns finish the rest; per-issue rows; executes by default, `dryRun` previews

## Provided generically by orca (NO code here)
- `deploy` — `service.deploy` → `deploy_target.launch(WorkloadSpec)`
- `backup` / `restore` — pluggable `BackupMethod` (tar; **PBS** for Proxmox guests)
- single `service.*` tool surface, exposed over CLI / REST / MCP
