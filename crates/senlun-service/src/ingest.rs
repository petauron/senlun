//! Bounded group commit for agent ingestion. Acknowledgements follow commit;
//! cancelled callers do not discard queued samples or bypass deduplication.
use crate::storage::{Storage, StorageError};
use crate::{ApiError, HANDLER_TIMEOUT, map_storage_error, session_gate};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use senlun_protocol::{CompactSystemSnapshot, HostProfile, ProbeBatch, SystemSnapshot};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::time::{Instant, timeout, timeout_at};

const QUEUE_CAPACITY: usize = 64;
const MAX_BATCH: usize = 64;
const MAX_BATCH_DELAY: Duration = Duration::from_secs(1);

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IngestOutcome {
    Inserted,
    Deduplicated,
    ProbesAccepted,
}

pub(crate) enum Input {
    Snapshot {
        token_hash: String,
        snapshot: Box<SystemSnapshot>,
        received_at: u64,
    },
    Compact {
        token_hash: String,
        snapshot: Box<CompactSystemSnapshot>,
        received_at: u64,
    },
    Probes {
        token: String,
        batch: ProbeBatch,
        received_at: u64,
    },
}
impl Input {
    fn received_at(&self) -> u64 {
        match self {
            Self::Snapshot { received_at, .. }
            | Self::Compact { received_at, .. }
            | Self::Probes { received_at, .. } => *received_at,
        }
    }
}
struct Pending {
    input: Input,
    reply: oneshot::Sender<Result<IngestOutcome, ApiError>>,
    _lease: Option<Arc<session_gate::SessionLease>>,
}
pub(crate) struct Ingestor {
    sender: mpsc::Sender<Pending>,
}

impl Ingestor {
    pub(crate) fn start(storage: Arc<Storage>, permit: Arc<Semaphore>) -> Self {
        let (sender, mut receiver) = mpsc::channel::<Pending>(QUEUE_CAPACITY);
        tokio::spawn(async move {
            while let Some(first) = receiver.recv().await {
                let mut pending = Vec::with_capacity(MAX_BATCH);
                pending.push(first);
                let deadline = Instant::now() + MAX_BATCH_DELAY;
                while pending.len() < MAX_BATCH {
                    match timeout_at(deadline, receiver.recv()).await {
                        Ok(Some(item)) => pending.push(item),
                        Ok(None) | Err(_) => break,
                    }
                }
                // No sender is owned by this worker. Dropping all AppStates
                // closes the queue and drains accepted partial batches.
                let Ok(Ok(guard)) =
                    timeout(HANDLER_TIMEOUT, Arc::clone(&permit).acquire_owned()).await
                else {
                    for item in pending {
                        let _ = item
                            .reply
                            .send(Err(ApiError::unavailable("database queue timed out")));
                    }
                    continue;
                };
                let storage = Arc::clone(&storage);
                if tokio::task::spawn_blocking(move || {
                    let _guard = guard;
                    let outcome =
                        storage.ingest_batch(&pending.iter().map(|p| &p.input).collect::<Vec<_>>());
                    match outcome {
                        Ok(results) => {
                            for (item, result) in pending.into_iter().zip(results) {
                                let _ = item.reply.send(result.map_err(map_storage_error));
                            }
                        }
                        Err(error) => {
                            let error = map_storage_error(error);
                            for item in pending {
                                let _ = item.reply.send(Err(error.clone()));
                            }
                        }
                    }
                })
                .await
                .is_err()
                {
                    tracing::error!("ingestion database worker failed");
                }
            }
        });
        Self { sender }
    }

    pub(crate) async fn submit(&self, input: Input) -> Result<IngestOutcome, ApiError> {
        let (reply, response) = oneshot::channel();
        self.sender
            .try_send(Pending {
                input,
                reply,
                _lease: session_gate::current(),
            })
            .map_err(|_| ApiError::unavailable("ingestion queue is unavailable or full"))?;
        timeout(HANDLER_TIMEOUT, response)
            .await
            .map_err(|_| ApiError::unavailable("ingestion commit timed out"))?
            .map_err(|_| ApiError::unavailable("ingestion worker is unavailable"))?
    }
}

