use super::*;
use crate::diagnostics::NO_DIAGNOSTICS;

mod brief_linkage;
mod event_epoch;
mod foundation_errors;
mod inventory;
mod projection_members;
mod redaction_proof;
mod state_identity;

use crate::tests::{seed_runtime_metadata, write_identity};

const SYNC: ObserverSync = ObserverSync {
    write_probe_identity: write_identity,
    diagnostics: &NO_DIAGNOSTICS,
};

fn migrated_connection() -> Result<Connection> {
    let connection = crate::tests::migrated_connection()?;
    seed_runtime_metadata(&connection)?;
    Ok(connection)
}
