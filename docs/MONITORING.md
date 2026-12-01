# Monitoring administration

This document describes Alpha.3 and later, not the older Alpha.2 image.
Complete [administrator setup](AUTH.md) before using `/admin`. The administration
area reuses the existing Emerald components and visual tokens.

## Nodes and access

The node editor controls name, country, group, ordering, tags, public remark,
hidden status, price/currency, billing cycle, expiry and automatic-renewal metadata.
These values are stored separately from Agent facts, so a later snapshot cannot
overwrite administrator edits. A blank country resumes the Agent's discovered
country. Hidden nodes remain in administration but are excluded from all monitoring
lists, totals, histories and probe reads, including authenticated dashboard views.
Revoked nodes stop authenticating; deleting a node removes its stored monitoring
data. Both actions require confirmation in the UI.

Enrollment tokens are single-use, valid for 60–86400 seconds, and shown once.
Existing Agents retain a distinct long-lived credential. Rotation immediately
invalidates the old credential and displays the replacement once: securely update
the Agent credential file and restart that Agent yourself. Senlun does not silently
deliver the replacement over the invalidated connection.

## Traffic and assets

Traffic is computed from positive differences between cumulative Agent counters.
The first observed sample establishes a baseline; pre-enrollment traffic cannot be
recovered. When counters decrease after a reboot/interface reset, the current value
starts the next delta. Monthly UTC boundaries use a chosen day from 1 through 28.
Intervals crossing a boundary are assigned to the new period. Missing reports and
interface-selection changes limit accounting accuracy: this is monitoring, not an
authoritative billing meter.

The current dashboard totals show the current billing period. Historical network
totals remain raw Agent counters. Resetting traffic clears only current-period
usage and keeps the raw baseline, so the next sample does not re-add old traffic.
Limits can count upload, download, sum, minimum or maximum. A zero limit is unlimited.
Asset billing-cycle and auto-renewal fields are descriptive; Senlun does not perform
payments, renew servers, or modify provider subscriptions.

## Probes

Administrators configure only ICMP, TCP and HTTP probes. An empty node selection
means all active nodes, including future enrollments. Each Agent runs at most 16
tasks with at most four concurrent probes. Intervals are 5–3600 seconds; timeouts
are 1–30 seconds and cannot exceed the interval. Configuration refreshes every
30 seconds and is authenticated with the Agent credential.
Deleting the last explicitly assigned node disables its remaining probe/rule
definition; it never silently widens that definition to all nodes. Deleting a
notification channel removes it from rules without granting any new destination.

Targets are explicit destinations selected by the administrator. Probes never
carry Senlun credentials, execute shell text, follow HTTP redirects, or use system
HTTP proxy environment settings. Private/local destinations are allowed because
monitoring internal services is a legitimate administrator action. ICMP requires
a supported system ping executable and OS permission for the service account.
Do not grant unrestricted root privileges to enable it. Unavailable probes report
failure categories, not a fabricated zero latency.

HTTP success requires a 2xx response whose complete body is received within the
timeout and 64 KiB bound; redirects, error statuses and larger responses fail.
HTTP latency includes DNS, connection, TLS and body transfer. TCP follows Komari's
measurement rule: resolve the hostname first, connect only to the first address,
and report the TCP connect duration in whole milliseconds, excluding DNS time.
Each TCP attempt uses at most three seconds (or the configured timeout, if lower).
If the first connection takes over 1000 ms, retry up to three times. A retry
over 1000 ms does not become a successful latency; a retry that drops by over
800 ms is treated as a suspected retransmission failure. If no acceptable
retry succeeds, the sample is a failure rather than a high-latency success.
These TCP failures contribute to failure rate, not to average latency. Historical
samples retain the measurement rule used when they were collected, so a window
can contain both rules until its older samples age out. ICMP reports the system
ping RTT as whole milliseconds, matching Komari's per-sample truncation. A
`time<1 ms` result is recorded as 0 ms; other imprecise upper bounds are
rejected rather than guessed.
The detail page shows a time-bucketed chart spanning the requested window, with
at most 1000 points per task and 12000 points per response. The latest 100 raw
results remain available as a separate table. A selected probe task is filtered
before aggregation; its summary uses all samples
in the requested window. Empty chart buckets preserve long reporting gaps as
breaks, while short gaps use bounded Emerald-style interpolation. Server receipt
time controls ordering and retention;
Agent collection time
is diagnostic. Probe storage has a hard 100000-row per-node cap in addition to
retention. Missing samples are not counted as received failures: node-offline
alerts cover an absent Agent separately.

## Node-to-node latency

