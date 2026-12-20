use std::collections::HashMap;
use std::sync::Mutex;

use crate::object_resolver::ResolvedRuntimeObject;

/// Bounded LRU cache for resolved runtime objects.
/// Keyed by canonical object ref string (e.g. "message:abc123").
pub struct ObjectQueryCache {
    inner: Mutex<CacheInner>,
    capacity: usize,
}

struct CacheInner {
    entries: HashMap<String, CacheEntry>,
    order: Vec<String>, // LRU order: front = oldest, back = newest
}

struct CacheEntry {
    value: ResolvedRuntimeObject,
}

impl ObjectQueryCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(CacheInner {
                entries: HashMap::with_capacity(capacity),
                order: Vec::with_capacity(capacity),
            }),
            capacity,
        }
    }

    pub fn get(&self, key: &str) -> Option<ResolvedRuntimeObject> {
        let mut inner = self.inner.lock().ok()?;
        let cloned = inner.entries.get(key).map(|e| e.value.clone());
        if cloned.is_some() {
            if let Some(pos) = inner.order.iter().position(|k| k.as_str() == key) {
                let _ = inner.order.remove(pos);
            }
            inner.order.push(key.to_string());
            crate::diagnostics::record_object_query_cache_hit();
            cloned
        } else {
            crate::diagnostics::record_object_query_cache_miss();
            None
        }
    }

    pub fn insert(&self, key: String, value: ResolvedRuntimeObject) {
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        if inner.entries.len() >= self.capacity && !inner.entries.contains_key(&key) {
            // Evict oldest
            if let Some(oldest) = inner.order.first().cloned() {
                inner.entries.remove(&oldest);
                inner.order.remove(0);
            }
        }
        if !inner.order.iter().any(|k| k == &key) {
            inner.order.push(key.clone());
        }
        inner.entries.insert(key, CacheEntry { value });
    }

    pub fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.entries.clear();
            inner.order.clear();
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.entries.len()).unwrap_or(0)
    }
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
