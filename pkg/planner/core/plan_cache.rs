//! Cached prepared-plan entry (TiDB `plan_cache.go` `PlanCacheValue`, MVB).

use crate::core::physical_plans::PhysicalPlan;
use crate::core::plan_cache_param::ParamTypeSig;

#[derive(Debug)]
pub struct PlanCacheValue {
    pub schema_ver: i64,
    pub plan: PhysicalPlan,
    /// Operator-tree layout of `plan` without values (see
    /// [`crate::core::explain::plan_cache_shape`]). A later EXECUTE that builds
    /// a plan with a different layout cannot reuse this cached plan.
    pub shape: String,
    /// `FieldType`s of the parameters this entry was built for. One cache key
    /// (bucket) holds one entry per compatible parameter signature, like TiDB's
    /// `pickFromBucket` (`checkTypesCompatibility4PC`).
    pub param_types: Vec<ParamTypeSig>,
}

impl PlanCacheValue {
    pub fn new(schema_ver: i64, plan: PhysicalPlan, param_types: Vec<ParamTypeSig>) -> Self {
        let shape = crate::core::explain::plan_cache_shape(&plan);
        Self {
            schema_ver,
            plan,
            shape,
            param_types,
        }
    }

    /// Returns the plan when `schema_ver` still matches.
    pub fn plan_if_valid(&self, schema_ver: i64) -> Option<PhysicalPlan> {
        if self.schema_ver == schema_ver {
            Some(self.plan.clone())
        } else {
            None
        }
    }

    /// Returns the plan's shape when `schema_ver` still matches.
    pub fn shape_if_valid(&self, schema_ver: i64) -> Option<&str> {
        (self.schema_ver == schema_ver).then_some(self.shape.as_str())
    }

    /// Whether this entry can answer parameters of `incoming` types.
    pub fn accepts(&self, incoming: &[ParamTypeSig]) -> bool {
        ParamTypeSig::all_compatible(&self.param_types, incoming)
    }
}
