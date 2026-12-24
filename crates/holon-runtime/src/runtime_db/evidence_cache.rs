//! Non-authoritative, rebuildable, version-addressed body cache for Phase 1
//! `InputEvidence` read preparation (`rfc-versioned-kv-context-cache`).
//!
//! Safety invariants:
//! - Canonical SQLite rows remain the sole source of truth. Any cache miss,
//!   disabled budget, oversized entry, or internal fault falls back cleanly to
//!   SQLite without failing the caller or poisoning committed transitions.
//! - Only `PRAGMA query_only = ON` reader transactions may consult or populate
//!   this cache so uncommitted writer state or `SAVEPOINT` rollbacks can never
//!   enter RAM.
//! - Sharding is keyed by `(agent_id, family, record_id)` (independent of
//!   incarnation and body version), so single-record eviction touches exactly
//!   one shard while anti-resurrection generation tombstones prevent concurrent
//!   readers on older WAL snapshots from re-inserting deleted/pruned bodies.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::runtime::resident_input_evidence::{
    InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
    QualifiedInputEvidence,
};

/// Conservative Phase 1 host-wide default target (128 MiB), tunable via
/// `HOLON_EVIDENCE_CACHE_BYTES` (`0` disables caching).
pub(crate) const DEFAULT_EVIDENCE_CACHE_BYTES: usize = 128 * 1024 * 1024;
/// Single-entry admission ceiling (1 MiB) so an oversized outlier payload does
/// not evict thousands of normal turn/transcript/tool-projection entries.
pub(crate) const DEFAULT_MAX_ENTRY_BYTES: usize = 1024 * 1024;

const SHARD_COUNT: usize = 64;
const ENTRY_OVERHEAD_BYTES: usize = 128;
const MAX_TOMBSTONES_PER_SHARD: usize = 4096;

