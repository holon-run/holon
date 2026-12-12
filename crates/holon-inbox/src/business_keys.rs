const MAX_KEY_BYTES: usize = 512;

/// Optional business identities validated at intake. These are not delivery
/// IDs or credentials. Pass keys from the trusted event plugin, not its payload.
#[derive(Debug, Clone, Copy, Default)]
pub struct BusinessKeys<'a> {
    entity: Option<&'a str>,
    operation: Option<&'a str>,
}

impl<'a> BusinessKeys<'a> {
    /// Invalid keys degrade independently, except an operation always needs
    /// its own valid, byte-identical entity prefix.
    pub fn from_plugin(entity: Option<&'a str>, operation: Option<&'a str>) -> Self {
        let entity = entity.filter(|key| valid_key(key, false));
        let operation = operation.filter(|key| {
            entity.is_some_and(|entity| {
                key.strip_prefix(entity)
                    .is_some_and(|suffix| suffix.starts_with(':'))
                    && valid_key(key, true)
            })
        });
        Self { entity, operation }
    }

    pub fn entity(self) -> Option<&'a str> {
        self.entity
    }

    pub fn operation(self) -> Option<&'a str> {
        self.operation
    }
}

/// Exact filter for one of the two independently indexed key kinds.
#[derive(Debug, Clone, Copy)]
pub enum BusinessKey<'a> {
    Entity(&'a str),
    Operation(&'a str),
}

impl BusinessKey<'_> {
    pub(crate) fn is_valid(self) -> bool {
        match self {
            Self::Entity(key) => valid_key(key, false),
            Self::Operation(key) => valid_key(key, true),
        }
    }
}

fn valid_key(key: &str, operation: bool) -> bool {
    if key.len() > MAX_KEY_BYTES {
        return false;
    }
    let segments: Vec<_> = key.split(':').collect();
    if segments.len() != if operation { 8 } else { 6 } || segments[0] != "v1" {
        return false;
    }
    let Some(decoded) = segments[1..]
        .iter()
        .map(|part| decode_segment(part))
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    if let [provider, instance, scope, kind, id, ..] = decoded.as_slice() {
        if provider == "github" {
            return github_instance(instance)
                && positive_decimal(scope)
                && (!matches!(kind.as_str(), "pr" | "review_comment" | "workflow_run")
                    || positive_decimal(id));
        }
    }
    true
}

fn positive_decimal(value: &str) -> bool {
    value.starts_with(|c| matches!(c, '1'..='9')) && value.bytes().all(|c| c.is_ascii_digit())
}

fn github_instance(instance: &str) -> bool {
    let (host, valid_port) = instance
        .rsplit_once(':')
        .map_or((instance, true), |(host, port)| {
            (
                host,
                positive_decimal(port) && port.parse::<u16>().is_ok_and(|n| n != 443),
            )
        });
    valid_port
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

fn hex(byte: u8) -> Option<u8> {
    Some(match byte {
        b'0'..=b'9' => byte - b'0',
        b'A'..=b'F' => byte - b'A' + 10,
        _ => return None,
    })
}

fn decode_segment(segment: &str) -> Option<String> {
    if segment.is_empty() {
        return None;
    }
    let mut bytes = segment.bytes();
    let mut decoded = Vec::with_capacity(segment.len());
    while let Some(byte) = bytes.next() {
        if unreserved(byte) {
            decoded.push(byte);
        } else if byte == b'%' {
            let value = hex(bytes.next()?)? * 16 + hex(bytes.next()?)?;
            if unreserved(value) {
                return None;
            }
            decoded.push(value);
        } else {
            return None;
        }
    }
    // A decoded escape is ambiguous/double-encoded. A standalone literal
    // percent remains valid.
    if decoded
        .windows(3)
        .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
    {
        return None;
    }
    let decoded = String::from_utf8(decoded).ok()?;
    (!decoded.chars().any(char::is_control)).then_some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_plugin_keys_degrade_without_discarding_a_valid_entity() {
        let entity = "v1:github:github.com:42:pr:7";
        let operation = "v1:github:github.com:42:pr:7:opened:1";
        for invalid in [
            "v2:github:github.com:42:pr:7",
            "v1:github:GitHub.com:42:pr:7",
            "v1:github:github.com%3A443:42:pr:7",
            "v1:github:github.com:042:pr:7",
            "v1:github:github.com:42:pr:07",
            "v1:telegram:telegram.org:bot-9%3achat-100:message:21",
            "v1:telegram:telegram.org:bot-9%253Achat-100:message:21",
            "v1:telegram:telegram.org:chat-%00:message:21",
            "v1:telegram:telegram.org:chat-%FF:message:21",
            "v1:telegram:telegram.org::message:21",
            "v1:telegram:telegram.org:chat-%41:message:21",
        ] {
            let keys = BusinessKeys::from_plugin(Some(invalid), Some(operation));
            assert_eq!(keys.entity(), None, "{invalid}");
            assert_eq!(keys.operation(), None, "{invalid}");
        }
        for invalid in [
            "v1:github:github.com:42:pr:70:opened:1",
            "v1:github:github.com:42:pr:7:edited:",
        ] {
            let keys = BusinessKeys::from_plugin(Some(entity), Some(invalid));
            assert_eq!(keys.entity(), Some(entity), "{invalid}");
            assert_eq!(keys.operation(), None, "{invalid}");
        }
        assert_eq!(
            BusinessKeys::from_plugin(Some(entity), Some(operation)).operation(),
            Some(operation)
        );
        assert_eq!(
            BusinessKeys::from_plugin(None, Some(operation)).operation(),
            None
        );
    }

    #[test]
    fn lengths_apply_independently_to_canonical_encoded_bytes() {
        let entity = "v1:orders:demo:store-1:order:%C3%A9%25%3A";
        let prefix = format!("{entity}:updated:");
        let at_limit = format!("{prefix}{}", "x".repeat(512 - prefix.len()));
        assert_eq!(
            BusinessKeys::from_plugin(Some(entity), Some(&at_limit)).operation(),
            Some(at_limit.as_str())
        );
        let over_limit = format!("{at_limit}x");
        let keys = BusinessKeys::from_plugin(Some(entity), Some(&over_limit));
        assert_eq!(keys.entity(), Some(entity));
        assert_eq!(keys.operation(), None);
    }
}
