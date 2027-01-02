use std::collections::HashMap;

use sha2::{Digest, Sha256};

const MAX_MEMORY_SECTION_CHUNK_CHARS: usize = 4_000;

pub(super) struct Block<'a> {
    pub id: String,
    pub heading: Option<String>,
    pub text: &'a str,
    pub start_line: usize,
}

#[derive(Default)]
struct Fence(Option<(char, usize)>);

impl Fence {
    /// True for delimiters as well as their contents. A short or mismatched
    /// delimiter cannot close a longer fence.
    fn consume(&mut self, line: &str) -> bool {
        let unindented = line.trim_start_matches(' ');
        if line.len() - unindented.len() > 3 {
            return self.0.is_some();
        }
        let line = unindented;
        if let Some(marker @ ('`' | '~')) = line.chars().next() {
            let width = line.chars().take_while(|c| *c == marker).count();
            if width >= 3 {
                match self.0 {
                    None if marker == '`' && line[width..].contains('`') => return false,
                    None => self.0 = Some((marker, width)),
                    Some((open, min))
                        if marker == open && width >= min && line[width..].trim().is_empty() =>
                    {
                        self.0 = None
                    }
                    _ => {}
                }
                return true;
            }
        }
        self.0.is_some()
    }
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned()
}

pub(super) fn blocks(text: &str) -> Vec<Block<'_>> {
    let mut fence = Fence::default();
    let mut starts = Vec::new();
    let mut counts = HashMap::new();
    let mut offset = 0;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        if !fence.consume(line) {
            if let Some(heading) = line
                .strip_prefix("## ")
                .map(str::trim)
                .filter(|h| !h.is_empty())
            {
                let normalized = heading.split_whitespace().collect::<Vec<_>>().join(" ");
                *counts.entry(normalized.clone()).or_insert(0) += 1;
                starts.push((i + 1, offset, normalized));
            }
        }
        offset += line.len();
    }
    let Some(&(_, first, _)) = starts.first() else {
        return vec![Block {
            id: "body".into(),
            heading: None,
            text,
            start_line: 1,
        }];
    };
    let mut blocks = Vec::new();
    let mut preamble = &text[..first];
    let mut start_line = 1;
    if preamble.starts_with("# ") {
        preamble = preamble.split_once('\n').map_or("", |(_, rest)| rest);
        start_line += 1;
    }
    if !preamble.trim().is_empty() {
        blocks.push(Block {
            id: "preamble".into(),
            heading: None,
            text: preamble,
            start_line,
        });
    }
    for (i, (start_line, start, heading)) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map_or(text.len(), |next| next.1);
        let section = &text[*start..end];
        let mut id = format!("sec_{}", digest(heading));
        if counts[heading] > 1 {
            let body = section.split_once('\n').map_or("", |(_, body)| body.trim());
            id.push('_');
            id.push_str(&digest(body));
        }
        blocks.push(Block {
            id,
            heading: Some(heading.clone()),
            text: section,
            start_line: *start_line,
        });
    }
    blocks
}

pub(super) struct Part<'a> {
    pub text: &'a str,
    pub start_line: usize,
    pub end_line: usize,
}

impl<'a> Block<'a> {
    pub fn parts(&self) -> Vec<Part<'a>> {
        let mut parts = Vec::new();
        let mut fence = Fence::default();
        let mut rest = self.text;
        let mut line = self.start_line;
        while !rest.is_empty() {
            let limit = rest
                .char_indices()
                .nth(MAX_MEMORY_SECTION_CHUNK_CHARS)
                .map_or(rest.len(), |(offset, _)| offset);
            let window = &rest[..limit];
            // Prefer a boundary outside code. Inside an oversized fence use
            // complete lines, then a scalar boundary for a single huge line.
            let mut safe = None;
            let mut last = 0;
            let mut probe = Fence(fence.0);
            for full_line in window
                .split_inclusive('\n')
                .take_while(|s| s.ends_with('\n'))
            {
                probe.consume(full_line);
                last += full_line.len();
                if probe.0.is_none() {
                    safe = Some(last);
                }
            }
            let end = if limit == rest.len() || last == 0 {
                limit
            } else {
                safe.unwrap_or(last)
            };
            if end == last {
                fence = probe;
            } else if safe == Some(end) {
                fence = Fence::default();
            }
            let text = &rest[..end];
            let next_line = line + text.matches('\n').count();
            parts.push(Part {
                text,
                start_line: line,
                end_line: next_line - usize::from(text.ends_with('\n')),
            });
            rest = &rest[end..];
            line = next_line;
        }
        parts
    }
}
