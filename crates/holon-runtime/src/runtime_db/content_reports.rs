//! Runtime entry point for content reports.

use anyhow::Result;

pub use holon_storage::content_reports::{
    ContentReportError, ContentReportRecord, NewContentReport, MAX_CLIENT_REQUEST_ID_CHARS,
    MAX_DESCRIPTION_CHARS, MAX_IDENTIFIER_CHARS, REPORT_CATEGORIES,
};

use super::types::ContentReportRepository;

impl<'a> ContentReportRepository<'a> {
    pub fn create(&self, report: NewContentReport) -> Result<ContentReportRecord> {
        self.db
            .transaction(|tx| holon_storage::content_reports::create_tx(tx, &report))
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
