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
- [x] `status` — usenet retention vs oldest Wanted issue, completed-download handling, issues stuck at Snatched, search delay, torrent search without a client; `--deep` also audits every watchlist series (one `getComic` each, reusing the status `getIndex`): issues and annuals `media.unit.want` can queue (annuals counted apart; issues lacking an IssueID and annuals lacking an IssueID or number named as unqueueable) and series that could not be read are findings, numbering gaps and renumbered/sparse series are informational notes (sparse series still count as incomplete in the audit totals)
- [x] `configure` — converge `usenet_retention` to reach the oldest Wanted issue (at least 6000), `failed_download_handling` on, and `nzb_downloader` when SABnzbd is set but unused, through the web settings form, plus `failed_download_handling` / `failed_auto` on request; executes by default, `dryRun` previews
- [x] `snatched.reconcile` — classify each stuck Snatched grab against SABnzbd's history (completed, failed, pending, missing, name mismatch)
- [x] `backlog.process` — queue Mylar's post-processor over a folder inside `sab_directory`/`check_folder`, clear of the library; executes by default, `dryRun` previews

## Media backend (`comics`, `downloaded_by`)
`Mylar3Media` implements orca's `MediaBackend` against the first enabled endpoint; the generic `media.*` tools drive it. A series is a `comicvine` volume id (or its watchlist title); an issue is a `comicvine_issue` IssueID, plus the volume id for an annual.
- [x] `want` — a listed series wants its unowned issues and annuals (Snatched/Ignored skipped), an unlisted one is added by ComicVine id then wanted, one issue is queued; at most 50 searches per call, 2s apart; `dryRun` previews
- [x] `blocklist` — fail an issue's newest Snatched grab (web `/failed_handling`); `dryRun` previews
- [x] `wanted_list` — Wanted issues and annuals (API `getWanted`)
- [x] `wanted_search` — no identities: API `forceSearch`; otherwise `want` each; `dryRun` previews
- [x] `import_trigger` — fail stuck grabs SABnzbd reports failed, then post-process each completed SAB folder (`forceProcess`); `dryRun` previews
- [x] `units` — owned (Downloaded/Archived) issues and annuals with series + sequence, so the default `series_audit` reports gaps (annuals as `<series> Annual`)
- [x] `list` / `search` — watchlist series (`getIndex`); ComicVine candidates (`findComic`)
- [x] `scan` — refresh one series from ComicVine (API `refreshComic`); `dryRun` previews

## Provided generically by orca (NO code here)
- `deploy` — `service.deploy` → `deploy_target.launch(WorkloadSpec)`
- `backup` / `restore` — pluggable `BackupMethod` (tar; **PBS** for Proxmox guests)
- single `service.*` tool surface, exposed over CLI / REST / MCP
