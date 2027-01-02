//! Curated Markdown is a live source. The index holds only a bounded projection.
mod reader;
mod sections;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Mutex,
};

use anyhow::Result;
use holon_agent_templates::templates::{MEMORY_OPERATOR_INITIAL, MEMORY_SELF_INITIAL};
use holon_domain::runtime_ref::AgentMemorySelector;
use holon_memory_index::{projection::agent_memory_markdown_document, MemoryDocument};
use serde_json::json;

use holon_memory_index::maintenance::MarkdownProjection;
use reader::{Directory, ReadOutcome, Source};
use sections::{blocks, Block, Part};

const MAX_MEMORY_TOPIC_FILES: usize = 32;
const MAX_MEMORY_TOTAL_CHUNKS: usize = 128;
const MAX_MEMORY_TOTAL_INDEXED_CHARS: usize = 256_000;
const MAX_MEMORY_DISPLAY_HEADING_CHARS: usize = 128;

struct Topic<'a> {
    agent_id: &'a str,
    name: &'a str,
    source: &'a Source,
}

impl Topic<'_> {
    fn document(&self, text: &str) -> MemoryDocument {
        let title = match self.name {
            "self" => "Agent self memory",
            "operator" => "Operator collaboration memory",
            name => name,
        };
        let mut doc = agent_memory_markdown_document(
            self.agent_id.into(),
            self.name,
            title,
            &self.source.path,
            text.into(),
            self.source.modified,
        );
        doc.metadata["topic"] = json!(self.name);
        doc
    }

    fn chunk(
        &self,
        block: &Block<'_>,
        part: &Part<'_>,
        index: usize,
        count: usize,
    ) -> MemoryDocument {
        let mut doc = self.document(part.text);
        doc.source_ref.push(':');
        doc.source_ref.push_str(&block.id);
        if let Some(heading) = &block.heading {
            // Only the display copy is abbreviated; block.id uses the full heading.
            let heading = match heading.char_indices().nth(MAX_MEMORY_DISPLAY_HEADING_CHARS) {
                Some((end, _)) => {
                    doc.metadata["heading_truncated"] = json!(true);
                    &heading[..end]
                }
                None => heading.as_str(),
            };
            doc.metadata["heading"] = json!(heading);
            doc.title.push_str(": ");
            doc.title.push_str(heading);
        }
        doc.metadata["start_line"] = json!(part.start_line);
        doc.metadata["end_line"] = json!(part.end_line);
        if count > 1 {
            doc.metadata["part_index"] = json!(index);
            doc.metadata["part_count"] = json!(count);
            if index < count {
                doc.metadata["next_part_ref"] =
                    json!(format!("{}:part_{}", doc.source_ref, index + 1));
            }
            doc.source_ref.push_str(&format!(":part_{index}"));
        }
        doc
    }

    fn resolve(&self, selector: Option<&AgentMemorySelector>) -> Option<MemoryDocument> {
        let Some(selector) = selector else {
            let mut doc = self.document(&self.source.text);
            doc.metadata["start_line"] = json!(1);
            doc.metadata["end_line"] = json!(self.source.text.lines().count());
            return Some(doc);
        };
        let blocks = blocks(&self.source.text);
        let mut matches = blocks.iter().filter(|block| block.id == selector.block);
        let block = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let parts = block.parts();
        if selector.part.is_some() != (parts.len() > 1) {
            return None;
        }
        let index = selector.part.unwrap_or(1);
        Some(self.chunk(block, parts.get(index.checked_sub(1)?)?, index, parts.len()))
    }
}

#[derive(Default)]
struct Projection {
    snapshot: MarkdownProjection,
    chars: usize,
    quota: Option<&'static str>,
}

