//! Instance-level (Domain-shared) plan cache (TiDB `plan_cache_instance.go`, MVB).
//!
//! Held on Domain via `Arc` so sessions sharing a Domain share hits.
//! Exposes a hit counter for tests.

use crate::core::physical_plans::PhysicalPlan;
use crate::core::plan_cache::PlanCacheValue;
use crate::core::plan_cache_lru::{DEFAULT_CAPACITY, LRUPlanCache};
use crate::core::plan_cache_param::ParamTypeSig;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Domain-shared prepared-plan cache.
#[derive(Debug)]
pub struct InstancePlanCache {
    inner: Mutex<LRUPlanCache>,
    hits: AtomicU64,
}

impl InstancePlanCache {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(LRUPlanCache::new(capacity)),
            hits: AtomicU64::new(0),
        }
    }

    /// Look up a plan for `key` valid at `schema_ver` whose parameter types
    /// accept `param_types` (TiDB `lookupPlanCache`). Increments the hit
    /// counter on hit.
    pub fn get(
        &self,
        key: &str,
        schema_ver: i64,
        param_types: &[ParamTypeSig],
    ) -> Option<PhysicalPlan> {
        let mut cache = self.inner.lock().expect("instance plan cache lock");
        let plan = cache
            .pick(key, param_types)
            .and_then(|v| v.plan_if_valid(schema_ver))?;
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(plan)
    }

    /// Layout of the cached plan for `key` (see
    /// [`crate::core::explain::plan_cache_shape`]) when it is still valid at
    /// `schema_ver` and accepts `param_types`. Does not count as a hit: the
    /// caller reports a hit only once it confirms the cached plan can be
    /// rebuilt for the new values.
    pub fn peek_shape(
        &self,
        key: &str,
        schema_ver: i64,
        param_types: &[ParamTypeSig],
    ) -> Option<String> {
        let mut cache = self.inner.lock().expect("instance plan cache lock");
        cache
            .pick(key, param_types)
            .and_then(|v| v.shape_if_valid(schema_ver))
            .map(str::to_string)
    }

    /// Insert or replace the plan for `key`.
    pub fn put(
        &self,
        key: String,
        schema_ver: i64,
        plan: PhysicalPlan,
        param_types: Vec<ParamTypeSig>,
    ) {
        let mut cache = self.inner.lock().expect("instance plan cache lock");
        cache.put(key, PlanCacheValue::new(schema_ver, plan, param_types));
    }

    /// Drop the cached plan for `key` that accepts `param_types`
    /// (TiDB `Delete` of a single plan-cache entry).
    pub fn remove(&self, key: &str, param_types: &[ParamTypeSig]) {
        let mut cache = self.inner.lock().expect("instance plan cache lock");
        cache.remove(key, param_types);
    }

    /// Test / metrics hook: number of successful [`Self::get`] hits.
    pub fn hit_count(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    pub fn clear(&self) {
        self.inner.lock().expect("instance plan cache lock").clear();
    }

    /// Evict every plan cached under a key with `prefix` (one prepared
    /// statement's template, across cost-model suffixes).
    pub fn remove_prefix(&self, prefix: &str) {
        self.inner
            .lock()
            .expect("instance plan cache lock")
            .remove_prefix(prefix);
    }

    pub fn len(&self) -> usize {
        self.inner.lock().expect("instance plan cache lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .expect("instance plan cache lock")
            .is_empty()
    }
}

impl Default for InstancePlanCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::physical_plans::PhysicalPlan;

    #[test]
    fn instance_plan_cache_hit_and_schema_miss() {
        let cache = InstancePlanCache::new();
        let plan = PhysicalPlan::Simple {
            kind: "select".into(),
        };
        let params = [ParamTypeSig::Int { unsigned: false }];
        cache.put("SELECT 1".into(), 1, plan.clone(), params.to_vec());
        assert!(cache.get("SELECT 1", 1, &params).is_some());
        assert_eq!(cache.hit_count(), 1);
        assert!(cache.get("SELECT 1", 2, &params).is_none());
        assert_eq!(cache.hit_count(), 1);
    }

    #[test]
    fn instance_plan_cache_misses_incompatible_param_types() {
        let cache = InstancePlanCache::new();
        let plan = PhysicalPlan::Simple {
            kind: "select".into(),
        };
        cache.put(
            "SELECT 1".into(),
            1,
            plan.clone(),
            vec![ParamTypeSig::Decimal { flen: 57, frac: 0 }],
        );
        // A narrower decimal is compatible (TiDB keeps the cached precision).
        assert!(
            cache
                .peek_shape(
                    "SELECT 1",
                    1,
                    &[ParamTypeSig::Decimal { flen: 21, frac: 0 }]
                )
                .is_some()
        );
        // A string parameter is not (`'1'` must not reuse the decimal entry).
        assert!(
            cache
                .peek_shape("SELECT 1", 1, &[ParamTypeSig::Str])
                .is_none()
        );
    }
}
