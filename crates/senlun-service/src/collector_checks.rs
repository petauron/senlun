//! Public check state for the two family-specific Agent collectors.

use std::collections::HashMap;

use rusqlite::Connection;
use serde_json::{Value, json};

use crate::{control::unsigned, storage::StorageError};

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    ReturnRoute,
    IpUnlock,
}

pub(crate) fn for_clients<'a>(
    db: &Connection,
    nodes: impl Iterator<Item = &'a str>,
    now: u64,
) -> Result<(Checks, Checks), StorageError> {
    let ids = json!(nodes.collect::<Vec<_>>()).to_string();
    Ok((
        Kind::ReturnRoute.load(db, &ids, now)?,
        Kind::IpUnlock.load(db, &ids, now)?,
    ))
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Self::ReturnRoute => "return_route",
            Self::IpUnlock => "ip_unlock",
        }
    }

    pub(crate) fn load(self, db: &Connection, ids: &str, now: u64) -> Result<Checks, StorageError> {
        let prefix = self.prefix();
        let mut statement = db.prepare_cached(&format!(
            "SELECT n.id,c.available,k.family,k.state,k.error,k.created_at_ms,
                    k.finished_at_ms,k.expires_at_ms
             FROM nodes n LEFT JOIN {prefix}_collectors c
               ON c.node_id=n.id AND c.agent_version=n.agent_version
             LEFT JOIN {prefix}_checks k ON k.node_id=n.id
             WHERE n.id IN (SELECT value FROM json_each(?1)) ORDER BY n.id,k.family"
        ))?;
        let mut rows = statement.query([ids])?;
        let mut nodes = HashMap::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let capability = match row.get::<_, Option<i64>>(1)? {
                Some(1) => "ready",
                Some(_) => "unavailable",
                None => "upgrade_required",
            };
            let (_, checks) = nodes.entry(id).or_insert_with(|| (capability, Vec::new()));
            if let Some(family) = row.get::<_, Option<u8>>(2)? {
                let state: String = row.get(3)?;
                let error: String = row.get(4)?;
                let expires = unsigned(row.get(7)?);
                let expired = matches!(state.as_str(), "pending" | "running") && expires <= now;
                checks.push(json!({
                    "family": family,
                    "state": if expired { "failed" } else { &state },
                    "error": if expired { "timeout" } else { &error },
                    "created_at_unix_ms": unsigned(row.get(5)?),
                    "finished_at_unix_ms": unsigned(row.get(6)?),
                }));
            }
        }
        Ok(Checks {
            capability_key: format!("{prefix}_capability"),
            checks_key: format!("{prefix}_checks"),
            nodes,
        })
    }
}

pub(crate) struct Checks {
    capability_key: String,
    checks_key: String,
    nodes: HashMap<String, (&'static str, Vec<Value>)>,
}

impl Checks {
    pub(crate) fn decorate(&mut self, id: &str, value: &mut Value) {
        if let Some((capability, checks)) = self.nodes.remove(id) {
            value[&self.capability_key] = json!(capability);
            value[&self.checks_key] = Value::Array(checks);
        }
    }
}
