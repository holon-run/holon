//! Canonical source references understood by MemoryGet.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeRef {
    AgentMemory {
        topic: String,
        selector: Option<AgentMemorySelector>,
    },
    WorkspaceProfile {
        workspace_id: String,
    },
    Brief {
        id: String,
    },
    Message {
        id: String,
    },
    Turn {
        id: String,
    },
    Episode {
        id: String,
    },
    WorkItem {
        id: String,
    },
    Task {
        id: String,
    },
    ToolExecution {
        id: String,
        batch_item_index: Option<usize>,
        selector: ToolExecutionRefSelector,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMemorySelector {
    pub block: String,
    pub part: Option<usize>,
}

pub fn valid_memory_topic(topic: &str) -> bool {
    let bytes = topic.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && !(bytes.len() >= 7
            && bytes[4] == b'-'
            && bytes[..4]
                .iter()
                .chain(&bytes[5..7])
                .all(u8::is_ascii_digit))
}

fn parse_agent_memory_ref(suffix: &str) -> Result<RuntimeRef, RuntimeRefParseError> {
    let invalid = RuntimeRefParseError {
        validation_error:
            "expected a canonical agent_memory topic and optional section/part selector, not a path",
    };
    let mut fields = suffix.split(':');
    let topic = fields
        .next()
        .filter(|s| valid_memory_topic(s))
        .ok_or_else(|| invalid.clone())?;
    let selector = if let Some(block) = fields.next() {
        let valid_hash = |s: &str| {
            s.len() == 16
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        };
        let section = block
            .strip_prefix("sec_")
            .is_some_and(|id| match id.split_once('_') {
                Some((heading, body)) => valid_hash(heading) && valid_hash(body),
                None => valid_hash(id),
            });
        if !section && !matches!(block, "body" | "preamble") {
            return Err(invalid);
        }
        let part = fields
            .next()
            .map(|field| {
                field
                    .strip_prefix("part_")
                    .filter(|s| !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| invalid.clone())
            })
            .transpose()?;
        if fields.next().is_some() {
            return Err(invalid);
        }
        Some(AgentMemorySelector {
            block: block.into(),
            part,
        })
    } else {
        None
    };
    Ok(RuntimeRef::AgentMemory {
        topic: topic.into(),
        selector,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolExecutionRefSelector {
    Cmd,
    Output(ToolOutputSelector),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOutputSelector {
    Stdout,
    Stderr,
    Output,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeRefParseError {
    validation_error: &'static str,
}

impl RuntimeRefParseError {
    pub fn validation_error(&self) -> &'static str {
        self.validation_error
    }
}

pub const ALLOWED_SOURCE_REF_PREFIXES: &[&str] = &[
    "agent_memory:",
    "workspace_profile:",
    "brief:",
    "message:",
    "turn:",
    "episode:",
    "work_item:",
    "tool_execution:",
    "task:",
];

impl RuntimeRef {
    pub fn parse(source_ref: &str) -> Result<Self, RuntimeRefParseError> {
        if source_ref.chars().any(char::is_whitespace) {
            return Err(RuntimeRefParseError {
                validation_error: "must not contain whitespace",
            });
        }
        let Some((prefix, suffix)) = source_ref.split_once(':') else {
            return Err(RuntimeRefParseError {
                validation_error: "missing source_ref prefix",
            });
        };
        if prefix == "tool_execution" {
            return parse_tool_execution_ref(suffix);
        }
        if prefix == "agent_memory" {
            return parse_agent_memory_ref(suffix);
        }
        if suffix.is_empty() {
            return Err(RuntimeRefParseError {
                validation_error: "missing source_ref identifier",
            });
        }
        let valid_identifier = match prefix {
            "brief" | "message" | "turn" | "episode" | "work_item" | "task" => {
                valid_record_identifier(suffix)
            }
            _ => valid_source_ref_segment(suffix),
        };
        if !valid_identifier {
            return Err(RuntimeRefParseError {
                validation_error:
                    "source_ref identifier must be an opaque id, not a path, URL, or query",
            });
        }
        match prefix {
            "workspace_profile" => Ok(Self::WorkspaceProfile {
                workspace_id: suffix.to_string(),
            }),
            "brief" => Ok(Self::Brief {
                id: suffix.to_string(),
            }),
            "message" => Ok(Self::Message {
                id: suffix.to_string(),
            }),
            "turn" => Ok(Self::Turn {
                id: suffix.to_string(),
            }),
            "episode" => Ok(Self::Episode {
                id: suffix.to_string(),
            }),
            "work_item" => Ok(Self::WorkItem {
                id: suffix.to_string(),
            }),
            "task" => Ok(Self::Task {
                id: suffix.to_string(),
            }),
            _ => Err(RuntimeRefParseError {
                validation_error: "unsupported source_ref prefix",
            }),
        }
    }

    pub fn source_ref(&self) -> String {
        match self {
            Self::AgentMemory { topic, selector } => {
                let mut value = format!("agent_memory:{topic}");
                if let Some(selector) = selector {
                    value.push(':');
                    value.push_str(&selector.block);
                    if let Some(part) = selector.part {
                        value.push_str(&format!(":part_{part}"));
                    }
                }
                value
            }
            Self::WorkspaceProfile { workspace_id } => {
                format!("workspace_profile:{workspace_id}")
            }
            Self::Brief { id } => format!("brief:{id}"),
            Self::Message { id } => format!("message:{id}"),
            Self::Turn { id } => format!("turn:{id}"),
            Self::Episode { id } => format!("episode:{id}"),
            Self::WorkItem { id } => format!("work_item:{id}"),
            Self::Task { id } => format!("task:{id}"),
            Self::ToolExecution {
                id,
                batch_item_index,
                selector,
            } => {
                let selector = selector.as_ref_selector();
                if let Some(index) = batch_item_index {
                    format!("tool_execution:{id}:batch_item:{index}:{selector}")
                } else {
                    format!("tool_execution:{id}:{selector}")
                }
            }
        }
    }
}

impl ToolExecutionRefSelector {
    fn as_ref_selector(self) -> &'static str {
        match self {
            Self::Cmd => "cmd",
            Self::Output(ToolOutputSelector::Stdout) => "stdout",
            Self::Output(ToolOutputSelector::Stderr) => "stderr",
            Self::Output(ToolOutputSelector::Output) => "output",
        }
    }
}

impl ToolOutputSelector {
    pub fn as_ref_selector(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::Output => "output",
        }
    }
}

fn parse_tool_execution_ref(suffix: &str) -> Result<RuntimeRef, RuntimeRefParseError> {
    let parts = suffix.split(':').collect::<Vec<_>>();
    match parts.as_slice() {
        [id, selector] if valid_source_ref_segment(id) => Ok(RuntimeRef::ToolExecution {
            id: (*id).to_string(),
            batch_item_index: None,
            selector: parse_tool_execution_selector(selector)?,
        }),
        [id, "batch_item", index, selector] if valid_source_ref_segment(id) => {
            Ok(RuntimeRef::ToolExecution {
                id: (*id).to_string(),
                batch_item_index: Some(parse_batch_item_index(index)?),
                selector: parse_tool_execution_selector(selector)?,
            })
        }
        _ => Err(RuntimeRefParseError {
            validation_error: "tool_execution source_ref must match tool_execution:<id>:{cmd,stdout,stderr,output} or tool_execution:<id>:batch_item:<index>:{cmd,stdout,stderr,output}",
        }),
    }
}

fn parse_tool_execution_selector(
    selector: &str,
) -> Result<ToolExecutionRefSelector, RuntimeRefParseError> {
    match selector {
        "cmd" => Ok(ToolExecutionRefSelector::Cmd),
        "stdout" => Ok(ToolExecutionRefSelector::Output(ToolOutputSelector::Stdout)),
        "stderr" => Ok(ToolExecutionRefSelector::Output(ToolOutputSelector::Stderr)),
        "output" => Ok(ToolExecutionRefSelector::Output(ToolOutputSelector::Output)),
        _ => Err(RuntimeRefParseError {
            validation_error: "unsupported tool_execution selector",
        }),
    }
}

fn parse_batch_item_index(index: &str) -> Result<usize, RuntimeRefParseError> {
    if index.starts_with('0') {
        return Err(RuntimeRefParseError {
            validation_error: "batch item index must be a one-based integer without leading zeroes",
        });
    }
    index
        .parse::<usize>()
        .ok()
        .filter(|index| *index >= 1)
        .ok_or(RuntimeRefParseError {
            validation_error: "batch item index must be a one-based integer",
        })
}

// Canonical record IDs may themselves contain namespaces (for example
// `turn:agent-message-wait:task_123`). Preserve the complete ID after the
// source-ref namespace; none of these components may denote a path or selector.
fn valid_record_identifier(identifier: &str) -> bool {
    identifier
        .split(':')
        .all(|segment| valid_source_ref_segment(segment) && !matches!(segment, "." | ".."))
}

fn valid_source_ref_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}