/// Exact per-family body version vector. Must cover every column or joined
/// revision surface that can alter the decoded canonical record or its
/// `QualifiedInputEvidence` metadata.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum EvidenceBodyVersion {
    /// `Message`, `Transcript`, `ToolExecution`: canonical revision + content hash
    /// + normalized sequence/timestamp/linkage columns.
    Hashed {
        input_evidence_revision: u64,
        content_hash: String,
        sequence: Option<u64>,
        created_at: String,
        transcript_turn_id: Option<String>,
    },
    /// `Brief`: canonical revision + event-ledger sequence marker + content hash.
    Brief {
        input_evidence_revision: u64,
        created_event_seq_marker: String,
        content_hash: String,
        created_at: String,
    },
    /// `Turn`: combines `turn_records.input_evidence_revision` with
    /// `conversation_turn_revisions` (`summary_revision`, `detail_revision`,
    /// `result_settled`) and redaction/terminal headers so partial turn
    /// redaction or storage-level turn settlement always invalidates stale
    /// cached payloads.
    Turn {
        input_evidence_revision: u64,
        summary_revision: u64,
        detail_revision: u64,
        result_settled: bool,
        turn_index: Option<u64>,
        created_at: String,
        owner_kind: Option<String>,
        owner_id: Option<String>,
        terminal_kind: Option<String>,
        completed_at: Option<String>,
        content_deleted_at: Option<String>,
    },
    /// `Attempt`: canonical revision + composite lifecycle/generation/outcome marker.
    Attempt {
        input_evidence_revision: u64,
        revision_marker: String,
    },
    /// `Outcome`: canonical revision + owning attempt marker.
    Outcome {
        input_evidence_revision: u64,
        attempt_id_marker: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct VersionedEvidenceKey {
    pub agent_id: String,
    pub identity_incarnation: u64,
    pub family: Family,
    pub record_id: String,
    pub version: EvidenceBodyVersion,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedEvidenceEntry {
    pub qualified: Arc<QualifiedInputEvidence>,
    /// Raw `payload_json.len()` (or `0` for `ToolExecution`), preserved so
    /// `prepare_attribution` family byte counters match cold SQLite loads.
    pub payload_bytes: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EvidenceCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub puts: u64,
    pub write_failures: u64,
    pub bypassed_oversized: u64,
    pub stale_drops: u64,
    pub evictions_lru: u64,
    pub evictions_explicit: u64,
    pub clear_fallbacks: u64,
    pub resident_entries: usize,
    pub resident_bytes: usize,
}

struct LruNode {
    key: VersionedEvidenceKey,
    value: CachedEvidenceEntry,
    charge_bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

#[derive(Default)]
struct EvidenceCacheShard {
    index: HashMap<VersionedEvidenceKey, usize>,
    nodes: Vec<Option<LruNode>>,
    free_slots: Vec<usize>,
    lru_head: Option<usize>,
    lru_tail: Option<usize>,
    used_bytes: usize,
    /// Readers that started before `floor_gen` cannot insert into this shard.
    floor_gen: u64,
    agent_tombstones: HashMap<String, u64>,
    scope_tombstones: HashMap<(String, u64), u64>,
    record_tombstones: HashMap<(String, Family, String), u64>,
}

impl EvidenceCacheShard {
    fn clear_entries(&mut self, floor_gen: u64) -> usize {
        let removed = self.index.len();
        self.index.clear();
        self.nodes.clear();
        self.free_slots.clear();
        self.lru_head = None;
        self.lru_tail = None;
        self.used_bytes = 0;
        let max_existing = self
            .agent_tombstones
            .values()
            .chain(self.scope_tombstones.values())
            .chain(self.record_tombstones.values())
            .copied()
            .max()
            .unwrap_or(0);
        self.floor_gen = self.floor_gen.max(floor_gen).max(max_existing);
        self.agent_tombstones.clear();
        self.scope_tombstones.clear();
        self.record_tombstones.clear();
        removed
    }

    fn detach(&mut self, idx: usize) {
        let (prev, next) = match self.nodes[idx].as_ref() {
            Some(node) => (node.prev, node.next),
            None => return,
        };
        if let Some(p) = prev {
            if let Some(p_node) = self.nodes[p].as_mut() {
                p_node.next = next;
            }
        } else {
            self.lru_head = next;
        }
        if let Some(n) = next {
            if let Some(n_node) = self.nodes[n].as_mut() {
                n_node.prev = prev;
            }
        } else {
            self.lru_tail = prev;
        }
        if let Some(node) = self.nodes[idx].as_mut() {
            node.prev = None;
            node.next = None;
        }
    }

    fn attach_front(&mut self, idx: usize) {
        let old_head = self.lru_head;
        if let Some(node) = self.nodes[idx].as_mut() {
            node.prev = None;
            node.next = old_head;
        }
        if let Some(h) = old_head {
            if let Some(h_node) = self.nodes[h].as_mut() {
                h_node.prev = Some(idx);
            }
        } else {
            self.lru_tail = Some(idx);
        }
        self.lru_head = Some(idx);
    }

    fn remove_idx(&mut self, idx: usize) -> Option<LruNode> {
        self.detach(idx);
        let removed = self.nodes[idx].take()?;
        self.used_bytes = self.used_bytes.saturating_sub(removed.charge_bytes);
        self.index.remove(&removed.key);
        self.free_slots.push(idx);
        Some(removed)
    }

    fn get(&mut self, key: &VersionedEvidenceKey) -> Option<CachedEvidenceEntry> {
        let idx = *self.index.get(key)?;
        if self.lru_head != Some(idx) {
            self.detach(idx);
            self.attach_front(idx);
        }
        self.nodes[idx].as_ref().map(|node| node.value.clone())
    }

    fn is_stale_for_insert(&self, key: &VersionedEvidenceKey, read_gen: u64) -> bool {
        if read_gen < self.floor_gen {
            return true;
        }
        if self
            .agent_tombstones
            .get(&key.agent_id)
            .is_some_and(|&gen| gen > read_gen)
        {
            return true;
        }
        if self
            .scope_tombstones
            .get(&(key.agent_id.clone(), key.identity_incarnation))
            .is_some_and(|&gen| gen > read_gen)
        {
            return true;
        }
        if self
            .record_tombstones
            .get(&(key.agent_id.clone(), key.family, key.record_id.clone()))
            .is_some_and(|&gen| gen > read_gen)
        {
            return true;
        }
        false
    }

    fn put(
        &mut self,
        key: VersionedEvidenceKey,
        value: CachedEvidenceEntry,
        charge_bytes: usize,
        shard_max_bytes: usize,
        read_gen: u64,
    ) -> Result<u64, PutReject> {
        if self.is_stale_for_insert(&key, read_gen) {
            return Err(PutReject::Stale);
        }
        if charge_bytes > shard_max_bytes {
            return Err(PutReject::Oversized);
        }
        if let Some(&existing_idx) = self.index.get(&key) {
            self.remove_idx(existing_idx);
        }
        let mut lru_evicted = 0u64;
        while self.used_bytes.saturating_add(charge_bytes) > shard_max_bytes {
            let Some(tail_idx) = self.lru_tail else {
                break;
            };
            self.remove_idx(tail_idx);
            lru_evicted += 1;
        }
        let node = LruNode {
            key: key.clone(),
            value,
            charge_bytes,
            prev: None,
            next: None,
        };
        let idx = if let Some(slot) = self.free_slots.pop() {
            self.nodes[slot] = Some(node);
            slot
        } else {
            let slot = self.nodes.len();
            self.nodes.push(Some(node));
            slot
        };
        self.index.insert(key, idx);
        self.used_bytes = self.used_bytes.saturating_add(charge_bytes);
        self.attach_front(idx);
        Ok(lru_evicted)
    }

    fn evict_matching(&mut self, mut predicate: impl FnMut(&VersionedEvidenceKey) -> bool) -> u64 {
        let to_remove: Vec<usize> = self
            .index
            .iter()
            .filter_map(|(key, &idx)| predicate(key).then_some(idx))
            .collect();
        let count = to_remove.len() as u64;
        for idx in to_remove {
            self.remove_idx(idx);
        }
        count
    }

    fn record_agent_tombstone(&mut self, agent_id: &str, gen: u64) {
        if self.agent_tombstones.len() >= MAX_TOMBSTONES_PER_SHARD
            && !self.agent_tombstones.contains_key(agent_id)
        {
            let max_existing = self.agent_tombstones.values().copied().max().unwrap_or(0);
            self.floor_gen = self.floor_gen.max(gen).max(max_existing);
            self.agent_tombstones.clear();
        }
        self.agent_tombstones
            .entry(agent_id.to_owned())
            .and_modify(|existing| *existing = (*existing).max(gen))
            .or_insert(gen);
    }

    fn record_scope_tombstone(&mut self, agent_id: &str, incarnation: u64, gen: u64) {
        let key = (agent_id.to_owned(), incarnation);
        if self.scope_tombstones.len() >= MAX_TOMBSTONES_PER_SHARD
            && !self.scope_tombstones.contains_key(&key)
        {
            let max_existing = self.scope_tombstones.values().copied().max().unwrap_or(0);
            self.floor_gen = self.floor_gen.max(gen).max(max_existing);
            self.scope_tombstones.clear();
        }
        self.scope_tombstones
            .entry(key)
            .and_modify(|existing| *existing = (*existing).max(gen))
            .or_insert(gen);
    }

    fn record_record_tombstone(
        &mut self,
        agent_id: &str,
        family: Family,
        record_id: &str,
        gen: u64,
    ) {
        let key = (agent_id.to_owned(), family, record_id.to_owned());
        if self.record_tombstones.len() >= MAX_TOMBSTONES_PER_SHARD
            && !self.record_tombstones.contains_key(&key)
        {
            let max_existing = self.record_tombstones.values().copied().max().unwrap_or(0);
            self.floor_gen = self.floor_gen.max(gen).max(max_existing);
            self.record_tombstones.clear();
        }
        self.record_tombstones
            .entry(key)
            .and_modify(|existing| *existing = (*existing).max(gen))
            .or_insert(gen);
    }
}

enum PutReject {
    Stale,
    Oversized,
}

pub(crate) struct VersionedEvidenceCache {
    max_bytes: usize,
    max_entry_bytes: usize,
    shard_max_bytes: usize,
    shards: Box<[Mutex<EvidenceCacheShard>]>,
    /// Per-agent monotonic write/invalidation sequence, active regardless of
    /// `max_bytes` so same-owner incremental `CoverageMiss` loads can detect
    /// any out-of-band canonical write, prune, or turn redaction in O(1).
    agent_write_seqs: Box<[Mutex<HashMap<String, u64>>]>,
    generation: AtomicU64,
    global_clear_gen: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    puts: AtomicU64,
    write_failures: AtomicU64,
    bypassed_oversized: AtomicU64,
    stale_drops: AtomicU64,
    evictions_lru: AtomicU64,
    evictions_explicit: AtomicU64,
    clear_fallbacks: AtomicU64,
    fail_puts_for_tests: AtomicBool,
    force_evict_fallback_for_tests: AtomicBool,
}

impl Default for VersionedEvidenceCache {
    fn default() -> Self {
        Self::from_env()
    }
}

impl VersionedEvidenceCache {
    pub(crate) fn from_env() -> Self {
        let max_bytes = std::env::var("HOLON_EVIDENCE_CACHE_BYTES")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_EVIDENCE_CACHE_BYTES);
        Self::with_limits(max_bytes, DEFAULT_MAX_ENTRY_BYTES)
    }

    pub(crate) fn with_limits(max_bytes: usize, max_entry_bytes: usize) -> Self {
        let shard_max_bytes = if max_bytes == 0 {
            0
        } else {
            (max_bytes / SHARD_COUNT).max(1)
        };
        let shards = (0..SHARD_COUNT)
            .map(|_| Mutex::new(EvidenceCacheShard::default()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let agent_write_seqs = (0..SHARD_COUNT)
            .map(|_| Mutex::new(HashMap::new()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            max_bytes,
            max_entry_bytes,
            shard_max_bytes,
            shards,
            agent_write_seqs,
            generation: AtomicU64::new(1),
            global_clear_gen: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            puts: AtomicU64::new(0),
            write_failures: AtomicU64::new(0),
            bypassed_oversized: AtomicU64::new(0),
            stale_drops: AtomicU64::new(0),
            evictions_lru: AtomicU64::new(0),
            evictions_explicit: AtomicU64::new(0),
            clear_fallbacks: AtomicU64::new(0),
            fail_puts_for_tests: AtomicBool::new(false),
            force_evict_fallback_for_tests: AtomicBool::new(false),
        }
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.max_bytes > 0 && self.max_entry_bytes > 0
    }

    pub(crate) fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn shard_index_for(agent_id: &str, family: Family, record_id: &str) -> usize {
        let mut hasher = DefaultHasher::new();
        agent_id.hash(&mut hasher);
        family.as_str().hash(&mut hasher);
        record_id.hash(&mut hasher);
        (hasher.finish() as usize) % SHARD_COUNT
    }

    fn agent_shard_index_for(agent_id: &str) -> usize {
        let mut hasher = DefaultHasher::new();
        agent_id.hash(&mut hasher);
        (hasher.finish() as usize) % SHARD_COUNT
    }

    /// Current `(global_clear_gen, agent_write_seq)` fence for `agent_id`.
    pub(crate) fn agent_write_seq(&self, agent_id: &str) -> (u64, u64) {
        let clear_gen = self.global_clear_gen.load(Ordering::Acquire);
        let idx = Self::agent_shard_index_for(agent_id);
        let seq = self.agent_write_seqs[idx]
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(agent_id)
            .copied()
            .unwrap_or(0);
        (clear_gen, seq)
    }

    /// Advances `agent_id`'s write/invalidation sequence by 1, returning
    /// `((clear_gen, prev_seq), (clear_gen, next_seq))`.
    pub(crate) fn bump_agent_write_seq(&self, agent_id: &str) -> ((u64, u64), (u64, u64)) {
        let clear_gen = self.global_clear_gen.load(Ordering::Acquire);
        let idx = Self::agent_shard_index_for(agent_id);
        let mut map = self.agent_write_seqs[idx]
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let entry = map.entry(agent_id.to_owned()).or_insert(0);
        let prev = *entry;
        let next = prev.saturating_add(1);
        *entry = next;
        ((clear_gen, prev), (clear_gen, next))
    }

    pub(crate) fn get(&self, key: &VersionedEvidenceKey) -> Option<CachedEvidenceEntry> {
        if !self.is_enabled() {
            return None;
        }
        let shard_idx = Self::shard_index_for(&key.agent_id, key.family, &key.record_id);
        let Ok(mut shard) = self.shards[shard_idx].lock() else {
            // Poisoned shard degrades cleanly to a cache miss (SQLite fallback).
            return None;
        };
        match shard.get(key) {
            Some(entry) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(entry)
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Best-effort, infallible insertion. Never surfaces errors to callers.
    pub(crate) fn put_if_uninvalidated(
        &self,
        key: VersionedEvidenceKey,
        entry: CachedEvidenceEntry,
        read_gen: u64,
    ) {
        if !self.is_enabled() {
            return;
        }
        if self.fail_puts_for_tests.load(Ordering::Relaxed) {
            self.write_failures.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if read_gen < self.global_clear_gen.load(Ordering::Acquire) {
            self.stale_drops.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let raw_bytes = entry.qualified.resident_bytes;
        if raw_bytes > self.max_entry_bytes {
            self.bypassed_oversized.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let charge_bytes = raw_bytes.saturating_add(ENTRY_OVERHEAD_BYTES);
        let shard_idx = Self::shard_index_for(&key.agent_id, key.family, &key.record_id);
        let Ok(mut shard) = self.shards[shard_idx].lock() else {
            self.write_failures.fetch_add(1, Ordering::Relaxed);
            return;
        };
        match shard.put(key, entry, charge_bytes, self.shard_max_bytes, read_gen) {
            Ok(lru_evicted) => {
                self.puts.fetch_add(1, Ordering::Relaxed);
                if lru_evicted > 0 {
                    self.evictions_lru.fetch_add(lru_evicted, Ordering::Relaxed);
                }
            }
            Err(PutReject::Stale) => {
                self.stale_drops.fetch_add(1, Ordering::Relaxed);
            }
            Err(PutReject::Oversized) => {
                self.bypassed_oversized.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Evict all cached versions/incarnations of one `(agent_id, family, record_id)`.
    pub(crate) fn evict_record(&self, agent_id: &str, family: Family, record_id: &str) {
        let _ = self.bump_agent_write_seq(agent_id);
        if self.force_evict_fallback_for_tests.load(Ordering::Relaxed) {
            self.clear_all();
            return;
        }
        let gen = self.next_generation();
        let shard_idx = Self::shard_index_for(agent_id, family, record_id);
        match self.shards[shard_idx].lock() {
            Ok(mut shard) => {
                let removed = shard.evict_matching(|k| {
                    k.agent_id == agent_id && k.family == family && k.record_id == record_id
                });
                shard.record_record_tombstone(agent_id, family, record_id, gen);
                if removed > 0 {
                    self.evictions_explicit
                        .fetch_add(removed, Ordering::Relaxed);
                }
            }
            Err(_) => {
                self.clear_all();
            }
        }
    }

    /// Evict a batch of scoped keys (e.g. retention pruning).
    pub(crate) fn evict_scoped_keys(&self, scope: &InputEvidenceScope, keys: &[Key]) {
        if keys.is_empty() {
            return;
        }
        for key in keys {
            self.evict_record(&scope.agent_id, key.family, &key.id);
        }
    }

    /// Evict all cached entries for one `(agent_id, identity_incarnation)` scope.
    pub(crate) fn evict_scope(&self, agent_id: &str, identity_incarnation: u64) {
        let _ = self.bump_agent_write_seq(agent_id);
        if self.force_evict_fallback_for_tests.load(Ordering::Relaxed) {
            self.clear_all();
            return;
        }
        let gen = self.next_generation();
        let mut removed_total = 0u64;
        for shard_mutex in self.shards.iter() {
            match shard_mutex.lock() {
                Ok(mut shard) => {
                    removed_total += shard.evict_matching(|k| {
                        k.agent_id == agent_id && k.identity_incarnation == identity_incarnation
                    });
                    shard.record_scope_tombstone(agent_id, identity_incarnation, gen);
                }
                Err(_) => {
                    self.clear_all();
                    return;
                }
            }
        }
        if removed_total > 0 {
            self.evictions_explicit
                .fetch_add(removed_total, Ordering::Relaxed);
        }
    }

    /// Evict all cached entries across all incarnations of `agent_id` (used on
    /// turn content deletion and agent deletion).
    pub(crate) fn evict_agent(&self, agent_id: &str) {
        let _ = self.bump_agent_write_seq(agent_id);
        if self.force_evict_fallback_for_tests.load(Ordering::Relaxed) {
            self.clear_all();
            return;
        }
        let gen = self.next_generation();
        let mut removed_total = 0u64;
        for shard_mutex in self.shards.iter() {
            match shard_mutex.lock() {
                Ok(mut shard) => {
                    removed_total += shard.evict_matching(|k| k.agent_id == agent_id);
                    shard.record_agent_tombstone(agent_id, gen);
                }
                Err(_) => {
                    self.clear_all();
                    return;
                }
            }
        }
        if removed_total > 0 {
            self.evictions_explicit
                .fetch_add(removed_total, Ordering::Relaxed);
        }
    }

    /// Unconditional full-cache reset fallback. Recovers even poisoned shards so
    /// deleted content can never linger in process memory.
    pub(crate) fn clear_all(&self) {
        let gen = self.next_generation();
        self.global_clear_gen.fetch_max(gen, Ordering::AcqRel);
        self.clear_fallbacks.fetch_add(1, Ordering::Relaxed);
        let mut removed_total = 0u64;
        for shard_mutex in self.shards.iter() {
            let mut shard = shard_mutex
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            removed_total += shard.clear_entries(gen) as u64;
        }
        if removed_total > 0 {
            self.evictions_explicit
                .fetch_add(removed_total, Ordering::Relaxed);
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn stats(&self) -> EvidenceCacheStats {
        let mut resident_entries = 0usize;
        let mut resident_bytes = 0usize;
        for shard_mutex in self.shards.iter() {
            if let Ok(shard) = shard_mutex.lock() {
                resident_entries += shard.index.len();
                resident_bytes += shard.used_bytes;
            }
        }
        EvidenceCacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            puts: self.puts.load(Ordering::Relaxed),
            write_failures: self.write_failures.load(Ordering::Relaxed),
            bypassed_oversized: self.bypassed_oversized.load(Ordering::Relaxed),
            stale_drops: self.stale_drops.load(Ordering::Relaxed),
            evictions_lru: self.evictions_lru.load(Ordering::Relaxed),
            evictions_explicit: self.evictions_explicit.load(Ordering::Relaxed),
            clear_fallbacks: self.clear_fallbacks.load(Ordering::Relaxed),
            resident_entries,
            resident_bytes,
        }
    }

    #[cfg(test)]
    pub(crate) fn contains_any_for_record(
        &self,
        agent_id: &str,
        family: Family,
        record_id: &str,
    ) -> bool {
        let shard_idx = Self::shard_index_for(agent_id, family, record_id);
        let shard = self.shards[shard_idx]
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        shard
            .index
            .keys()
            .any(|k| k.agent_id == agent_id && k.family == family && k.record_id == record_id)
    }

    #[cfg(test)]
    pub(crate) fn contains_any_for_agent(&self, agent_id: &str) -> bool {
        self.shards.iter().any(|shard_mutex| {
            let shard = shard_mutex.lock().unwrap_or_else(|p| p.into_inner());
            shard.index.keys().any(|k| k.agent_id == agent_id)
        })
    }

    #[cfg(test)]
    pub(crate) fn set_fail_puts_for_tests(&self, fail: bool) {
        self.fail_puts_for_tests.store(fail, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn set_force_evict_fallback_for_tests(&self, force: bool) {
        self.force_evict_fallback_for_tests
            .store(force, Ordering::Relaxed);
    }
}

/// Snapshot-bound cache context captured strictly BEFORE a reader connection
/// begins its SQLite transaction (`connection.is_autocommit() == true`).
///
/// Capturing `read_gen` prior to `BEGIN DEFERRED` (before SQLite can establish
/// any WAL read-mark / snapshot on `connection`) enforces the causal ordering
/// `R_gen < R_snapshot < W_commit < W_evict`: if a reader's WAL snapshot
/// predates a committed deletion, redaction, or retention pass, its `read_gen`
/// is strictly less than the writer's post-commit `tombstone_gen`, preventing
/// stale snapshot bodies from ever re-entering `VersionedEvidenceCache`.
#[derive(Clone)]
pub(crate) struct ActiveEvidenceCacheContext {
    pub(crate) cache: Arc<VersionedEvidenceCache>,
    pub(crate) read_gen: u64,
    conn_addr: usize,
}

thread_local! {
    static ACTIVE_EVIDENCE_CACHE: RefCell<Option<ActiveEvidenceCacheContext>> =
        const { RefCell::new(None) };
    static ACTIVE_DB_CACHE: RefCell<Option<Arc<VersionedEvidenceCache>>> =
        const { RefCell::new(None) };
    static PENDING_TX_WRITE_SEQS: RefCell<HashMap<String, ((u64, u64), (u64, u64))>> =
        RefCell::new(HashMap::new());
}

pub(crate) struct ActiveDbCacheGuard {
    previous: Option<Arc<VersionedEvidenceCache>>,
    previous_pending: HashMap<String, ((u64, u64), (u64, u64))>,
}

impl Drop for ActiveDbCacheGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        let previous_pending = std::mem::take(&mut self.previous_pending);
        ACTIVE_DB_CACHE.with(|slot| {
            *slot.borrow_mut() = previous;
        });
        PENDING_TX_WRITE_SEQS.with(|slot| {
            *slot.borrow_mut() = previous_pending;
        });
    }
}

pub(crate) fn enter_db_cache_scope(cache: &Arc<VersionedEvidenceCache>) -> ActiveDbCacheGuard {
    let previous = ACTIVE_DB_CACHE
        .with(|slot| std::mem::replace(&mut *slot.borrow_mut(), Some(Arc::clone(cache))));
    let previous_pending =
        PENDING_TX_WRITE_SEQS.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
    ActiveDbCacheGuard {
        previous,
        previous_pending,
    }
}

pub(crate) fn active_db_cache() -> Option<Arc<VersionedEvidenceCache>> {
    ACTIVE_DB_CACHE.with(|slot| slot.borrow().clone())
}

/// Bumps `agent_id`'s write sequence on the active `RuntimeDb` cache (when one
/// is bound to this thread) and coalesces multiple writes within the same
/// transaction into `(first_prev_seq, latest_next_seq)`.
pub(crate) fn record_tx_agent_write(agent_id: &str) {
    let Some(cache) = active_db_cache() else {
        return;
    };
    let (prev, next) = cache.bump_agent_write_seq(agent_id);
    PENDING_TX_WRITE_SEQS.with(|slot| {
        let mut map = slot.borrow_mut();
        map.entry(agent_id.to_owned())
            .and_modify(|existing| existing.1 = next)
            .or_insert((prev, next));
    });
}

pub(crate) fn take_tx_write_seq_advance(agent_id: &str) -> Option<((u64, u64), (u64, u64))> {
    PENDING_TX_WRITE_SEQS.with(|slot| slot.borrow_mut().remove(agent_id))
}

pub(crate) struct ActiveEvidenceCacheGuard {
    previous: Option<ActiveEvidenceCacheContext>,
    _db_guard: Option<ActiveDbCacheGuard>,
}

impl Drop for ActiveEvidenceCacheGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        ACTIVE_EVIDENCE_CACHE.with(|slot| {
            *slot.borrow_mut() = previous;
        });
    }
}

pub(crate) fn enter_active_cache_before_tx(
    cache: &Arc<VersionedEvidenceCache>,
    connection: &rusqlite::Connection,
) -> ActiveEvidenceCacheGuard {
    let db_guard = enter_db_cache_scope(cache);
    let next = if cache.is_enabled() && connection.is_autocommit() {
        let read_gen = cache.current_generation();
        Some(ActiveEvidenceCacheContext {
            cache: Arc::clone(cache),
            read_gen,
            conn_addr: (connection as *const rusqlite::Connection) as usize,
        })
    } else {
        None
    };
    let previous =
        ACTIVE_EVIDENCE_CACHE.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), next));
    ActiveEvidenceCacheGuard {
        previous,
        _db_guard: Some(db_guard),
    }
}

/// Temporarily disables active cache consultation/population for finite,
/// non-retained one-shot reads whose `Arc<QualifiedInputEvidence>` allocations
/// must drop strictly with their caller-owned handle.
pub(crate) fn suspend_active_cache() -> ActiveEvidenceCacheGuard {
    let previous = ACTIVE_EVIDENCE_CACHE.with(|slot| slot.borrow_mut().take());
    ActiveEvidenceCacheGuard {
        previous,
        _db_guard: None,
    }
}

/// Returns the active snapshot-bound `RuntimeDb` cache context ONLY when `tx`
/// is an open transaction on the exact `PRAGMA query_only = ON` connection for
/// which `read_gen` was captured before `BEGIN`.
pub(crate) fn active_cache_for_query_only_tx(
    tx: &rusqlite::Transaction<'_>,
) -> Option<ActiveEvidenceCacheContext> {
    let ctx = ACTIVE_EVIDENCE_CACHE.with(|slot| slot.borrow().clone())?;
    if !ctx.cache.is_enabled() {
        return None;
    }
    let tx_conn: &rusqlite::Connection = tx;
    if (tx_conn as *const rusqlite::Connection) as usize != ctx.conn_addr || tx_conn.is_autocommit()
    {
        return None;
    }
    let is_query_only = tx
        .pragma_query_value(None, "query_only", |row| row.get::<_, bool>(0))
        .unwrap_or(false);
    is_query_only.then_some(ctx)
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
#[path = "evidence_cache_tests.rs"]
mod tests;
