use std::{io, path::Path};

use super::{DirectoryEntries, PackageIo};

pub(super) struct TestIo;

impl PackageIo for TestIo {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn read_dir(
        &self,
        path: &Path,
        visit: &mut dyn FnMut(&mut DirectoryEntries<'_>),
    ) -> io::Result<()> {
        visit(&mut std::fs::read_dir(path)?);
        Ok(())
    }
}
