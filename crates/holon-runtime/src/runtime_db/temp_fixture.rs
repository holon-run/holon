use anyhow::Result;
use tempfile::TempDir;

use super::RuntimeDb;

pub struct TempRuntimeDb {
    pub db: RuntimeDb,
    _temp_dir: TempDir,
}

impl TempRuntimeDb {
    pub fn new() -> Result<Self> {
        Self::open_in(tempfile::tempdir()?)
    }

    fn open_in(temp_dir: TempDir) -> Result<Self> {
        let db = RuntimeDb::open_and_migrate(
            temp_dir.path().join("state/runtime.sqlite"),
            temp_dir.path().join("state/runtime.lock"),
        )?;
        Ok(Self {
            db,
            _temp_dir: temp_dir,
        })
    }
}

#[cfg(test)]
mod template {
    use std::{fs, sync::OnceLock};

    use anyhow::{anyhow, Context, Result};

    use super::TempRuntimeDb;

    impl TempRuntimeDb {
        /// Open a private copy of this process's freshly migrated fixture image.
        /// Copies inherit the template's `runtime_id`, `event_log_epoch`, and
        /// `conversation_cursor_signing_key`. Use [`Self::new`] instead for
        /// tests of migrations, first creation, Golden DBs, concurrency/locking,
        /// transaction rollback, crash recovery, identity generations/rebuilds,
        /// or privacy boundaries.
        #[allow(dead_code, reason = "only opted-in test shards call this constructor")]
        pub(crate) fn from_template() -> Result<Self> {
            // Cache bytes, not a TempDir (statics are never dropped), and
            // retain the first error rather than silently using a fresh DB.
            static IMAGE: OnceLock<Result<Vec<u8>, String>> = OnceLock::new();
            let image = IMAGE
                .get_or_init(|| build_image().map_err(|error| format!("{error:#}")))
                .as_deref()
                .map_err(|error| anyhow!("building runtime DB fixture template: {error}"))?;

            let temp_dir = tempfile::tempdir()?;
            let state_dir = temp_dir.path().join("state");
            fs::create_dir(&state_dir)?;
            fs::write(state_dir.join("runtime.sqlite"), image)
                .context("writing private runtime DB fixture copy")?;
            Self::open_in(temp_dir)
        }
    }

    fn build_image() -> Result<Vec<u8>> {
        let source = TempRuntimeDb::new()?;
        let image_path = source._temp_dir.path().join("template.sqlite");
        let image_name = image_path.to_str().context("non-UTF-8 template path")?;
        // SQLite materializes a consistent single-file backup, including
        // committed pages still in the source WAL.
        source
            .db
            .connection()?
            .execute("VACUUM INTO ?1", [image_name])
            .context("snapshotting freshly migrated runtime DB")?;
        fs::read(image_path).context("reading runtime DB fixture template")
    }
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests;
