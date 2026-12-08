use holon_agent_templates::{DirectoryEntries, PackageIo};
use std::{io, path::Path};

use crate::diagnostics::io_probe;

pub(crate) struct RuntimePackageIo;

impl PackageIo for RuntimePackageIo {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        io_probe::read(path)
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        io_probe::read_to_string(path)
    }

    fn read_dir(
        &self,
        path: &Path,
        visit: &mut dyn FnMut(&mut DirectoryEntries<'_>),
    ) -> io::Result<()> {
        visit(&mut io_probe::read_dir(path)?);
        Ok(())
    }
}