Agents rotate through visible, online peers using only the public IPv4/IPv6
addresses registered in the node editor. The default is a TCP connection to
port 443. Automatic mode tries registered IPv4 first and falls back to
registered IPv6 if IPv4 fails. Set a target to ICMP, choose an explicit
address family, or disable incoming measurements in the editor. ICMP requires
the Agent account to be allowed to use the system ping command. No additional
listening service is needed.

Each direction is an independent measurement. The Service assigns each source
up to 99 configured peers. Above that limit, assignments start after the
source's node ID and wrap around the list. Offline peers keep their assignment
and are skipped until they reconnect. Agents prefetch pages of up to 32 targets
and share four concurrent probe slots, with three seconds allowed per address.
They can fetch and measure the next page while reports are in flight. Set the
node-to-node interval in **Site settings**. It defaults to 60 seconds and accepts
5–300 seconds. Agents pick up the setting with the next round's plan. The
interval is measured between round starts. A round that takes longer must
finish before the next one starts. Carrier probes use their own schedule.

The Service keeps the latest result per assigned peer in a temporary SQLite
cache. Results count as fresh for five minutes and the cache repopulates after
Service restart. Dashboard reads expose names, protocol, measured address
family and results. Agents get target addresses for their assigned peers.

A node card shows its lowest current successful result. Node details list peer
results in latency order and mark offline, unconfigured, pending, failed and
expired results. Agent-to-Service configuration and reporting for existing
carrier probes keep their existing format.

## Alerts and notifications

Administrators can enable **Extend expiry after a new report** per node. This
setting is independent of the automatic-renewal asset label. The Service
advances the expiry by one cycle only when an active node is still online and
the Service received a snapshot strictly after its effective expiry. If one
cycle would leave the date at or before the current time, the expiry stays due
for manual correction.

