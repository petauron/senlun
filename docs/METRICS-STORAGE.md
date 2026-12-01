# Monitoring storage

Senlun follows Komari's short exact window plus sealed-minute storage model.
Exact samples remain in a bounded in-memory SQLite database for ten minutes.
Persisted history starts with UTC-minute summaries and gets coarser as it ages.
`SENLUN_RETENTION_DAYS` sets the overall retention of all persisted resolutions.

The reference is Komari 1.6.0 at
[`1b76b7ad`](https://github.com/komari-monitor/komari/tree/1b76b7ad5bc3de6529bb7f0577069b4ac241fec3):
its [rollup implementation](https://github.com/komari-monitor/komari/blob/1b76b7ad5bc3de6529bb7f0577069b4ac241fec3/pkg/metric/rollup.go)
and [storage configuration](https://github.com/komari-monitor/komari/blob/1b76b7ad5bc3de6529bb7f0577069b4ac241fec3/internal/metricstore/config.go).
Senlun uses the tier windows from [Komari 1.6.2's storage configuration](https://github.com/komari-monitor/komari/blob/1.6.2/internal/metricstore/config.go#L164).

| Source resolution | Promote complete parent buckets after | Next resolution |
| --- | --- | --- |
| 1 minute | 10 hours | 5 minutes |
| 5 minutes | 50 hours | 1 hour |
| 1 hour | 25 days | 1 day |

An hourly maintenance pass promotes bounded batches from the finest eligible
tier first. A complete parent window must end before the applicable age cutoff.
The replacement and removal of the source rows commit together. Reads can
include multiple resolutions while promotion catches up. Cleanup removes
complete buckets whose end has passed the configured retention cutoff.

## Sampling, persistence and bounds

- Agent sampling and source timestamps are unchanged. Buckets use Service
  receive time, aligned to UTC `[minute, minute + 60 seconds)` boundaries.
- The hot database is capped at 64 MiB. Pending HTTP requests retain the existing
  queue/concurrency/body bounds. Database-full or queue-full conditions fail
  explicitly; samples are not silently dropped to reclaim memory.
- The design target is 64 nodes in normal operation and up to 128 nodes, with
  snapshots every 3 seconds and typical probe intervals of 30–60 seconds.
  At one sample per probe every 5 seconds, 128 nodes running 16 probes each
  generate 128 × 16 × 120 = 245,760 probe samples in a full ten-minute window.
  Each row stores three 36-byte text UUIDs. The node/sample unique index stores
  two more copies, the node/task/time index two, and the node/time index one.
  Those eight copies alone need 288 bytes per row, or 67.5 MiB in total,
  exceeding the 64 MiB cap before timestamps, status, record headers, page
  slack, the pending index, or snapshots. At 64 nodes the same UUIDs alone
  need 33.75 MiB. For dense probe assignments across 64–128 nodes, use
  30–60 second intervals and check actual hot database headroom.
- Completed minutes flush every three seconds and during ingestion. Clean
  shutdown also flushes the partial current minute. A backup flushes the hot
  window owned by its Storage instance; a standalone CLI cannot read another
  process's volatile memory and backs up that Service's persisted minutes.
- The traffic ledger remains independent and is committed with each ingestion
  batch before success is acknowledged. Its integer counters, per-direction
  reset behavior and configured billing/reset days are unchanged.
- Exact hot history and the unflushed current minute are volatile, as in Komari.
  An abrupt process exit can lose them even though the traffic ledger committed.
  Success therefore confirms the ledger and acceptance into the hot window,
  not durable storage of every exact historical sample. Persisted summaries
  retain `synchronous=FULL`; this change does not weaken durable database modes.
- Snapshots have a ceiling of 64 samples per node/minute, above the existing
  minimum receive spacing. Probes have a ceiling of 32 samples per node/task/
  minute; the existing minimum five-second interval and two-per-interval gate
  normally admit at most 24. The extra bound also covers repeated restarts.

## Statistics and deduplication

Snapshot summaries retain per-field count, sum, minimum and maximum, plus the
last record. Re-aggregation is weighted by counts; a minute's average is not
given the same weight as a minute with more samples. Cumulative network counter
displays use their last integer values. The traffic ledger never derives usage
from these display summaries.

Probe summaries retain successful/failed counts, latency totals, last success,
error counts, and a sorted counted latency distribution. A minute contribution
holds at most 32 samples. Coarser buckets merge the exact value frequencies,
which preserves interpolated p50/p95/p99 for the samples covered by the
included buckets. Individual source timestamps and full probe records are
available for the hot window.
Queries let SQLite merge and sort frequencies; application memory does not
accumulate all retained values into a per-task vector.

Recent sample IDs are retained for a bounded deduplication window through the
end of the minute plus ten minutes. A partial index expires those ID lists once;
IDs are not retained throughout long-term history. Normal restart/retry within
that window cannot count committed minutes twice. The last snapshot ID is also
part of durable node state. An unflushed probe lost in an abrupt exit was never
part of a persisted minute; retrying it does not duplicate persisted history.

Hot rows keep transactional persisted markers. A read uses exact rows only when
they cover the entire persisted minute. Otherwise it uses the persisted summary
plus unpersisted hot rows. This prevents double counting or gaps during partial
eviction, late arrivals, backup flushes and same-minute restart/continuation.
A query cutting through a persisted bucket includes the complete bucket.
Charts align to the coarsest included source resolution, or a larger multiple
when the point budget requires it. Load coverage reports the coarsest archived
resolution as `source_resolution_ms` when present. Probe results report the
per-record resolution and the coarsest source resolution for the chart.

## Migration, cleanup and recovery

The forward-only control/metrics schema pair is **12 / 3**. Before upgrading a
released store, startup creates a private, matched backup of both databases and
their identity/version manifest. The tier upgrade creates the archive tables
and commits both schema markers atomically under exclusive rollback journals
with FULL durability. Existing minutes remain readable immediately and are
promoted during regular maintenance. Older schema pairs go through the
existing raw-to-minute conversion before this upgrade.
Invalid source data, full databases and integrity failures fail closed. There is
no automatic downgrade.

History pruning runs separately from ingestion. Deletion of nodes/tasks also
removes both hot and persisted monitoring data. Deleted raw pages become reusable
SQLite free pages; conversion does not promise immediate physical file shrinkage.
Restore the matching pre-upgrade backup pair when recovery requires old software;
never mix a control database with an unrelated metrics file.

The implementation uses existing rusqlite, Tokio and serde dependencies. Compare
I/O using complete matched lifecycles, including fixed cleanup work and final
checkpoint/shutdown flushing. Report per-process and backing-device counters
separately, retain variation, and verify traffic totals independently.
