# AI Journal

## 2026-12-25 19:13 EST: Email alerts from Umami data, and custom events in the report

**Commit.** Built on `6d95686` (upstream "chore: bump to 0.2.0"). Every change below is uncommitted in the working tree.

**Intent.** The user wants email when certain things happen in their self-hosted Umami (3.5.1, on the `analytics` server). Umami has no alerting for self-hosted installs, and no plugin system. Upstream umami-alerts only sends scheduled reports, and they leave out custom events. The goal: fork it and add alert emails that go through the same mailer the report uses, so one tool and one config file handle both the daily report and the alerts. Alerts must not re-send every run, must say when they resolve, and must never be marked as sent when the email failed. Smoke tests (is the site up) were explicitly deferred by the user.

**Decisions made with the user**
- Fork umami-alerts rather than write a new service. The user forked and cloned it themselves (`panda01/umami-alerts`, `upstream` = Thunderbottom).
- Read Umami through its HTTP API, not its Postgres. That needs no server changes and survives Umami upgrades.
- Build and test against Mailpit. Production SMTP will be Gmail with an app password, filled in later by the user.
- No shortcuts. Keep state between runs (dedupe, repeat, resolve), and move the email code into one shared mailer rather than copy it.

**Behaviour**
- `--mode report` (the default, so existing cron lines keep working): the report as before, plus a "Custom Events" section (top 10, or "No custom events in this period").
- `--mode alerts`: checks each enabled website's `[[websites.<key>.alerts]]` rules and sends at most one email per website per run, to `alert_recipients` (falls back to `recipients`).
  - `metric`: `event` (with `event = "<name>"`), `pageviews`, `visitors` or `visits`.
  - `condition = "above"` / `"below"` with `threshold` and `window_minutes`: fires once on crossing. Re-emails every `repeat_minutes` while still firing (default 0, never). Emails on recovery unless `notify_resolved = false`.
  - `condition = "new"` (events only): emails when the event happened since the previous run. It counts from the millisecond after the last checked point, so a gap between runs is covered and nothing is counted twice. The first run only sets the starting point (no email about old events).
  - The subject is `[ALERT]`, `[EVENT]` or `[RESOLVED]` (the most urgent item wins), naming the rule, or "N alerts" when there are several.