impl Storage {
    // Savepoints isolate validation failures. A SQLite/commit failure fails all
    // requests before acknowledgements, preserving the existing durability rule.
    fn ingest_batch(
        &self,
        inputs: &[&Input],
    ) -> Result<Vec<Result<IngestOutcome, StorageError>>, StorageError> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut results = Vec::with_capacity(inputs.len());
        // Neither configuration table changes in this transaction. The queue worker
        // limits the options map to at most MAX_BATCH distinct authenticated nodes.
        let mut options = HashMap::new();
        let mut tasks = None;
        for input in inputs {
            tx.execute_batch("SAVEPOINT ingest_item")?;
            let cache = (inputs.len() > 1).then_some(&mut options);
            let result = match input {
                Input::Snapshot {
                    token_hash,
                    snapshot,
                    received_at,
                } => crate::control::authenticated_node_hash(&tx, token_hash).and_then(|node| {
                    Self::ingest_snapshot_with_options(&tx, node, snapshot, *received_at, cache)
                }),
                Input::Compact {
                    token_hash,
                    snapshot,
                    received_at,
                } => expand_snapshot(&tx, token_hash, snapshot).and_then(|(node, full)| {
                    Self::ingest_snapshot_with_options(&tx, node, &full, *received_at, cache)
                }),
                Input::Probes {
                    token,
                    batch,
                    received_at,
                } => {
                    let result = if inputs.len() == 1 {
                        Self::ingest_probes_tx(&tx, token, batch, *received_at)
                    } else {
                        Self::ingest_probes_with_tasks(&tx, token, batch, *received_at, &mut tasks)
                    };
                    result.map(|()| IngestOutcome::ProbesAccepted)
                }
            };
            match result {
                Ok(outcome) => {
                    tx.execute_batch("RELEASE ingest_item")?;
                    results.push(Ok(outcome));
                }
                Err(error @ StorageError::Database(_)) => return Err(error),
                Err(error) => {
                    tx.execute_batch("ROLLBACK TO ingest_item; RELEASE ingest_item")?;
                    results.push(Err(error));
                }
            }
        }
        if let Some(now) = inputs.iter().map(|input| input.received_at()).max() {
            crate::storage::rollups::flush(&tx, now, false)?;
        }
        tx.commit()?;
        Ok(results)
    }

    #[cfg(test)]
    pub(crate) fn ingest(
        &self,
        token_hash: &str,
        snapshot: &SystemSnapshot,
        received_at: u64,
    ) -> Result<(), StorageError> {
        self.ingest_batch(&[&Input::Snapshot {
            token_hash: token_hash.into(),
            snapshot: Box::new(snapshot.clone()),
            received_at,
        }])?
        .remove(0)
        .map(|_| ())
    }
    #[cfg(test)]
    pub(crate) fn ingest_probes(
        &self,
        token: &str,
        batch: &ProbeBatch,
        received_at: u64,
    ) -> Result<(), StorageError> {
        self.ingest_batch(&[&Input::Probes {
            token: token.into(),
            batch: batch.clone(),
            received_at,
        }])?
        .remove(0)
        .map(|_| ())
    }
}

fn expand_snapshot(
    db: &Connection,
    token_hash: &str,
    snapshot: &CompactSystemSnapshot,
) -> Result<(String, SystemSnapshot), StorageError> {
    let (node, profile) = db
        .prepare_cached(
            "SELECT id,name,agent_version,operating_system,kernel_version,architecture,
                    cpu_name,cpu_cores,virtualization,region,node_group
             FROM nodes WHERE token_hash=?1 AND disabled_at_ms IS NULL",
        )?
        .query_row([token_hash], |row| {
            Ok((
                row.get(0)?,
                HostProfile {
                    host_name: row.get(1)?,
                    agent_version: row.get(2)?,
                    operating_system: row.get(3)?,
                    kernel_version: row.get(4)?,
                    architecture: row.get(5)?,
                    cpu_name: row.get(6)?,
                    cpu_cores: row.get(7)?,
                    virtualization: row.get(8)?,
                    region: row.get(9)?,
                    group: row.get(10)?,
                },
            ))
        })
        .optional()?
        .ok_or(StorageError::Unauthorized)?;
    if profile.operating_system.is_empty() || profile.hash() != snapshot.host_profile_hash {
        return Err(StorageError::Conflict("host profile mismatch"));
    }
    // The handler checked the dynamic fields. The stored profile is only known here.
    let full = snapshot.clone().into_full(profile);
    crate::validate_snapshot_profile(&full)
        .map_err(|_| StorageError::InvalidInput("invalid snapshot"))?;
    Ok((node, full))
}
