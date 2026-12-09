//! Faults at the rejected-source write boundary, not at transition-kernel commits.

use super::{
    persistence::{
        mark_persistence_failure, PersistenceCertainty, PersistenceFailure, PersistenceFailurePhase,
    },
    RuntimeDb, RuntimeDbWriteContext,
};
use anyhow::Result;
use rusqlite::{ffi, Transaction};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Fault {
    IoErr,
    Busy,
    CommitUnknownRolledBack,
    CommitUnknownCommitted,
}

impl Fault {
    fn outcome(self) -> (i32, PersistenceCertainty, PersistenceFailurePhase) {
        use PersistenceCertainty::{DefinitelyNotCommitted, Indeterminate};
        use PersistenceFailurePhase::{Callback, Commit};
        match self {
            Self::IoErr => (ffi::SQLITE_IOERR, DefinitelyNotCommitted, Callback),
            Self::Busy => (ffi::SQLITE_BUSY, DefinitelyNotCommitted, Callback),
            Self::CommitUnknownRolledBack | Self::CommitUnknownCommitted => {
                (ffi::SQLITE_IOERR, Indeterminate, Commit)
            }
        }
    }

    pub(crate) const ERROR_MESSAGE: &'static str = "injected rejected-source transaction error";

    fn error(self) -> anyhow::Error {
        rusqlite::Error::SqliteFailure(
            ffi::Error::new(self.outcome().0),
            Some(Self::ERROR_MESSAGE.into()),
        )
        .into()
    }
}

struct Armed {
    db: PathBuf,
    message_id: String,
    next: Option<Fault>,
    visits: usize,
}

// The scheduler fixtures use the current-thread runtime; unrelated tests and
// writes on other threads must never consume the fault.
thread_local! {
    static ARMED: RefCell<Option<Armed>> = const { RefCell::new(None) };
}

pub(crate) struct Arm(std::marker::PhantomData<std::rc::Rc<()>>);

pub(crate) fn arm(path: &Path, message_id: &str, fault: Fault) -> Arm {
    ARMED.with_borrow_mut(|state| {
        assert!(state.is_none(), "a quarantine fault is already armed");
        *state = Some(Armed {
            db: path.to_owned(),
            message_id: message_id.to_owned(),
            next: Some(fault),
            visits: 0,
        });
    });
    Arm(std::marker::PhantomData)
}

impl Arm {
    pub(crate) fn assert_consumed_once(&self) {
        ARMED.with_borrow(|state| {
            let armed = state.as_ref().expect("quarantine fault not armed");
            assert!(armed.next.is_none(), "quarantine fault not consumed");
            assert_eq!(armed.visits, 1, "quarantine transaction was replayed");
        });
    }
}

impl Drop for Arm {
    fn drop(&mut self) {
        ARMED.with_borrow_mut(|state| *state = None);
    }
}

pub(super) fn take(path: &Path, message_id: &str) -> Option<Fault> {
    ARMED.with_borrow_mut(|state| {
        let armed = state.as_mut()?;
        if armed.db != path || armed.message_id != message_id {
            return None;
        }
        armed.visits += 1;
        armed.next.take()
    })
}

#[derive(Debug, thiserror::Error)]
#[error("force rollback before simulating a transaction result")]
struct FixtureRollback;

pub(super) fn run<T>(
    db: &RuntimeDb,
    context: RuntimeDbWriteContext,
    write: impl FnOnce(&Transaction<'_>) -> Result<T>,
    fault: Fault,
    message_id: &str,
) -> Result<T> {
    let mut ran = false;
    let result = db.transaction_deferred_once_with_context(context, |tx| {
        ran = true;
        let value = write(tx)?;
        let staged: i64 = tx.query_row(
            "SELECT count(*) FROM queue_entries q JOIN queue_message_dispositions d
               ON q.agent_id=d.agent_id AND q.identity_incarnation=d.identity_incarnation
              AND q.message_id=d.message_id
             WHERE q.message_id=?1 AND q.status='quarantined' AND d.disposition='dead_lettered'",
            [message_id],
            |row| row.get(0),
        )?;
        assert_eq!(staged, 1, "quarantine and its receipt must be staged");
        match fault {
            Fault::IoErr | Fault::Busy => Err(fault.error()),
            Fault::CommitUnknownRolledBack => Err(FixtureRollback.into()),
            Fault::CommitUnknownCommitted => Ok(value),
        }
    });
    assert!(ran, "fixture did not enter the quarantine write");
    match fault {
        Fault::IoErr | Fault::Busy => return result,
        Fault::CommitUnknownRolledBack => {
            // Simulate a lost commit acknowledgement after a real rollback.
            let error = result.err().expect("fixture did not roll back");
            assert!(error.is::<FixtureRollback>());
            let failure = error.downcast_ref::<PersistenceFailure>().unwrap();
            assert_eq!(
                failure.certainty(),
                PersistenceCertainty::DefinitelyNotCommitted
            );
        }
        Fault::CommitUnknownCommitted => {
            // The real writer committed; only its acknowledgement is lost.
            result?;
        }
    }
    let (_, certainty, phase) = fault.outcome();
    Err(mark_persistence_failure(
        fault.error(),
        certainty,
        phase,
        None,
    ))
}