impl Projection {
    fn add(&mut self, topic: Topic<'_>) -> bool {
        let mut seen = HashSet::new();
        for block in blocks(&topic.source.text) {
            // Identical normalized headings and bodies share an identity. Index
            // it only once; live resolution rejects ambiguous identities.
            if !seen.insert(block.id.clone()) {
                continue;
            }
            let parts = block.parts();
            for (i, part) in parts.iter().enumerate() {
                if self.snapshot.documents.len() == MAX_MEMORY_TOTAL_CHUNKS {
                    self.quota = Some("total_chunks");
                    return false;
                }
                let doc = topic.chunk(&block, part, i + 1, parts.len());
                let chars = doc.title.chars().count() + doc.body.chars().count();
                if self.chars + chars > MAX_MEMORY_TOTAL_INDEXED_CHARS {
                    self.quota = Some("total_indexed_chars");
                    return false;
                }
                self.snapshot.documents.push(doc);
                self.chars += chars;
            }
        }
        true
    }
}

fn scan(directory: &Directory, agent_id: &str) -> Result<Projection> {
    let (topics, partial) = directory.topics()?;
    let mut projection = Projection {
        quota: partial.then_some("directory_entries"),
        ..Default::default()
    };
    let mut files = 0;
    for name in &topics {
        let source = match directory.read(name, true) {
            Ok(ReadOutcome::Found(source)) => source,
            Ok(ReadOutcome::Missing) => continue,
            Ok(ReadOutcome::Oversized) => {
                projection.quota = Some("file_bytes");
                continue;
            }
            Err(error) => {
                tracing::warn!(agent_id, topic = name, %error, "preserving unreadable curated memory for retry");
                projection.snapshot.failed_topics.insert(name.clone());
                continue;
            }
        };
        if source.text.trim().is_empty()
            || matches!(
                source.text.as_str(),
                MEMORY_SELF_INITIAL | MEMORY_OPERATOR_INITIAL
            )
        {
            continue;
        }
        if files == MAX_MEMORY_TOPIC_FILES {
            projection.quota = Some("topic_files");
            break;
        }
        files += 1;
        if !projection.add(Topic {
            agent_id,
            name,
            source: &source,
        }) {
            break;
        }
    }
    Ok(projection)
}

fn mark_partial(document: &mut MemoryDocument, reason: &str) {
    document.metadata["quota_truncated"] = json!(true);
    document.metadata["quota_reason"] = json!(reason);
}

// A live lookup consults the last scan's advisory coverage without reading siblings.
static COVERAGE: std::sync::LazyLock<Mutex<HashMap<PathBuf, &'static str>>> =
    std::sync::LazyLock::new(Default::default);

pub(super) fn documents(home: &Path, agent_id: &str) -> Result<MarkdownProjection> {
    let mut projection = match Directory::open(home)? {
        Some(directory) => scan(&directory, agent_id)?,
        None => Projection::default(),
    };
    let mut warned = COVERAGE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(reason) = projection.quota {
        if warned.insert(home.to_owned(), reason) != Some(reason) {
            tracing::warn!(
                agent_id,
                quota_reason = reason,
                "curated memory index coverage is partial"
            );
        }
        for document in &mut projection.snapshot.documents {
            mark_partial(document, reason);
        }
    } else {
        warned.remove(home);
    }
    Ok(projection.snapshot)
}

pub(super) fn get(
    home: &Path,
    agent_id: &str,
    name: &str,
    selector: Option<&AgentMemorySelector>,
) -> Result<Option<MemoryDocument>> {
    let Some(directory) = Directory::open(home)? else {
        return Ok(None);
    };
    let ReadOutcome::Found(source) = directory.read(name, false)? else {
        return Ok(None);
    };
    let Some(mut document) = (Topic {
        agent_id,
        name,
        source: &source,
    })
    .resolve(selector) else {
        return Ok(None);
    };
    if source.text.len() as u64 > reader::MAX_SCAN_BYTES {
        mark_partial(&mut document, "file_bytes");
    } else if let Some(reason) = COVERAGE.lock().unwrap_or_else(|e| e.into_inner()).get(home) {
        mark_partial(&mut document, reason);
    }
    Ok(Some(document))
}