Calendar calculations use the fixed UTC offset captured when the
administrator enables extension or edits the recorded date. An API request
without a recorded offset defaults to UTC. The periods follow the
[Komari cycle ranges](https://github.com/komari-monitor/komari/blob/1.6.2/utils/renewal/renewal.go#L49-L66).
The existing cycle values 27–32, 87–95,
175–185, 360–370, 720–750, 1080–1150, and 1800–1850 days map to 1, 3, 6,
12, 24, 36, and 60 calendar months, respectively. Other positive values use
fixed days. Short months use their last day and the next cycle retains the
original billing day. The estimate is shown separately from the recorded
date, is used by expiry alerts, and records the previous and new dates in
the audit log. Editing the recorded date or turning off automatic extension
clears the estimate and restores the manually recorded expiry.

Rules monitor offline state, CPU/memory/disk utilization, traffic-limit percentage
or days until expiry. Traffic uses the node's selected local/provider source,
shared with its card/list display; unknown provider usage never falls back to
local or proves recovery. Source/resource changes end the old evaluation without
recovery notifications (see [external traffic](external-traffic.md)). A rule has a duration and a notification cooldown. Missing
or stale utilization cannot prove recovery; pending duration is reset until fresh
data arrives. Empty channel selection keeps the incident inside Senlun.
The offline timeout is the larger of `SENLUN_OFFLINE_AFTER_SECONDS` and three
centrally configured report intervals, so a 300-second interval does not falsely
toggle offline every 90 seconds. Dashboard status and alert evaluation use the
same effective timeout.

Notification channels are generic HTTPS JSON webhooks, disabled by default.
Only an administrator's explicit enabled channel receives node name/ID, rule
name/ID, incident ID, status, time and a short reason. IP addresses, credentials,
actual measured values and raw snapshots are not sent. URL tokens are sensitive:
only the administrator can view them; do not place them in public node remarks.
This is not a native Telegram/SMTP integration; use a webhook receiver that
understands this payload if forwarding to another service.

The engine evaluates every five seconds. It stores pending/firing/resolved state,
with at most 128000 node/rule pairs (1000 nodes × 128 rules). The UI shows the latest
1000 states, not an unlimited event journal. The durable delivery queue holds at
most 256 items; up to four send concurrently, each with a five-second timeout,
no redirects or proxy inheritance, and no more than five attempts. Queue pressure
keeps incident state and retries enqueueing later. Recovery supersedes an unsent
alert for the same incident/channel. Delivery failures appear in administration
and the audit log without exposing URLs or payload secrets.

## Additional host metrics

Linux extended collection counts processes and TCP/UDP sockets in the Agent's
current process/network namespace using bounded streaming reads. TCP includes
listening and non-established sockets; UDP includes unconnected sockets. Running
the Agent in a container does not turn container metrics into host metrics.
Extended metrics are collected once per host-reporting tick on a blocking worker,
not by a separate timer or from a cached sample. The default interval remains
three seconds. Host collection and probe scheduling do not wait for a slow
Service response. At most one host snapshot request is in flight, with one
latest pending snapshot; at most one probe-result batch is in flight, with
four pending results per configured task. Replaced pending samples and failed
deliveries are logged; there is no unbounded offline retry queue. Network stalls
can therefore leave reporting gaps even while local collection continues.
Probe intervals, latency calculations, timeouts, retry rules and concurrency
limits are unchanged.

AMD GPU metrics use readable sysfs fields; NVIDIA uses a fixed `nvidia-smi` command
with bounded output/time. Hardware, drivers, permissions and hardened systemd
device isolation may make GPU data unavailable. Missing capabilities produce
null/N/A. GPU capabilities are checked once at startup; absent AMD devices or an
absent NVIDIA driver/device or executable skip that collector for this run.
Restart the Agent after adding GPU hardware, drivers or tools to detect them.
On Linux, the Agent reads the bounded `/etc/os-release` `PRETTY_NAME`
for the exact distribution version and uses a fixed, two-second
`systemd-detect-virt` invocation when installed; bounded local metadata remains
the fallback. Virtualization auto-detection is best-effort, and explicit
configuration wins. No shell or PATH lookup is used.

Set `SENLUN_EXTENDED_METRICS=disabled`, `SENLUN_GPU_METRICS=disabled`, or
`SENLUN_AUTODETECT_VIRTUALIZATION=disabled` to disable the corresponding collection.
No full-process cache or arbitrary command facility is maintained. The default
host-reporting interval is three seconds, adjustable centrally within 1–300 seconds.
Size retention and database capacity for the chosen interval before production use.

## Upgrade boundary

Database schema v3 is forward-only and requires a successful private SQLite backup
before migration. Enrollment/credential protocol remains v2; config and probes are
separately versioned schema v1. Upgrade the Service before Agents, after configuring
the public URL and bootstrap token. A rollback to a schema-v2 Service requires
stopping writers and restoring its pre-migration backup, not opening the v3 database
with the old executable. Do not publish this branch until its added local/CI
regressions and regenerated Web/license assets have been validated.


## Shanghai return routes and Net.Coffee scores

The built-in node card, list and detail keep their existing tags and periodic
latency probes. Shanghai TCP return routes are separate operator-collected
snapshots, not labels inferred from a latency measurement. IPv4 and IPv6 are
stored separately, with target, source and collection time. Saved reports remain
visible with their collection time without display expiry until refreshed.
Changing the registered IP invalidates its displayed carrier result; it never
transfers a verdict to the new address.

Select **Detect** in the node's **Network quality** header to request a fresh
Shanghai three-carrier TCP report for the selected IPv4/IPv6 address. The
administrator mutation keeps the normal session and CSRF protection. Only this
explicit action queues work; switching families and loading pages read existing
results. The header shows queued/running/failure state and update time. Completed
results replace only the matching family. The old report stays visible on a
failure, clearly marked as a previous result. There is no file-upload workflow.

The corresponding authenticated Senlun Agent actively claims this fixed task.
No executable, script, arbitrary target or shell arguments come from the Service.
It uses a closed schema with a unique task ID, family, registered address and
expiry. The Service accepts results only from that node's current credential,
for the current running task, within its lease and with the same still-registered
address. There is one collector per Agent, at most two running Service-wide and
eight live requests; stored state is bounded to two checks and one capability
record per node. Requests have a ten-minute queue deadline, an eight-minute lease
and a one-minute per-family cooldown. Agent result delivery retains just one
bounded result until acknowledgment or lease expiry. Metric collection and the
existing 60-second probes run independently.

Collection reuses the reviewed TcpQuality route-only core at commit
`db52fc60523320fc4a34b5c369f28be38df21d13`, SHA-256
`351491ece557ad4c26143b33a38d8b0b50a1872c7b073839e22ee8845771f928`.
It is GPL-3.0-only upstream code, downloaded and verified at an administrator's
request rather than copied into Senlun binaries. Only the dedicated fixed
wrapper is bundled. The child gets a private temporary HOME/TMPDIR and an empty
environment, with no Agent token, Service authentication or host credentials.
It requires existing Bash, curl, GNU timeout and standard utilities, and
CAP_NET_RAW (already granted by Vastora's existing managed probe runtime);
standalone installs must arrange this explicitly. It does not run as root or
invoke sudo. Missing capability/tools is reported as unavailable.

When traceroute is missing, the previously authorized temporary-tool policy
supports Debian/Ubuntu amd64/arm64: read existing official apt metadata, download
the matching libc-only package through HTTPS, verify its hash and architecture,
and extract under this task's private directory. There is no package install,
apt update or persistent tool/cache. Unexpected platforms, dependencies and
layouts fail closed. Temporary files are removed after the fixed wrapper exits.
The route core has a 240-second limit; the full process group is bounded to 390
seconds plus a five-second forced stop. Before and after collection, the chosen
family's actual public egress must match the registered address. It never runs
throughput tests, changes host/network settings or uploads a report. Third
parties see normal public route probes, public-address queries (ipify), the
TcpQuality target-list retrieval and public hop-IP ASN lookups (Team Cymru).
This is monitoring evidence from an authenticated node, not a cryptographic
attestation. No raw trace, SSH credential or subscription belongs in an issue.

Service control schema v8 adds only bounded collector/check state with a paired
consistent pre-migration backup and forward-only transaction; existing node
identities/options, reports, traffic and probe configuration remain untouched.
Older Agents continue their unchanged monitoring transport; they do not gain
one-shot collection until updated. The UI identifies an unavailable collector
rather than pretending a request executed. The removed administrator import API
and SSH collection utility have no alias or runtime fallback.

Net.Coffee uses the existing administrator-enabled IP information setting and
fixed provider HTTP lane. A normal page refresh reads the bounded address cache
only; it does not query a third party. Select a node's IP badge and choose
**Update score** to use the saved result while it is less than 24 hours old,
or query the registered address when missing or expired. Its original
`trust_score` is shown as 0–100, higher is better; it is not an abuse probability,
a computed purity percentage or an availability guarantee. IPv4/IPv6 each retain
source and timestamp. Successful normalized results are committed to the control
SQLite database before being returned and restored on Service startup, including
the original collection time. Control schema v9 adds this cache using the existing
paired pre-migration backup and a forward-only transaction; metrics remain v2.
An older Service requires its matched pre-migration database pair for rollback.
An initial upgrade cannot recover entries held only in an older process's memory;
its next successful query starts durable caching.

The shared IP information cache retains at most 256 records, each no larger than
16 KiB, with deterministic oldest-first eviction in memory and SQLite. Only
normalized lookup/latency fields are saved; raw provider responses and credentials
are excluded. A changed registered address cannot use another address's result.
Missing values show unknown. Expired scores keep their last value with a neutral
**待更新** marker; failed requests and missing provider scores do not replace a
previous score or advance its timestamp. Manual refresh obeys the same TTL and
provider quotas. Existing opt-in, address checks and administrator privacy
restrictions remain in effect.

The IPv4/IPv6 switch lives in the shared **Network quality** header above the
route pills and latency display. It controls the score, routes and latency
together. A missing family stays unknown. Detection updates that family's IP
score through the existing provider lane as well; a provider failure does not
cancel a queued route check. Technical sources/targets remain inside details.
The shared card/list/detail badge shows the score and its quality label:
green **纯净** for 80–100, amber **一般** for 40–79 and red **高危** for 0–39.
Missing and stale results use neutral gray, never a fabricated zero. The colors
do not grade route speed or guarantee the absence of abuse history.

### On-demand IP unlock and Google region checks

Administrators can trigger a bounded, one-shot unlock and Google region check
from the **IP 质量** dialog for the selected IPv4 or IPv6 family. Agents pull a
fixed task (`POST /api/v1/agents/ip-unlock/claim`) containing only task ID,
address family, registered address and lease expiration—no URLs, scripts or
commands cross the API.

The Agent executes fixed HTTPS probes using an isolated, credential-free client
bound to the requested IP family (`0.0.0.0` or `::`) with proxy settings and
automatic retries disabled, after confirming the host's public egress matches
the registered address:

- **Google region (送中 detection)**: checks YouTube Premium's Google-reported
  country (`INNERTUBE_CONTEXT_GL` / `countryCode`) and `google.com` redirect
  headers. Hong Kong nodes naturally redirecting to `google.com.hk` remain
  normal (`HK`); only `CN` / `google.cn` localization is flagged as `china`
  (送中), and `429` / `/sorry/` responses are reported as `captcha`.
- **Streaming and AI services**: checks YouTube, Netflix (distinguishing full
  access from originals-only), Disney+, ChatGPT, Reddit, and (on IPv4 only,
  since TikTok's public web endpoints do not publish IPv6 `AAAA` records)
  TikTok. Reddit probes `oauth.reddit.com/api/v1/me` with a compliant
  descriptive `User-Agent` before checking anonymous web access, reporting
  `app_only` when the API is reachable (`401`) while anonymous web HTML is
  blocked by Fastly WAF.

Service control schema v10 adds bounded `ip_unlock_collectors` and
`ip_unlock_checks` tables via a forward-only migration with paired pre-migration
backup; metrics remain v2. Per-family reports are persisted alongside node
options without display expiry and invalidated when the registered IP changes.
Older Agents report `upgrade_required` until updated and continue normal
monitoring unchanged.
