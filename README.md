<h1 align="center">umami-alerts</h1>

A fast, efficient daily analytics report generator for [Umami Analytics](https://umami.is/) v3+. This tool fetches your analytics data and sends simple, detailed email reports including:

> **Note:** This version requires Umami v3 or higher. For Umami v2, use [v0.1.1](https://github.com/Thunderbottom/umami-alerts/releases/tag/v0.1.1).

- Pageviews and visitor statistics
- Engagement metrics (bounce rates, time spent)
- Top referrers and traffic sources
- Geographic distribution of visitors
- Browser and device breakdowns
- Custom event counts

It can also email **alerts** when a custom event happens, when an event
spikes (e.g. more than 10 `client-error` events in 15 minutes), or when
traffic goes above or below a threshold. See [Alerts](#alerts).

## Installation

### Using Cargo

```bash
# Install directly from git
$ cargo install --git https://github.com/Thunderbottom/umami-alerts

# Or clone and build
$ git clone https://github.com/Thunderbottom/umami-alerts
$ cd umami-alerts
$ cargo build --release
```

### Using Nix

```bash
$ nix build github:Thunderbottom/umami-alerts
$ ./results/bin/umami-alerts -c config.toml
```

## Configuration

Create a `config.toml` file:

```toml
[app]
debug = false
dry_run = false
max_concurrent_jobs = 4
report_type = "weekly"

[smtp]
host = "smtp.example.com"
port = 587
username = "your-username"
password = "your-password"
from = "reports@example.com"
skip_tls_verify = false
tls = true

[websites.example]
disabled = true
base_url = "https://analytics.example.com"
id = "e97f683e-12e8-4fb5-970b-f5171804fe21"
name = "Example Website"
username = "your-username"
password = "your-password"
recipients = ["user@example.com"]
timezone = "UTC"

[websites.example-io]
base_url = "https://umami.example.com"
id = "e4de62a3-d40a-40da-b900-3ea016893f38"
name = "example.io"
username = "umami-user"
password = "hunter2"
recipients = [
    "user2@example.com",
    "user3@example.com",
]
timezone = "Asia/Kolkata"

```

You may add multiple such websites under `[websites]` as `[websites.new-example]` with the site's configuration.

Instead of `username` and `password`, a website can use an Umami API key
(`api_key = "umami_..."`, self-hosted Umami v3.5+, created under your
profile's API keys). It works with two-factor sign-in and avoids logging in
on every run. See [`config.sample.toml`](config.sample.toml) for every option.

## Alerts

Add rules to a website and run `umami-alerts --mode alerts` often (every few
minutes). Each run sends at most one email per website, to
`alert_recipients` (or `recipients` when that is not set), listing each rule
that started firing, resolved, or saw new events.

```toml
[websites.example]
# ...
alert_recipients = ["oncall@example.com"]

# Every time a custom event happens (one email per run that saw any).
[[websites.example.alerts]]
name = "Child added"
metric = "event"
event = "child-added"
condition = "new"

# More than 10 client errors within 15 minutes; remind hourly while it lasts.
[[websites.example.alerts]]
name = "Error spike"
metric = "event"
event = "client-error"
condition = "above"
threshold = 10
window_minutes = 15
repeat_minutes = 60

# No visitors for 6 hours.
[[websites.example.alerts]]
name = "No traffic"
metric = "visitors"
condition = "below"
threshold = 1
window_minutes = 360
```

| Setting | Meaning |
| --- | --- |
| `name` | Unique within the website. Shown in the email, and used to remember the rule's state. |
| `metric` | `event` (a custom event, named by `event`), `pageviews`, `visitors` or `visits`. |
| `condition` | `above` / `below`: the count in the last `window_minutes` is greater / less than `threshold`. `new`: the event happened since the previous run (events only). |
| `repeat_minutes` | While still firing, email again this often. `0` (default): once, when it starts. |
| `notify_resolved` | Email when the rule stops firing. Default `true`. |

Between runs, alerts mode remembers which rules are firing, separately for
each alert recipient, in `[app] state_file` (default
`umami-alerts-state.json`, beside the config file). A recipient whose email
fails is retried on the next run with a current email, and the others are not
emailed again. A rule that fails (Umami returns an error for it) does not
stop the other rules. Overlapping runs are prevented by a lock file beside
the state file. Editing what a rule checks (its metric, event, condition,
threshold or window) starts that rule fresh.

`[app] ingest_delay_seconds` (default 30) ends each counting window that far
in the past, so an event Umami is still writing is counted by the next run.

A `new` rule starts counting from its first run: events from before it
existed are not emailed.

## Usage

```bash
# Run with default config path
$ umami-alerts

# Specify config path
$ umami-alerts --config /path/to/config.toml

# Check alert rules instead of sending the report
$ umami-alerts --mode alerts --config /path/to/config.toml
```
### Crontab Configuration

`umami-alerts` is meant to be run as an everyday-cron to send daily reports.

```bash
# Add an entry to crontab to run at 8am daily
0 8 * * * /path/to/umami-alerts --config /path/to/config.toml

# Check alerts every 5 minutes
*/5 * * * * /path/to/umami-alerts --mode alerts --config /path/to/config.toml
```

Both modes exit with a non-zero status when a website, a rule or a recipient
fails (Umami or SMTP unreachable, or an address rejected), so cron's `MAILTO`
or your scheduler can report it.

If the report's custom events request fails, the report is still sent, and its
Custom Events section says "Custom events could not be loaded for this
report".

## Development

### Prerequisites

- Rust 1.89 or higher
- OpenSSL development libraries
- GCC or compatible C compiler
- pkg-config

### Building from Source

```bash
# Using cargo
$ cargo build --release

# Using nix develop
$ nix develop
(nix shell) $ cargo build --release
```

### Running Tests

```bash
cargo test
```

## Contributing

1. Fork the repository
2. Create your feature branch (`git checkout -b feature/amazing-feature`)
3. Commit your changes (`git commit -m 'Add some amazing feature'`)
4. Push to the branch (`git push origin feature/amazing-feature`)
5. Open a Pull Request

## License

MIT License

```
Copyright (c) 2025 Chinmay D. Pai

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
