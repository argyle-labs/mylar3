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
- [x] `status` — usenet retention vs oldest Wanted issue, completed-download handling, issues stuck at Snatched, search delay, torrent search without a client
- [x] `configure` — converge `usenet_retention` to reach the oldest Wanted issue (at least 6000), `failed_download_handling` on, and `nzb_downloader` when SABnzbd is set but unused, through the web settings form, plus `failed_download_handling` / `failed_auto` on request; executes by default, `dryRun` previews
- [x] `snatched.reconcile` — classify each stuck Snatched grab against SABnzbd's history (completed, failed, pending, missing, name mismatch)
- [x] `snatched.resolve` — fail every stuck grab SABnzbd reports failed (`--include-missing` adds grabs absent from SAB's queue and every-category history, older than `--missing-after-days` (default 14) and still Snatched in Mylar; the rest are `review` rows) through `issue.fail`, and list completed ones with their SAB folder for `backlog.process`; executes by default, `dryRun` previews
- [x] `backlog.process` — queue Mylar's post-processor over a folder inside `sab_directory`/`check_folder`, clear of the library; executes by default, `dryRun` previews
- [x] `issue.queue` — mark an issue Wanted, search requested (API `queueIssue`), by IssueID or series + issue number (`getIndex` + `getComic`); `--annual` queues the series' annual via web `/queueit?mode=want_ann`; a story-arc id (`StoryArcID_IssueArcID`) + series + issue number queues via web `/queueit?mode=readlist` after `getStoryArc`, and a bare story-arc id is refused; executes by default, `dryRun` previews
- [x] `issue.fail` — fail an issue's Snatched release (web `/failed_handling`) so Mylar's search skips it; the issue stays Failed, and with `failed_auto` Mylar requests a search skipping that release; re-reads the issue and errors if unchanged; refuses annuals, story-arc ids, `failed_download_handling` off, or no Snatched grab
- [x] `wanted.list` — Wanted issues and annuals with ComicID/IssueID (API `getWanted`), paged
- [x] `series.search` — ComicVine candidates for a series name (API `findComic`): ComicVine id, name, year, publisher, issue count; 180s timeout with an error naming Mylar's busy search queue
- [x] `series.add` — add series to the watchlist by ComicVine id, one or many (API `addComic`), skipping ids already on it (`getIndex`); then, unless `--want false`, marks each added series' issues not Downloaded/Archived (Wanted, Skipped and Failed included) Wanted and requests a search (`getComic` + `queueIssue`); Snatched and Ignored issues are skipped unless `--include-snatched`/`--include-ignored`; at most `--limit` issues per run across all ids (default 50), `--pace-ms` between searches (default 2000, minimum 500), reports `selected`/`remaining` (overall and per series) and failures apart as `series_failed` (series rows with an error) and `issues_failed` (queueIssue refusals); a series whose issue count settles below ComicVine's `totalIssues` (stable across reads for a new series, the single read for a listed one) is complete and reports `expected`/`loaded`/`shortfall` per row and `short` as a count, while one still rising when the poll budget runs out is `pending` with `remaining_partial: true` so re-running with the same ids queues the rest; at most `--max-new` new series per run (default 5) and one overall `--deadline-secs` run deadline (default 1200, clamped to 3000, under orca's 3600s invoke ceiling) checked by every wait; already-listed series are read once with no import wait, a new series added after the search limit is used up skips the import wait, and ids cut off by `max_new`, the search limit or the deadline are reported `pending` (per row and as a count) with a re-run hint instead of failing; a dry run counts listed series via `getComic` and reports new ones as `unknown` until added; per-series and per-issue rows; executes by default, `dryRun` previews

## Provided generically by orca (NO code here)
- `deploy` — `service.deploy` → `deploy_target.launch(WorkloadSpec)`
- `backup` / `restore` — pluggable `BackupMethod` (tar; **PBS** for Proxmox guests)
- single `service.*` tool surface, exposed over CLI / REST / MCP
