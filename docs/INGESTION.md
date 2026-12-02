# Agent ingestion group commit

The Service collects snapshot and probe requests into bounded SQLite group
commits. Sampling intervals, source timestamps, traffic-period accounting and
the released HTTP request protocol are unchanged. Exact history now lives in
a ten-minute memory window; durable history uses minute summaries. See
[Monitoring storage](METRICS-STORAGE.md) for retention and bounds.

## Bounds and acknowledgement

- At most 64 requests wait in the queue and 64 requests share a transaction.
  The existing 128-request HTTP concurrency limit still applies. Each request
  remains subject to the existing body and protocol limits.
- A batch waits at most one second to collect more requests. A full batch
  flushes immediately. The regular three-second Agent timer is unchanged.
- HTTP success is sent only after the ledger transaction commits. WAL and
  `synchronous=FULL` settings are unchanged; queue admission is not a durable
  acknowledgement for every exact historical sample. Hot samples and the
  unflushed current minute are volatile; committed traffic counters are not.
- Queue saturation, worker loss and acknowledgement timeouts return HTTP 503.
  An ambiguous timeout can still be followed by a commit, as with the previous
  blocking database path. Recent sample IDs are deduplicated across normal
  restart within the bounded window described in the storage document.
- Cancelling a caller does not remove its accepted request from the batch.
  Closing the queue drains accepted requests while the runtime remains alive.
  An abrupt process exit may lose exact hot history and the unflushed minute,
  including accepted samples; committed traffic accounting remains durable.

## Isolation and accounting

Authentication is checked again against the current database when processing
the request. A revoked credential cannot retain authority by waiting in a queue.
Each request has a savepoint: invalid credentials, rate-limit failures and invalid
probe batches do not discard valid neighbouring requests or leave partial probe
results. SQLite/commit failures roll back the whole batch before any success is
sent. Completed minutes flush transactionally; retention pruning is separate.

Every accepted unique sample contributes to its minute summary. Traffic counters are processed in queue
order using the existing per-direction deltas and reset rules, within the same
transaction as their samples. No latest-only replacement, averaging or dropped
samples is used to calculate traffic. Display history is aggregated as described
in [Monitoring storage](METRICS-STORAGE.md).
