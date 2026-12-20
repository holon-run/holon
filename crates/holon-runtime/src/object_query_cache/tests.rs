use super::*;
use crate::types::{
    AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
};

fn sample_message() -> ResolvedRuntimeObject {
    let msg = MessageEnvelope::new(
        "agent-a",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "test".into(),
        },
    );
    ResolvedRuntimeObject::Message(msg)
}

#[test]
fn cache_hit_returns_inserted_value() {
    let cache = ObjectQueryCache::new(10);
    let obj = sample_message();
    cache.insert("message:abc".to_string(), obj.clone());
    let result = cache.get("message:abc");
    assert_eq!(result, Some(obj));
    assert_eq!(cache.len(), 1);
}

#[test]
fn cache_miss_returns_none() {
    let cache = ObjectQueryCache::new(10);
    assert!(cache.get("message:missing").is_none());
}

#[test]
fn cache_evicts_oldest_when_full() {
    let cache = ObjectQueryCache::new(2);
    cache.insert("a".to_string(), sample_message());
    cache.insert("b".to_string(), sample_message());
    cache.insert("c".to_string(), sample_message());
    // "a" should be evicted
    assert!(cache.get("a").is_none());
    assert!(cache.get("b").is_some());
    assert!(cache.get("c").is_some());
}

#[test]
fn cache_lru_promotes_on_access() {
    let cache = ObjectQueryCache::new(2);
    cache.insert("a".to_string(), sample_message());
    cache.insert("b".to_string(), sample_message());
    // Access "a" to promote it
    let _ = cache.get("a");
    // Now insert "c" - "b" should be evicted (oldest after promotion)
    cache.insert("c".to_string(), sample_message());
    assert!(cache.get("a").is_some());
    assert!(cache.get("b").is_none());
    assert!(cache.get("c").is_some());
}

#[test]
fn cache_clear_removes_all_entries() {
    let cache = ObjectQueryCache::new(10);
    cache.insert("a".to_string(), sample_message());
    cache.insert("b".to_string(), sample_message());
    assert_eq!(cache.len(), 2);
    cache.clear();
    assert_eq!(cache.len(), 0);
    assert!(cache.get("a").is_none());
}

#[test]
fn cache_insert_overwrites_existing_key() {
    let cache = ObjectQueryCache::new(10);
    let obj1 = sample_message();
    cache.insert("key".to_string(), obj1.clone());
    let obj2 = sample_message();
    cache.insert("key".to_string(), obj2.clone());
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.get("key"), Some(obj2));
}