- Website sign-in: `api_key = "umami_..."` (Umami 3.5+ self-hosted API keys, which work with 2FA and need no login each run), or `username` + `password`. Exactly one of the two is allowed.
- State: `[app] state_file` (default `umami-alerts-state.json`, relative to the config file's directory).
  - Versioned JSON with sorted keys, written atomically (temp file, fsync, rename).
  - A corrupt file or an unknown version is an error, not a silent reset, because a reset would re-send firing alerts.
  - Each rule's state stores a fingerprint (metric, event, condition, threshold, window). Editing what a rule checks starts it fresh. State for removed or disabled rules and sites is pruned.
  - A website that fails (Umami or SMTP) keeps its previous state, so the next run retries. The process then exits non-zero, which cron `MAILTO` can report.
- Lock: an exclusive OS file lock on `<state_file>.lock` for the whole alerts run. A second overlapping run logs a warning, skips and exits 0. The OS frees the lock if the process dies.
- `[app] ingest_delay_seconds` (default 30, max 3600): alert windows end this far in the past, so an event Umami is still writing is counted by the next run instead of being missed.
- `dry_run` in alerts mode: logs what it would send, sends nothing, saves no state.

**Verified against Umami's v3.5.1 source before relying on it**
- `GET /api/websites/:id/metrics?type=event` returns `[{x: name, y: count}]` and accepts the filter `event=eq.<name>`. The client always sends the `eq.` prefix, because a bare name starting with an operator (such as `c.`) would be parsed as that operator.
- The date range is `startAt`/`endAt` in milliseconds, inclusive at both ends.
- API keys arrive as `Authorization: Bearer umami_...` and are enabled when not in cloud mode.
- The dashboard link `/websites/:id` exists.
- `/api/send` accepts `payload.timestamp` (seconds). The end-to-end test used it to plant "yesterday" data.

**New files**
- `src/mailer.rs`: `Mailer` (`new`, `send_html`), moved out of `ReportGenerator::send_email` and built once per run.
- `src/alerts/mod.rs`, `src/alerts/evaluate.rs`:
  - `Transition`, `Window`, `Evaluation`, `window_for`, `first_check`, `evaluate`.
  - Pure decision logic with no I/O.
- `src/alerts/state.rs`: `RuleState`, `WebsiteState`, `AlertState` (`load`, `save`), `StateLock` (`try_acquire`).
- `src/alerts/runner.rs`:
  - `AlertRunner::run` (count, evaluate, render, send), `ALERT_TEMPLATE`.
  - Email wording: `describe_transition`, `subject`, `local_time` (times shown in the website's timezone).
- `templates/alert.html`: alert email in the same style as the report (status badge, rule, detail, "Open in Umami").
- `AI_JOURNAL.md`: this file.

**Files changed**
- `src/config/models.rs`:
  - `AppConfig`: `state_file`, `ingest_delay_seconds`.
  - `WebsiteConfig`: `username`/`password` are now optional; new `api_key`, `alert_recipients`, `alerts`; new `auth()` and `alert_recipients()`.
  - Alert rule types: `AlertRule` (`deny_unknown_fields`, so a typo such as `treshold` is an error), with `check`, `fingerprint`, `describe`, `counted`.
  - Supporting types: `WebsiteAuth`, `AlertMetric`, `AlertCondition`, `Comparison`, `AlertCheck`, `duration_phrase`.
  - Unit tests.
- `src/config/validation.rs`: validates auth, alert recipients, every rule (settings that don't apply to a condition are refused, not ignored), unique rule names and the `ingest_delay_seconds` bound. Tests updated and added, including one that parses `config.sample.toml`.
- `src/api/client.rs`: added `get_event_count`, with 3 mockito tests.
- `src/main.rs`:
  - `--mode report|alerts`; `connect` (API key or login).
  - Alerts plumbing: `resolve_state_path`, `ingest_delay`, `run_alerts`.
  - The report uses the shared `Mailer`.
- `src/report/generator.rs`: takes `&Mailer`, fetches `event` metrics; `send_email` removed.
- `src/report/models.rs`: `ReportData.events`.
- `templates/email.html`: Custom Events section.
- `config.sample.toml`: new `[app]` settings, `api_key`, `alert_recipients`, four example rules with an explanation of each setting.
- `README.md`: Alerts section with a settings table, API keys, alerts cron line, exit status, Rust 1.89 prerequisite.
- `Cargo.toml` `rust-version` 1.85 → 1.89, and `.github/workflows/run-tests.yml` MSRV job toolchain 1.85.0 → 1.89.0. This is because `std::fs::File::try_lock` is stable from 1.89; the alternative was adding a locking crate.

**Checks run**
- `cargo test`: 51 passed (12 before). New tests cover:
  - every alert transition
  - state round-trip, corrupt file, unknown version, lock exclusivity
  - config validation, auth combinations, sample config parsing, unknown-setting rejection
  - the event-count query and its filtering
  - subjects, timezone formatting, wording and plurals, state path resolution
- `cargo fmt -- --check`: clean.
- `RUSTFLAGS=-Dwarnings cargo clippy --all-targets` (as CI runs it): clean.
- Embark lint set (the one CI downloads), compared with an untouched upstream checkout: no warnings in new or changed code. The remaining warnings are on upstream lines left alone (`config/models.rs` `ReportType` Display, `main.rs` report loop, `config/mod.rs`, `report/helpers.rs`, `report/generator.rs`).
- `cargo build --release`: builds.
- End to end, against a throwaway Umami 3.5.1 and Postgres 15 in Docker plus Mailpit. Events were sent with a browser user agent through `/api/send`, with an API key and a test website, all in the session scratchpad. Results:
  1. Empty site: "No traffic" fired. "Child added" set its starting point without emailing. "Error spike" stayed quiet. The state file was written.
  2. After 2 `child-added`, 3 `client-error` and 1 pageview: one email, "[ALERT] E2E Site: 3 alerts" (new events, firing, resolved), sent to `alert_recipients` only.
  3. Run again with nothing new: no email (no repeat while firing).
  4. SMTP pointed at a closed port: exit 1 and a clear error. The next normal run reported the 1 new event counted from the pre-failure checkpoint, so the failed run advanced nothing.
  5. Dry run: logged "Dry run, not sending", sent nothing, the state file was byte-identical.
  6. Lock held by another process: the run logged "Another alerts run holds the lock", skipped and exited 0. The state was untouched. The next real run delivered the waiting event.
  7. Rule's window edited (1 → 2 minutes): its fingerprint changed, it started fresh and fired as a new alert.
  8. Password login (instead of the API key): worked.
  9. Rule removed from the config: its state was pruned.
  10. Report mode with planted Dec 24 data: "Daily Analytics Report - E2E Site - December 24, 2026" went to `recipients`. Custom Events listed client-error 7, child-added 3, co-parent-invited 1.
  11. Both emails were screenshotted in a browser and render correctly.
- Cleanup: the Docker stack was removed with its volume, Mailpit stopped, the browser closed, and the 4 screenshots and snapshots this session saved in `~/Projects/.playwright-mcp` deleted (older files there were left alone).

**Notes and open items**
- Not deployed. To go live:
  - a Gmail app password in `[smtp]` (`smtp.gmail.com`, 587, `tls = true`)
  - an Umami API key, the real website IDs and the rules wanted
  - a Linux x86_64 build for the `analytics` server, which has no Rust
  - the two cron lines
- If Umami itself is unreachable, alerts mode exits non-zero but sends no email of its own. That is the deferred smoke-test or uptime work.
- Emails are HTML only, as upstream's are (no plain-text part).
- Pre-existing upstream behaviour, unchanged: report mode logs "Successfully sent report" even in dry run.
- CI observation (not changed): the workflow sets `RUSTFLAGS=-Dwarnings` as an environment variable. That likely overrides the Embark `rustflags` it writes to `.cargo/config.toml`, so the Embark lints may not actually apply in CI.
- An untracked `.claude/settings.json` (enables the `panda01-agents` plugin) appeared after the clone; this session did not create it.
- Seen on the `analytics` server (read only, nothing changed): Umami's Postgres still uses the default `umami`/`umami` password from the upstream compose file. It is not exposed outside Docker, but it should be changed.
