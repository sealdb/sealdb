//! Thin LRU wrapper for the plan cache (TiDB `pkg/planner/core/plan_cache_lru.go`, MVB).
//!
//! Capacity eviction only; Domain-shared storage lives in `plan_cache_instance`.
//! One key is a *bucket* (TiDB `planCacheBucket`): it keeps one entry per
//! compatible parameter signature, because the same prepared template can cache
//! different plans for `@p = 1` and `@p = '1'`.

use crate::core::plan_cache::PlanCacheValue;
use crate::core::plan_cache_param::ParamTypeSig;
use std::collections::{HashMap, VecDeque};

/// Default capacity when callers pass 0 (matches TiDB fallback behaviour).
pub const DEFAULT_CAPACITY: usize = 100;

/// Least-recently-used map of restored SQL → bucket of [`PlanCacheValue`].
#[derive(Debug)]
pub struct LRUPlanCache {
    capacity: usize,
    map: HashMap<String, Vec<PlanCacheValue>>,
    order: VecDeque<String>,
}

impl LRUPlanCache {
    pub fn new(capacity: usize) -> Self {
        let capacity = if capacity < 1 {
            DEFAULT_CAPACITY
        } else {
            capacity
        };
        Self {
            capacity,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn get(&mut self, key: &str) -> Option<&PlanCacheValue> {
        if !self.map.contains_key(key) {
            return None;
        }
        self.touch(key);
        self.map.get(key).and_then(|bucket| bucket.first())
    }

    /// The entry of bucket `key` that accepts `param_types` (TiDB
    /// `pickFromBucket`).
    pub fn pick(&mut self, key: &str, param_types: &[ParamTypeSig]) -> Option<&PlanCacheValue> {
        if !self.map.contains_key(key) {
            return None;
        }
        self.touch(key);
        self.map
            .get(key)?
            .iter()
            .find(|value| value.accepts(param_types))
    }

    pub fn put(&mut self, key: String, value: PlanCacheValue) {
        if let Some(bucket) = self.map.get_mut(&key) {
            // TiDB `Put` replaces the compatible entry of the bucket.
            match bucket
                .iter_mut()
                .find(|cached| cached.accepts(&value.param_types))
            {
                Some(cached) => *cached = value,
                None => bucket.push(value),
            }
            self.touch(&key);
            return;
        }
        while self.map.len() >= self.capacity {
            if let Some(evict) = self.order.pop_front() {
                self.map.remove(&evict);
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, vec![value]);
    }

    /// Drop the entry of bucket `key` compatible with `param_types`
    /// (TiDB `Delete` of a single plan-cache entry).
    pub fn remove(&mut self, key: &str, param_types: &[ParamTypeSig]) {
        let Some(bucket) = self.map.get_mut(key) else {
            return;
        };
        let before = bucket.len();
        bucket.retain(|value| !value.accepts(param_types));
        if bucket.len() == before {
            return;
        }
        if bucket.is_empty() {
            self.map.remove(key);
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    /// Drop every entry whose key starts with `prefix` (a prepared template
    /// keys its plan with the template plus a cost-model suffix).
    pub fn remove_prefix(&mut self, prefix: &str) {
        let removed: Vec<String> = self
            .map
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        for key in removed {
            self.map.remove(&key);
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn touch(&mut self, key: &str) {
        if let Some(pos) = self.order.iter().position(|k| *k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.to_string());
    }
}

impl Default for LRUPlanCache {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY)
    }
}
