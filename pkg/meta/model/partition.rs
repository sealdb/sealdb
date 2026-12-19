use super::table::TableInfo;
use crate::model::job::{STATE_PUBLIC, SchemaState};
use sealdb_errno::{ERR_NO_PARTITION_FOR_GIVEN_VALUE, Error, Result};
use sealdb_parser::ast::expressions::{BinaryOpExpr, ExprNode, ValueExpr};
use sealdb_parser::model::CIStr;
use sealdb_parser::opcode::Op;
use sealdb_types::Datum;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// TiDB `model.PartitionType` core cases for .
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PartitionType {
    Range,
    Hash,
    List,
    Key,
}

/// Scalar inside a LIST / LIST COLUMNS value row.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "t", content = "v")]
pub enum ListLiteral {
    Null,
    Number(String),
    String(String),
}

/// One `VALUES IN` entry (`DEFAULT` or a value row).
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "t", content = "v")]
pub enum ListInEntry {
    Default,
    Row(Vec<ListLiteral>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PartitionDefinition {
    pub id: i64,
    pub name: CIStr,
    /// RANGE bound as a decimal string, or `MAXVALUE`. Empty for HASH/KEY.
    #[serde(rename = "less_than", default)]
    pub less_than: Vec<String>,
    /// LIST / LIST COLUMNS `VALUES IN` entries. Empty for RANGE/HASH/KEY.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub in_values: Vec<ListInEntry>,
    /// `PARTITION p DEFAULT` shorthand (SHOW CREATE prints bare `DEFAULT`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub list_default: bool,
    /// TiDB placement attributes (`ALTER TABLE … PARTITION p ATTRIBUTES`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<(String, String)>,
    /// Optional partition comment (`COMMENT '…'`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// Optional `PLACEMENT POLICY=` name for this partition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_policy: Option<String>,
}

impl PartitionDefinition {
    pub fn new(id: i64, name: impl Into<String>, less_than: Vec<String>) -> Self {
        Self {
            id,
            name: CIStr::new(name),
            less_than,
            in_values: Vec::new(),
            list_default: false,
            attributes: Vec::new(),
            comment: String::new(),
            placement_policy: None,
        }
    }

    pub fn with_comment(mut self, comment: impl Into<String>) -> Self {
        self.comment = comment.into();
        self
    }

    pub fn with_placement_policy(mut self, policy: Option<String>) -> Self {
        self.placement_policy = policy;
        self
    }

    pub fn with_in_values(mut self, values: Vec<ListInEntry>) -> Self {
        self.in_values = values;
        self
    }

    pub fn with_list_default(mut self, list_default: bool) -> Self {
        self.list_default = list_default;
        self
    }

    pub fn has_list_default(&self) -> bool {
        self.in_values
            .iter()
            .any(|e| matches!(e, ListInEntry::Default))
    }

    pub fn is_maxvalue(&self) -> bool {
        self.less_than
            .first()
            .is_some_and(|v| v.eq_ignore_ascii_case("MAXVALUE"))
    }

    pub fn bound(&self) -> Option<i64> {
        if self.is_maxvalue() {
            return None;
        }
        self.less_than.first()?.parse().ok()
    }
}

/// TiDB `model.PartitionInfo` core fields used by .
/// Completeness wave: nested subpartition storage, reorg states.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PartitionInfo {
    #[serde(rename = "type")]
    pub tp: PartitionType,
    pub expr: String,
    pub columns: Vec<CIStr>,
    pub enable: bool,
    pub definitions: Vec<PartitionDefinition>,
    #[serde(default)]
    pub num: u64,
    /// HASH/KEY partitions declared with `PARTITIONS n` (SHOW CREATE prints the
    /// `PARTITIONS n` shorthand instead of the partition definitions).
    #[serde(default)]
    pub uniform: bool,
    /// `RANGE COLUMNS(...)` / `LIST COLUMNS(...)` form (SHOW CREATE prints
    /// `RANGE COLUMNS(...)` instead of `RANGE (...)`).
    #[serde(default)]
    pub range_columns: bool,
    /// Partition-key column uses a case-insensitive collation
    /// (`utf8mb4_general_ci`, …): range bounds, LIST literals, and pruning
    /// compare strings through the collation sort key, not raw bytes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub collation_ci: bool,
    /// Collation name of each `PARTITION BY KEY(...)` column. TiDB feeds the
    /// collation sort key (`collator.Key`, trailing spaces trimmed, GBK sort
    /// keys) into the CRC-32 that picks the partition.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_collations: Vec<Option<String>>,
    /// TiDB RANGE INTERVAL step text (empty when not an INTERVAL table).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub interval_expr: String,
    /// INTERVAL table was created with MAXVALUE PARTITION.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interval_maxvalue: bool,
    pub state: SchemaState,
}

impl PartitionInfo {
    pub fn new(
        tp: PartitionType,
        column: impl Into<String>,
        defs: Vec<PartitionDefinition>,
    ) -> Self {
        let column = column.into();
        let num = defs.len() as u64;
        Self {
            tp,
            expr: column.clone(),
            columns: vec![CIStr::new(column)],
            enable: true,
            definitions: defs,
            num,
            uniform: false,
            range_columns: false,
            collation_ci: false,
            key_collations: Vec::new(),
            interval_expr: String::new(),
            interval_maxvalue: false,
            state: STATE_PUBLIC,
        }
    }

    pub fn with_columns(mut self, columns: Vec<String>) -> Self {
        if !columns.is_empty() {
            self.expr = columns.join(",");
            self.columns = columns.into_iter().map(CIStr::new).collect();
        }
        self
    }

    /// Scalar expression partition key (HASH/RANGE/LIST); clears `columns`.
    pub fn with_expr_key(mut self, expr: impl Into<String>) -> Self {
        self.expr = expr.into();
        self.columns.clear();
        self
    }

    /// True when locate must evaluate `expr` instead of reading a column.
    pub fn is_expr_key(&self) -> bool {
        self.columns.is_empty() && !self.expr.is_empty()
    }

    pub fn column(&self) -> &str {
        self.columns
            .first()
            .map(|c| c.o())
            .unwrap_or(self.expr.as_str())
    }

    pub fn physical_ids(&self) -> Vec<i64> {
        self.definitions.iter().map(|d| d.id).collect()
    }

    pub fn locate(&self, value: &Datum) -> Result<i64> {
        match self.tp {
            PartitionType::Range => self.locate_range(value),
            PartitionType::Hash => self.locate_hash(value),
            PartitionType::Key => self.locate_key(value),
            PartitionType::List => self.locate_list(value),
        }
    }

    fn locate_range(&self, value: &Datum) -> Result<i64> {
        if matches!(value, Datum::Null) {
            return self
                .definitions
                .first()
                .map(|d| d.id)
                .ok_or_else(no_partition);
        }
        for def in &self.definitions {
            if def.is_maxvalue() {
                return Ok(def.id);
            }
            let Some(bound) = def.less_than.first() else {
                return Err(no_partition());
            };
            if compare_bound(value, bound, self.collation_ci) == Some(Ordering::Less) {
                return Ok(def.id);
            }
        }
        if self.range_columns {
            Err(no_partition())
        } else {
            Err(no_partition_value(value))
        }
    }

    fn locate_hash(&self, value: &Datum) -> Result<i64> {
        if self.definitions.is_empty() {
            return Err(no_partition());
        }
        if matches!(value, Datum::Null) {
            return Ok(self.definitions[0].id);
        }
        // TiDB / MySQL HASH: `value % partitions`, then `abs` the signed
        // remainder, so negatives mirror on the first partitions
        // (`a = -1` with 4 partitions lands in p1). UNSIGNED values hash
        // through their signed bit pattern, matching TiDB.
        let v = match value {
            Datum::I64(v) => *v,
            Datum::Year(v) => *v,
            Datum::U64(v) => *v as i64,
            Datum::Bit(bytes) => bit_bytes_to_u64(bytes) as i64,
            // TiDB converts any other key kind to LONG first
            // (`ConvertTo(TypeLong)`), so a DECIMAL or FLOAT key hashes as
            // its integer part instead of being rejected.
            other => match other.as_i64() {
                Ok(v) => v,
                Err(_) => return Err(no_partition()),
            },
        };
        let n = self.definitions.len() as i64;
        let idx = (v % n).unsigned_abs();
        Ok(self.definitions[idx as usize].id)
    }

    /// TiDB `KEY` partitioning: CRC-32/IEEE over the collation sort key of the
    /// value's text form, then `% partitions`. Distinct from HASH (modulo of
    /// the raw value), so `9223372036854775807` and `9223372036854775808`
    /// both land in `p2` of five.
    fn locate_key(&self, value: &Datum) -> Result<i64> {
        if self.definitions.is_empty() {
            return Err(no_partition());
        }
        let mode = self
            .key_collations
            .first()
            .and_then(|c| c.as_deref())
            .map(sealdb_util::collate::CollateMode::from_name);
        let idx = super::key_hash::key_partition_index(value, self.definitions.len(), mode)
            .ok_or_else(no_partition)?;
        Ok(self.definitions[idx].id)
    }

    /// Multi-column `PARTITION BY KEY (c1, c2, …)`: CRC-32 over the
    /// concatenated per-column keys (same layout as single-column KEY).
    fn locate_key_columns(&self, values: &[Datum]) -> Result<i64> {
        if self.definitions.is_empty() {
            return Err(no_partition());
        }
        let modes: Vec<Option<sealdb_util::collate::CollateMode>> = self
            .key_collations
            .iter()
            .map(|c| {
                c.as_deref()
                    .map(sealdb_util::collate::CollateMode::from_name)
            })
            .collect();
        let idx =
            super::key_hash::key_partition_index_multi(values, self.definitions.len(), &modes)
                .ok_or_else(no_partition)?;
        Ok(self.definitions[idx].id)
    }

    /// Lexicographic RANGE COLUMNS compare: the first bound the row is strictly
    /// less than (MAXVALUE is +inf) is the partition.
    pub fn locate_tuple(&self, values: &[Datum]) -> Result<i64> {
        if self.columns.len() <= 1 {
            // TiDB wording: a single key column reports the offending value,
            // except for the COLUMNS forms (`RANGE COLUMNS(a)` /
            // `LIST COLUMNS(a)`), which say `from column_list`.
            return match self.locate(values.first().unwrap_or(&Datum::Null)) {
                Ok(id) => Ok(id),
                Err(e) if self.tp == PartitionType::Range || !self.range_columns => Err(e),
                Err(_) => Err(no_partition()),
            };
        }
        // LIST COLUMNS rows match the declared literal rows (a `DEFAULT`
        // partition catches the rest); they are not ordered range bounds.
        if self.tp == PartitionType::List {
            return self.locate_list_row(values);
        }
        for def in &self.definitions {
            if tuple_less(values, &def.less_than, self.collation_ci) {
                return Ok(def.id);
            }
        }
        Err(no_partition())
    }

    fn locate_list(&self, value: &Datum) -> Result<i64> {
        // LIST partitions accept only the declared values; `NULL` matches an
        // explicit `NULL` list entry (TiDB `VALUES IN (…, NULL)`). Unmatched
        // values fall through to a `DEFAULT` partition when present.
        let row = match list_row_from_datum(value) {
            Some(row) => row,
            None => return Err(no_partition_value(value)),
        };
        if let Some(def) = self.definitions.iter().find(|def| {
            def.in_values
                .iter()
                .any(|e| matches!(e, ListInEntry::Row(r) if list_row_matches(r, &row, self.collation_ci)))
        }) {
            return Ok(def.id);
        }
        if let Some(def) = self.definitions.iter().find(|def| def.has_list_default()) {
            return Ok(def.id);
        }
        Err(no_partition_value(value))
    }

    /// Locate a LIST COLUMNS row (one Datum per key column).
    pub fn locate_list_row(&self, values: &[Datum]) -> Result<i64> {
        let row: Vec<ListLiteral> = values
            .iter()
            .map(|v| list_literal_from_datum(v).ok_or_else(no_partition))
            .collect::<Result<Vec<_>>>()?;
        if let Some(def) = self.definitions.iter().find(|def| {
            def.in_values
                .iter()
                .any(|e| matches!(e, ListInEntry::Row(r) if list_row_matches(r, &row, self.collation_ci)))
        }) {
            return Ok(def.id);
        }
        if let Some(def) = self.definitions.iter().find(|def| def.has_list_default()) {
            return Ok(def.id);
        }
        Err(no_partition())
    }

    pub fn prune(&self, selection: Option<&ExprNode>) -> Vec<i64> {
        match selection {
            None => self.physical_ids(),
            Some(expr) => self.prune_expr(expr).unwrap_or_else(|| self.physical_ids()),
        }
    }
    /// Multi-column `PARTITION BY KEY (a, b)`: pin the partition only when the
    /// predicate is a point over every key column, mirroring TiDB's
    /// `getUsedKeyPartitions` (ranger keeps only full-length point ranges and
    /// falls back to `FullRange` otherwise).
    fn prune_key_multi_column(&self, expr: &ExprNode) -> Option<Vec<i64>> {
        if self.definitions.is_empty() {
            return Some(Vec::new());
        }
        let mut values: Vec<Option<Datum>> = vec![None; self.columns.len()];
        let mut conflict = false;
        self.collect_key_points(expr, &mut values, &mut conflict);
        if conflict {
            return Some(Vec::new());
        }
        if values.iter().any(Option::is_none) {
            return Some(self.physical_ids());
        }
        let vals: Vec<Datum> = values.into_iter().flatten().collect();
        self.locate_key_columns(&vals).ok().map(|id| vec![id])
    }

    /// Multi-column `LIST COLUMNS` pruning for column predicates (`col = v`,
    /// `col IN (…)`, `col IS NULL` and their conjunction). A declared partition
    /// is kept when at least one of its tuples satisfies every constrained
    /// column; the DEFAULT partition is always kept because its row values are
    /// not enumerable. Unsupported predicates return `None` (fall back to all).
    fn prune_list_columns_multi(&self, expr: &ExprNode) -> Option<Vec<i64>> {
        let n = self.columns.len();
        let mut constraints: Vec<Option<Vec<ListLiteral>>> = vec![None; n];
        if !collect_list_column_constraints(self, expr, &mut constraints) {
            return None;
        }
        if constraints.iter().all(Option::is_none) {
            return None;
        }
        let mut ids = Vec::new();
        for def in &self.definitions {
            if def.has_list_default() {
                ids.push(def.id);
                continue;
            }
            let matched = def.in_values.iter().any(|entry| {
                let ListInEntry::Row(row) = entry else {
                    return false;
                };
                if row.len() != n {
                    return false;
                }
                constraints.iter().enumerate().all(|(i, allowed)| {
                    let Some(allowed) = allowed else {
                        return true;
                    };
                    allowed
                        .iter()
                        .any(|value| list_literal_eq(&row[i], value, self.collation_ci))
                })
            });
            if matched {
                ids.push(def.id);
            }
        }
        Some(ids)
    }

    /// Gather `col = const` / `col IS NULL` facts for the multi-column KEY
    /// pruning above. Conjuncts that do not pin a key column (ranges, `OR`,
    /// unrelated columns) leave it unset, which widens pruning to all
    /// partitions — never narrows it.
    fn collect_key_points(
        &self,
        expr: &ExprNode,
        values: &mut [Option<Datum>],
        conflict: &mut bool,
    ) {
        match expr {
            ExprNode::Binary(bin) if bin.op == Op::LogicAnd => {
                self.collect_key_points(&bin.left, values, conflict);
                self.collect_key_points(&bin.right, values, conflict);
            }
            ExprNode::IsNull(isnull) if !isnull.not => {
                if let Some(idx) = self.key_column_index(&isnull.expr) {
                    if values[idx]
                        .as_ref()
                        .is_some_and(|v| !matches!(v, Datum::Null))
                    {
                        *conflict = true;
                    }
                    values[idx] = Some(Datum::Null);
                }
            }
            ExprNode::Binary(bin) if bin.op == Op::Eq => {
                let (col, value) = match (as_column(&bin.left), const_datum(&bin.right)) {
                    (Some(col), Some(value)) => (col, value),
                    _ => match (const_datum(&bin.left), as_column(&bin.right)) {
                        (Some(value), Some(col)) => (col, value),
                        _ => return,
                    },
                };
                if let Some(idx) = self.key_column_index_by_name(col) {
                    if values[idx].as_ref().is_some_and(|v| *v != value) {
                        *conflict = true;
                    }
                    values[idx] = Some(value);
                }
            }
            _ => {}
        }
    }

    /// Index of `expr`'s column among this partition's KEY columns.
    fn key_column_index(&self, expr: &ExprNode) -> Option<usize> {
        self.key_column_index_by_name(as_column(expr)?)
    }

    fn key_column_index_by_name(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.o().eq_ignore_ascii_case(name))
    }

    fn prune_expr(&self, expr: &ExprNode) -> Option<Vec<i64>> {
        // Multi-column `PARTITION BY KEY (a, b)`: the hash covers the whole
        // tuple, so TiDB pins a partition only when the predicate is a point
        // over *every* key column (`col2 = 2 AND col3 IS NULL`); any prefix
        // alone is the full range (`partition:all`). Pruning on the first
        // column would read the wrong partition.
        if self.tp == PartitionType::Key && self.columns.len() > 1 {
            return self.prune_key_multi_column(expr);
        }
        // Multi-column `LIST COLUMNS`: individual column predicates cannot be
        // mapped to a single partition, but a partition whose declared tuples
        // can never satisfy the constraints is excluded; DEFAULT always stays
        // (its tuples are unknown).
        if self.tp == PartitionType::List && self.columns.len() > 1 {
            return Some(self.prune_list_columns_multi(expr).unwrap_or_else(|| self.physical_ids()));
        }
        // Folded boolean constants from predicate simplification.
        if let ExprNode::Value(_) = expr {
            return match const_datum(expr)? {
                Datum::I64(1) => Some(self.physical_ids()),
                Datum::I64(0) => Some(Vec::new()),
                _ => None,
            };
        }
        // `col IS NULL`: TiDB routes NULL to the declared NULL entry of a LIST
        // partition, otherwise to the first partition (range NULL sorts lowest;
        // hash(NULL) is 0).
        if let ExprNode::IsNull(isnull) = expr {
            if isnull.not {
                return None;
            }
            let col = as_column(&isnull.expr)?;
            if !col.eq_ignore_ascii_case(self.column()) {
                return None;
            }
            return self.locate(&Datum::Null).ok().map(|id| vec![id]);
        }
        // `col NOT IN (v1, v2, …)` / `NOT (col IN (…))` on LIST: keep partitions
        // that still declare a value outside the excluded set (and DEFAULT).
        if let ExprNode::InList(list) = expr
            && list.not
            && self.tp == PartitionType::List
        {
            let col = as_column(&list.expr)?;
            if !col.eq_ignore_ascii_case(self.column()) {
                return None;
            }
            let excluded: Vec<Datum> = list.list.iter().filter_map(const_datum).collect();
            if excluded.len() != list.list.len() {
                return None;
            }
            return Some(self.prune_list_not_in(&excluded));
        }
        if let ExprNode::Unary(unary) = expr
            && unary.op == Op::Not
            && let ExprNode::InList(list) = unary.expr.as_ref()
            && !list.not
            && self.tp == PartitionType::List
        {
            let col = as_column(&list.expr)?;
            if !col.eq_ignore_ascii_case(self.column()) {
                return None;
            }
            let excluded: Vec<Datum> = list.list.iter().filter_map(const_datum).collect();
            if excluded.len() != list.list.len() {
                return None;
            }
            return Some(self.prune_list_not_in(&excluded));
        }
        // `col IN (v1, v2, …)` prunes to the union of the per-value partitions.
        if let ExprNode::InList(list) = expr
            && !list.not
        {
            let col = as_column(&list.expr)?;
            // Multi-column RANGE COLUMNS: only a leading-key IN can prune, and
            // each value is a prefix equality (not a scalar first-bound point).
            if self.range_columns && self.tp == PartitionType::Range && self.columns.len() > 1 {
                let idx = self
                    .columns
                    .iter()
                    .position(|c| c.o().eq_ignore_ascii_case(col))?;
                if idx != 0 {
                    return None;
                }
                let mut ids = Vec::new();
                for item in &list.list {
                    let value = in_list_item_datum(item, self.collation_ci)?;
                    let point = ExprNode::Binary(BinaryOpExpr {
                        op: Op::Eq,
                        left: list.expr.clone(),
                        right: Box::new(ExprNode::Value(ValueExpr { datum: value })),
                        single_cnf_item: false,
                    });
                    if let Some(part) = self.prune_expr(&point) {
                        ids = union(&ids, &part);
                    } else {
                        return None;
                    }
                }
                return Some(ids);
            }
            // Only the partition key column may drive pruning; an unrelated
            // column (`id IN (…)` under a different key) pins nothing.
            if !col.eq_ignore_ascii_case(self.column()) {
                return None;
            }
            let mut ids = Vec::new();
            for item in &list.list {
                let value = in_list_item_datum(item, self.collation_ci)?;
                ids = union(&ids, &self.prune_point(&value));
            }
            return Some(ids);
        }
        // TiDB rewrites `k BETWEEN lo AND hi` into `k >= lo AND k <= hi`
        // before pruning; `NOT BETWEEN` pins nothing.
        if let ExprNode::Between(b) = expr {
            if b.not {
                return None;
            }
            let ge = ExprNode::Binary(BinaryOpExpr {
                op: Op::Ge,
                left: b.expr.clone(),
                right: b.low.clone(),
                single_cnf_item: false,
            });
            let le = ExprNode::Binary(BinaryOpExpr {
                op: Op::Le,
                left: b.expr.clone(),
                right: b.high.clone(),
                single_cnf_item: false,
            });
            let both = ExprNode::Binary(BinaryOpExpr {
                op: Op::LogicAnd,
                left: Box::new(ge),
                right: Box::new(le),
                single_cnf_item: false,
            });
            return self.prune_expr(&both);
        }
        let ExprNode::Binary(bin) = expr else {
            return None;
        };
        match bin.op {
            Op::LogicAnd => {
                if matches!(self.tp, PartitionType::List)
                    && let Some(ids) = self.prune_list_conjunction_range(expr)
                {
                    return Some(ids);
                }
                if let Some(ids) = self.hash_conjunction_range(expr) {
                    return Some(ids);
                }
                // Multi-column RANGE COLUMNS: intersecting per-column prune
                // results is wrong (`a = 10` ∩ `c <= "Wow"` drops p2). Prune
                // the conjunction as a tuple box against each [L, U) slab.
                if self.range_columns && self.tp == PartitionType::Range && self.columns.len() > 1 {
                    if let Some(ids) = self.prune_range_columns_conjunction(expr) {
                        return Some(ids);
                    }
                    // `a IN (…)` ∧ `b IN (…)` (and point eqs / IS NULL) needs
                    // the cartesian product of leading key points — intersecting
                    // the per-column partition sets over-prunes.
                    if let Some(ids) = self.prune_range_columns_point_product(expr) {
                        return Some(ids);
                    }
                }
                let left = self.prune_expr(&bin.left);
                let right = self.prune_expr(&bin.right);
                match (left, right) {
                    (Some(l), Some(r)) => Some(intersect(&l, &r)),
                    (Some(l), None) => Some(l),
                    (None, Some(r)) => Some(r),
                    (None, None) => None,
                }
            }
            Op::LogicOr => {
                let left = self.prune_expr(&bin.left)?;
                let right = self.prune_expr(&bin.right)?;
                Some(union(&left, &right))
            }
            Op::Eq | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                self.prune_cmp(bin.op, &bin.left, &bin.right)
            }
            _ => None,
        }
    }

    /// TiDB `getUsedHashPartitions`: when a conjunctive integer range spans
    /// fewer values than there are partitions, enumerate every value in the
    /// range and collect the hash targets (`a >= 4 and a <= 5` → p0,p1).
    fn hash_conjunction_range(&self, expr: &ExprNode) -> Option<Vec<i64>> {
        if !matches!(self.tp, PartitionType::Hash | PartitionType::Key) {
            return None;
        }
        let mut low: Option<(i128, bool)> = None;
        let mut high: Option<(i128, bool)> = None;
        collect_cmp_bounds(expr, self.column(), &mut low, &mut high)?;
        let (lo, lo_inc) = low?;
        let (hi, hi_inc) = high?;
        let n = self.definitions.len() as i128;
        let pos_low = if lo_inc { lo } else { lo.saturating_add(1) };
        let pos_high = if hi_inc { hi } else { hi.saturating_sub(1) };
        if pos_high < pos_low {
            return Some(Vec::new());
        }
        let range_scalar = pos_high - pos_low;
        if range_scalar >= n {
            return None;
        }
        let mut out = Vec::new();
        for offset in 0..=range_scalar {
            let raw = pos_low + offset;
            let datum = if raw > i64::MAX as i128 {
                // UNSIGNED range above `i64::MAX` (`bigint unsigned` BETWEEN).
                Datum::U64(u64::try_from(raw).ok()?)
            } else {
                Datum::I64(raw as i64)
            };
            let Ok(id) = self.locate(&datum) else {
                return None;
            };
            if !out.contains(&id) {
                out.push(id);
            }
        }
        Some(out)
    }

    /// Multi-column `RANGE COLUMNS` AND prune, mirroring TiDB's ranger
    /// attachment: consume leading equalities, then at most one trailing
    /// range on the next key column; later conjuncts do not tighten further.
    fn prune_range_columns_conjunction(&self, expr: &ExprNode) -> Option<Vec<i64>> {
        let n = self.columns.len();
        let mut eqs: Vec<Option<Datum>> = vec![None; n];
        let mut lows: Vec<Option<(Datum, bool)>> = vec![None; n];
        let mut highs: Vec<Option<(Datum, bool)>> = vec![None; n];
        let mut conflict = false;
        if !collect_range_columns_and(
            expr,
            &self.columns,
            &mut eqs,
            &mut lows,
            &mut highs,
            &mut conflict,
            self.collation_ci,
        ) {
            return None;
        }
        if conflict {
            return Some(Vec::new());
        }

        let mut prefix: Vec<Datum> = Vec::new();
        let mut active: Option<usize> = None;
        for i in 0..n {
            if let Some(v) = eqs[i].clone() {
                if let Some((lo, lo_inc)) = &lows[i] {
                    match datum_ordering(&v, lo, self.collation_ci) {
                        Some(Ordering::Less) => return Some(Vec::new()),
                        Some(Ordering::Equal) if !*lo_inc => return Some(Vec::new()),
                        None => return None,
                        _ => {}
                    }
                }
                if let Some((hi, hi_inc)) = &highs[i] {
                    match datum_ordering(&v, hi, self.collation_ci) {
                        Some(Ordering::Greater) => return Some(Vec::new()),
                        Some(Ordering::Equal) if !*hi_inc => return Some(Vec::new()),
                        None => return None,
                        _ => {}
                    }
                }
                prefix.push(v);
                continue;
            }
            if lows[i].is_some() || highs[i].is_some() {
                active = Some(i);
            }
            break;
        }

        if prefix.is_empty() && active.is_none() {
            return None;
        }

        let (next_low, next_high) = match active {
            Some(i) => (lows[i].clone(), highs[i].clone()),
            None => (None, None),
        };
        // Contradictory range on the active column (`a > 2 AND a < 1`).
        if let (Some((lo, lo_inc)), Some((hi, hi_inc))) = (&next_low, &next_high) {
            match datum_ordering(lo, hi, self.collation_ci) {
                Some(Ordering::Greater) => return Some(Vec::new()),
                Some(Ordering::Equal) if !(*lo_inc && *hi_inc) => return Some(Vec::new()),
                None => return None,
                _ => {}
            }
        }
        // Equalities alone on a proper prefix (e.g. `a = 0 AND c = "Wow"`)
        // leave the trailing key columns unconstrained.
        let (q_lo, lo_inc, q_hi, hi_inc) =
            make_range_columns_query(&prefix, n, next_low, next_high);

        let mut out = Vec::new();
        let mut part_lo: Option<&[String]> = None;
        for def in &self.definitions {
            let part_hi = def.less_than.as_slice();
            if range_columns_query_overlaps(
                part_lo,
                part_hi,
                &q_lo,
                lo_inc,
                &q_hi,
                hi_inc,
                self.collation_ci,
            ) {
                out.push(def.id);
            }
            part_lo = Some(part_hi);
        }
        Some(out)
    }

    /// Leading-key point product for `a IN (…) AND b IN (…)` / eq / IS NULL.
    /// Returns `None` when the AND is not a pure point-product (ranges, OR of
    /// non-points, gaps in the prefix).
    fn prune_range_columns_point_product(&self, expr: &ExprNode) -> Option<Vec<i64>> {
        let n = self.columns.len();
        let mut points: Vec<Option<Vec<Datum>>> = vec![None; n];
        if !collect_range_columns_points(expr, &self.columns, &mut points) {
            return None;
        }
        // Contiguous leading columns with at least one point each.
        let mut depth = 0;
        while depth < n {
            match &points[depth] {
                Some(vals) if !vals.is_empty() => depth += 1,
                _ => break,
            }
        }
        if depth == 0 {
            return None;
        }
        // Build the cartesian product iteratively.
        let mut rows: Vec<Vec<Datum>> = vec![Vec::new()];
        for col in 0..depth {
            let vals = points[col].as_ref()?;
            let mut next = Vec::with_capacity(rows.len() * vals.len());
            for prefix in &rows {
                for v in vals {
                    let mut row = prefix.clone();
                    row.push(v.clone());
                    next.push(row);
                }
            }
            rows = next;
        }
        let mut ids = Vec::new();
        for row in rows {
            let (q_lo, lo_inc, q_hi, hi_inc) = make_range_columns_query(&row, n, None, None);
            let mut part_lo: Option<&[String]> = None;
            for def in &self.definitions {
                let part_hi = def.less_than.as_slice();
                if range_columns_query_overlaps(
                    part_lo,
                    part_hi,
                    &q_lo,
                    lo_inc,
                    &q_hi,
                    hi_inc,
                    self.collation_ci,
                ) {
                    if !ids.contains(&def.id) {
                        ids.push(def.id);
                    }
                }
                part_lo = Some(part_hi);
            }
        }
        Some(ids)
    }

    fn prune_cmp(&self, op: Op, left: &ExprNode, right: &ExprNode) -> Option<Vec<i64>> {
        // `COLLATE` on the literal changes the comparison collation. TiDB can
        // only keep pruning equality when the value can be located in the
        // partition bounds: a `*_ci` literal is order-compatible with `*_ci`
        // bounds, and every literal is compatible with `*_bin` bounds, but a
        // `*_ci` literal cannot be binary-searched over binary bounds.
        let (left, left_ci) = unwrap_explicit_collate(left);
        let (right, right_ci) = unwrap_explicit_collate(right);
        if let Some(explicit_ci) = left_ci.or(right_ci)
            && (op != Op::Eq || (explicit_ci && !self.collation_ci))
        {
            return None;
        }
        let (col, value, flipped) = match (as_column(left), const_datum(right)) {
            (Some(col), Some(datum)) => (col, datum, false),
            _ => match (const_datum(left), as_column(right)) {
                (Some(datum), Some(col)) => (col, datum, true),
                _ => return None,
            },
        };
        // Multi-column RANGE COLUMNS: a lone predicate on a non-leading key
        // cannot prune (`c = ""` → all); a leading-column predicate still
        // needs the tuple-range path so `a = 10` keeps both p2 and p3.
        if self.range_columns && self.tp == PartitionType::Range && self.columns.len() > 1 {
            let idx = self
                .columns
                .iter()
                .position(|c| c.o().eq_ignore_ascii_case(col))?;
            let op = if flipped { flip_cmp(op)? } else { op };
            let mut eqs: Vec<Option<Datum>> = vec![None; self.columns.len()];
            let mut lows: Vec<Option<(Datum, bool)>> = vec![None; self.columns.len()];
            let mut highs: Vec<Option<(Datum, bool)>> = vec![None; self.columns.len()];
            match op {
                Op::Eq | Op::NullSafeEq => eqs[idx] = Some(value),
                Op::Ge => lows[idx] = Some((value, true)),
                Op::Gt => lows[idx] = Some((value, false)),
                Op::Le => highs[idx] = Some((value, true)),
                Op::Lt => highs[idx] = Some((value, false)),
                _ => return None,
            }
            if idx > 0 && eqs[0].is_none() && lows[0].is_none() && highs[0].is_none() {
                // No leading-column constraint → cannot prune.
                return None;
            }
            let mut prefix = Vec::new();
            let mut active = None;
            for i in 0..self.columns.len() {
                if let Some(v) = eqs[i].clone() {
                    prefix.push(v);
                    continue;
                }
                if lows[i].is_some() || highs[i].is_some() {
                    active = Some(i);
                }
                break;
            }
            let (next_low, next_high) = match active {
                Some(i) => (lows[i].clone(), highs[i].clone()),
                None => (None, None),
            };
            let (q_lo, lo_inc, q_hi, hi_inc) =
                make_range_columns_query(&prefix, self.columns.len(), next_low, next_high);
            let mut out = Vec::new();
            let mut part_lo: Option<&[String]> = None;
            for def in &self.definitions {
                let part_hi = def.less_than.as_slice();
                if range_columns_query_overlaps(
                    part_lo,
                    part_hi,
                    &q_lo,
                    lo_inc,
                    &q_hi,
                    hi_inc,
                    self.collation_ci,
                ) {
                    out.push(def.id);
                }
                part_lo = Some(part_hi);
            }
            return Some(out);
        }
        if !col.eq_ignore_ascii_case(self.column()) {
            return None;
        }
        let op = if flipped { flip_cmp(op)? } else { op };
        match self.tp {
            PartitionType::Hash | PartitionType::Key => {
                if op != Op::Eq {
                    return None;
                }
                self.locate(&value).ok().map(|id| vec![id])
            }
            PartitionType::List => {
                if op == Op::Eq {
                    self.locate(&value).ok().map(|id| vec![id])
                } else {
                    Some(self.prune_list_range(op, &value))
                }
            }
            PartitionType::Range => Some(self.prune_range(op, &value)),
        }
    }

    /// LIST `NOT IN` prune: keep a partition when at least one declared value
    /// is outside the excluded set. `DEFAULT` always stays.
    fn prune_list_not_in(&self, excluded: &[Datum]) -> Vec<i64> {
        let excluded_lits: Vec<ListLiteral> = excluded
            .iter()
            .filter_map(list_literal_from_datum)
            .collect();
        let mut out = Vec::new();
        for def in &self.definitions {
            if def.has_list_default() {
                out.push(def.id);
                continue;
            }
            let hit = def.in_values.iter().any(|entry| match entry {
                ListInEntry::Row(row) if row.len() == 1 => !excluded_lits
                    .iter()
                    .any(|ex| list_literal_eq(&row[0], ex, self.collation_ci)),
                _ => false,
            });
            if hit {
                out.push(def.id);
            }
        }
        out
    }

    /// LIST pruning for a range predicate: a partition is kept when one of its
    /// declared values satisfies the predicate. The `DEFAULT` partition always
    /// stays because it can hold any unmatched value.
    fn prune_list_range(&self, op: Op, value: &Datum) -> Vec<i64> {
        let mut out = Vec::new();
        for def in &self.definitions {
            if def.has_list_default() {
                out.push(def.id);
                continue;
            }
            let hit = def.in_values.iter().any(|entry| match entry {
                ListInEntry::Row(row) if row.len() == 1 => {
                    list_literal_matches_op(&row[0], op, value, self.collation_ci)
                }
                _ => false,
            });
            if hit {
                out.push(def.id);
            }
        }
        out
    }

    /// LIST pruning for a conjunctive range (`a >= "3" and a <= "4"`).
    ///
    /// Testing each conjunct separately over-approximates: p2 holding `"2"`
    /// and `"7"` survives both `>= "3"` (via `"7"`) and `<= "4"` (via `"2"`)
    /// although no single declared value lies in the range. TiDB tests every
    /// value against the whole range, so fold the bounds first.
    fn prune_list_conjunction_range(&self, expr: &ExprNode) -> Option<Vec<i64>> {
        let mut low: Option<(Datum, bool)> = None;
        let mut high: Option<(Datum, bool)> = None;
        collect_list_bounds(expr, self.column(), &mut low, &mut high, self.collation_ci)?;
        let (low, low_inc) = low?;
        let (high, high_inc) = high?;
        let mut out = Vec::new();
        for def in &self.definitions {
            if def.has_list_default() {
                out.push(def.id);
                continue;
            }
            let hit = def.in_values.iter().any(|entry| match entry {
                ListInEntry::Row(row) if row.len() == 1 => {
                    let lo = if low_inc { Op::Ge } else { Op::Gt };
                    let hi = if high_inc { Op::Le } else { Op::Lt };
                    list_literal_matches_op(&row[0], lo, &low, self.collation_ci)
                        && list_literal_matches_op(&row[0], hi, &high, self.collation_ci)
                }
                _ => false,
            });
            if hit {
                out.push(def.id);
            }
        }
        Some(out)
    }

    /// Partitions that can hold `value` (hash/key/list point or range bound).
    fn prune_point(&self, value: &Datum) -> Vec<i64> {
        match self.tp {
            PartitionType::Range => self.prune_range(Op::Eq, value),
            _ => self.locate(value).map(|id| vec![id]).unwrap_or_default(),
        }
    }

    fn prune_range(&self, op: Op, value: &Datum) -> Vec<i64> {
        if matches!(value, Datum::Null) {
            return self
                .definitions
                .first()
                .map(|d| vec![d.id])
                .unwrap_or_default();
        }
        let mut out = Vec::new();
        let mut low: Option<&str> = None;
        for def in &self.definitions {
            let high = if def.is_maxvalue() {
                None
            } else {
                def.less_than.first().map(String::as_str)
            };
            if range_overlaps_bound(op, value, low, high, self.collation_ci) {
                out.push(def.id);
            }
            if high.is_some() {
                low = high;
            }
        }
        out
    }
}

impl TableInfo {
    pub fn physical_ids(&self) -> Vec<i64> {
        match &self.partition {
            Some(part) if part.enable && !part.definitions.is_empty() => part.physical_ids(),
            _ => vec![self.id],
        }
    }

    pub fn locate_partition(&self, value: &Datum) -> Result<i64> {
        match &self.partition {
            Some(part) if part.enable => part.locate(value),
            _ => Ok(self.id),
        }
    }

    /// RANGE/LIST COLUMNS use every key column; HASH/KEY use locate (multi-col KEY hashes).
    pub fn locate_partition_row(&self, values: &[Datum]) -> Result<i64> {
        match &self.partition {
            Some(part)
                if part.enable && matches!(part.tp, PartitionType::Hash | PartitionType::Key) =>
            {
                if part.columns.len() > 1 {
                    return part.locate_key_columns(&self.partition_values(values));
                }
                let value = self.partition_value(values).cloned().unwrap_or(Datum::Null);
                part.locate(&value)
            }
            Some(part) if part.enable && !part.columns.is_empty() => {
                part.locate_tuple(&self.partition_values(values))
            }
            _ => {
                let value = self.partition_value(values).cloned().unwrap_or(Datum::Null);
                self.locate_partition(&value)
            }
        }
    }

    pub fn partition_values(&self, values: &[Datum]) -> Vec<Datum> {
        let Some(part) = &self.partition else {
            return Vec::new();
        };
        part.columns
            .iter()
            .map(|name| {
                self.columns
                    .iter()
                    .position(|c| c.name.o().eq_ignore_ascii_case(name.o()))
                    .and_then(|idx| values.get(idx).cloned())
                    .unwrap_or(Datum::Null)
            })
            .collect()
    }

    pub fn prune_partitions(&self, selection: Option<&ExprNode>) -> Vec<i64> {
        match &self.partition {
            Some(part) if part.enable && !part.definitions.is_empty() => {
                // `PARTITION BY HASH(bit_col)`: the key only has `2^M` values,
                // so the tail partitions (and any bound outside the BIT
                // domain) can never match — TiDB issue #22619.
                let bit = self.bit_hash_key(part);
                let rewritten;
                let selection = match (&bit, selection) {
                    (Some((column, digits)), Some(selection)) => {
                        rewritten = fold_bit_hash_conjuncts(selection, column, *digits);
                        Some(&rewritten)
                    }
                    _ => selection,
                };
                let ids = part.prune(selection);
                match bit {
                    Some((_, digits)) => prune_bit_hash_domain(part, digits, ids),
                    None => ids,
                }
            }
            _ => vec![self.id],
        }
    }

    /// `(column, display width)` when HASH-partitioned on a single `BIT(M)`
    /// column with `M < 13` (the widths where `2^M` is below the partition
    /// count limit).
    fn bit_hash_key<'a>(&'a self, part: &PartitionInfo) -> Option<(&'a str, u32)> {
        if !matches!(part.tp, PartitionType::Hash) || part.columns.len() != 1 {
            return None;
        }
        let column = self
            .columns
            .iter()
            .find(|c| c.name.o().eq_ignore_ascii_case(part.column()))?;
        if column.field_type.tp != sealdb_types::field_type::TYPE_BIT {
            return None;
        }
        let digits = column.field_type.flen.clamp(1, 64) as u32;
        (digits < 13).then_some((column.name.o(), digits))
    }

    pub fn partition_value<'a>(&self, values: &'a [Datum]) -> Option<&'a Datum> {
        let part = self.partition.as_ref()?;
        let idx = self
            .columns
            .iter()
            .position(|c| c.name.o().eq_ignore_ascii_case(part.column()))?;
        values.get(idx)
    }
}

fn tuple_less(row: &[Datum], bound: &[String], ci: bool) -> bool {
    for (i, b) in bound.iter().enumerate() {
        if b.eq_ignore_ascii_case("MAXVALUE") {
            return true;
        }
        let value = row.get(i).unwrap_or(&Datum::Null);
        match compare_bound(value, b, ci) {
            Some(Ordering::Less) => return true,
            Some(Ordering::Greater) => return false,
            Some(Ordering::Equal) => continue,
            // Type-coercion gaps: keep the row in the current partition.
            None => return false,
        }
    }
    false
}

/// Big-endian BIT value as an unsigned integer (the numeric form TiDB's
/// `ConvertTo(TypeLong)` produces for a `BIT(M)` key).
fn bit_bytes_to_u64(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .take(8)
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte))
}

/// Numeric form of a constant compared against a `BIT(M)` hash key.
fn bit_domain_value(value: &Datum) -> Option<i128> {
    match value {
        Datum::Bit(bytes) => Some(i128::from(bit_bytes_to_u64(bytes))),
        Datum::I64(v) => Some(i128::from(*v)),
        Datum::Year(v) => Some(i128::from(*v)),
        Datum::U64(v) => Some(i128::from(*v)),
        Datum::F64(v) if v.fract() == 0.0 => Some(*v as i128),
        Datum::Decimal(d) => d.to_i64().ok().map(i128::from),
        _ => None,
    }
}

fn bit_domain_negative(value: &Datum) -> bool {
    match value {
        Datum::I64(v) => *v < 0,
        Datum::Year(v) => *v < 0,
        Datum::F64(v) => *v < 0.0,
        Datum::Decimal(d) => d.is_negative(),
        _ => false,
    }
}

/// Fold the parts of a predicate on a `BIT(M)` hash key that no stored value
/// can satisfy into the constant `FALSE`. Mirrors TiDB's `handleUnsignedCol`
/// (a BIT column is unsigned, so a negative constant only narrows
/// `>`/`>=`/`<>`): `a = -1`, `a = 3`, `a < -1` become empty ranger intervals,
/// while `a > 3` stays a real range and `getUsedHashPartitions` keeps the
/// partitions reachable from `2^M` hash values instead.
///
/// The fold only drives partition pruning; the plan keeps the original
/// Selection text, so `a = 0 or a = 4` prunes to `p0` while still printing
/// `or(eq(a, 0), eq(a, 4))`.
fn fold_bit_hash_conjuncts(expr: &ExprNode, column: &str, digits: u32) -> ExprNode {
    let max = (1i128 << digits) - 1;
    // `a IN (v1, v2, …)` unions the per-value partitions, so drop the values
    // outside the BIT domain the same way `a = v` folds to FALSE.
    if let ExprNode::InList(list) = expr
        && !list.not
        && as_column(&list.expr).is_some_and(|col| col.eq_ignore_ascii_case(column))
    {
        let kept: Vec<ExprNode> = list
            .list
            .iter()
            .filter(|item| {
                !const_datum(item).is_some_and(|value| {
                    bit_domain_negative(&value) || bit_domain_value(&value).is_some_and(|v| v > max)
                })
            })
            .cloned()
            .collect();
        if kept.is_empty() {
            return ExprNode::Value(ValueExpr {
                datum: Datum::I64(0),
            });
        }
        if kept.len() == list.list.len() {
            return expr.clone();
        }
        let mut out = list.clone();
        out.list = kept;
        return ExprNode::InList(out);
    }
    let ExprNode::Binary(bin) = expr else {
        return expr.clone();
    };
    if matches!(bin.op, Op::LogicAnd | Op::LogicOr) {
        let mut out = bin.clone();
        out.left = Box::new(fold_bit_hash_conjuncts(&bin.left, column, digits));
        out.right = Box::new(fold_bit_hash_conjuncts(&bin.right, column, digits));
        return ExprNode::Binary(out);
    }
    if !matches!(
        bin.op,
        Op::Eq | Op::NullSafeEq | Op::Lt | Op::Le | Op::Gt | Op::Ge
    ) {
        return expr.clone();
    }
    let (op, value) = match (as_column(&bin.left), const_datum(&bin.right)) {
        (Some(col), Some(value)) if col.eq_ignore_ascii_case(column) => (bin.op, value),
        _ => match (const_datum(&bin.left), as_column(&bin.right)) {
            (Some(value), Some(col)) if col.eq_ignore_ascii_case(column) => {
                match flip_cmp(bin.op) {
                    Some(op) => (op, value),
                    None => return expr.clone(),
                }
            }
            _ => return expr.clone(),
        },
    };
    let unreachable = match op {
        // A negative equality can never hold (`handleUnsignedCol` rejects the
        // range), and a value above `2^M - 1` is clamped to the BIT width and
        // leaves an empty point (`(max, max]`).
        Op::Eq | Op::NullSafeEq => {
            bit_domain_negative(&value) || bit_domain_value(&value).is_some_and(|v| v > max)
        }
        // `a < -1` / `a <= -1` are impossible; a bound above `2^M - 1` covers
        // every value and stays a real range.
        Op::Lt | Op::Le => bit_domain_negative(&value),
        // `a > -1` / `a >= -1` clamp to `[0, +inf)`; `a > 3` keeps `(1, +inf)`.
        _ => false,
    };
    if unreachable {
        ExprNode::Value(ValueExpr {
            datum: Datum::I64(0),
        })
    } else {
        expr.clone()
    }
}

/// TiDB `getUsedHashPartitions` for a `BIT(M)` key: only `2^M` distinct hash
/// values exist, so the partitions past that point can never be filled
/// (`PARTITION BY HASH(a) PARTITIONS 3` over `bit(1)` keeps `p0,p1`).
fn prune_bit_hash_domain(part: &PartitionInfo, digits: u32, ids: Vec<i64>) -> Vec<i64> {
    let reachable = 1usize << digits;
    if reachable >= part.definitions.len() {
        return ids;
    }
    let allowed: Vec<i64> = part
        .definitions
        .iter()
        .take(reachable)
        .map(|d| d.id)
        .collect();
    ids.into_iter().filter(|id| allowed.contains(id)).collect()
}

/// Compare a partition-key value against a `LESS THAN` bound. Bounds keep their
/// literal text, so DATETIME/VARCHAR RANGE COLUMNS compare by value (`2012-12-10`
/// vs `2022-12-30`), not by the integer parsing used before literal bounds.
fn strip_bound_quotes(bound: &str) -> &str {
    let bytes = bound.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
            || (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'))
    {
        &bound[1..bound.len() - 1]
    } else {
        bound
    }
}

/// Case-insensitive collation sort key for `utf8mb4_general_ci`-style
/// comparisons: lowercases and folds the Latin-1/Latin Extended accents TiDB's
/// UCA table treats as the base letter (`ä` sorts as `a`).
pub(crate) fn ci_sort_key(text: &str) -> Vec<char> {
    sealdb_types::ci_fold_str(text).chars().collect()
}

/// Compare two strings under the partition key's collation.
fn compare_strings(a: &str, b: &str, ci: bool) -> Ordering {
    if ci {
        ci_sort_key(a).cmp(&ci_sort_key(b))
    } else {
        a.as_bytes().cmp(b.as_bytes())
    }
}

/// Compare two partition bound / LIST literal strings the way `locate` does
/// (public for DDL bound-order validation).
pub fn compare_partition_strings(a: &str, b: &str, ci: bool) -> Ordering {
    compare_strings(a, b, ci)
}

/// Raw bytes of a `_binary 0x<hex>` bound — the form TiDB stores for a
/// binary-charset key column (`generatePartValuesWithTp`).
pub fn binary_bound_bytes(bound: &str) -> Option<Vec<u8>> {
    let hex = bound.strip_prefix("_binary 0x")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect()
}

/// `_binary 0x<hex>` spelling of raw key bytes.
pub fn binary_bound_text(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(10 + bytes.len() * 2);
    out.push_str("_binary 0x");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// SQL text of a LIST string literal: `_binary 0x…` stays bare, anything else
/// is single-quoted.
pub fn render_list_string_literal(s: &str) -> String {
    if binary_bound_bytes(s).is_some() {
        s.to_string()
    } else {
        format!("'{}'", escape_mysql_string(s))
    }
}

fn compare_bound(value: &Datum, bound: &str, ci: bool) -> Option<Ordering> {
    if let (Datum::Bytes(v), Some(b)) = (value, binary_bound_bytes(bound)) {
        return Some(v.as_slice().cmp(b.as_slice()));
    }
    let raw = strip_bound_quotes(bound);
    let unescaped = unescape_mysql_string(raw);
    let bound = unescaped.as_str();
    match value {
        Datum::U64(v) => {
            // Unsigned columns partition above `i64::MAX` too: compare as
            // `u64` so `18446744073709551613 < 18446744073709551614` holds.
            if let Ok(b) = bound.parse::<u64>() {
                return Some(v.cmp(&b));
            }
            let b = bound.parse::<f64>().ok()?;
            (*v as f64).partial_cmp(&b)
        }
        Datum::I64(_) | Datum::Year(_) => {
            let v = datum_i64(value)?;
            if let Ok(b) = bound.parse::<i64>() {
                return Some(v.cmp(&b));
            }
            // A bound above `i64::MAX` (unsigned spelling) is still greater.
            if bound.parse::<u64>().is_ok() {
                return Some(Ordering::Less);
            }
            let b = bound.parse::<f64>().ok()?;
            (v as f64).partial_cmp(&b)
        }
        Datum::Bit(b) => {
            let v = b.iter().fold(0u128, |acc, x| (acc << 8) | u128::from(*x));
            if let Ok(bound_i) = bound.parse::<u128>() {
                return Some(v.cmp(&bound_i));
            }
            (v as f64).partial_cmp(&bound.parse::<f64>().ok()?)
        }
        Datum::F64(v) => v.partial_cmp(&bound.parse::<f64>().ok()?),
        Datum::Bytes(v) => Some(compare_strings(&String::from_utf8_lossy(v), bound, ci)),
        Datum::Time(t) => {
            let b = parse_bound_time(bound)?;
            Some(t.cmp(&b))
        }
        Datum::Decimal(d) => {
            let v: f64 = d.to_string().parse().ok()?;
            let b = bound.parse::<f64>().ok()?;
            v.partial_cmp(&b)
        }
        // RANGE COLUMNS: NULL sorts before every non-NULL bound (MySQL /
        // TiDB). DDL already rejects a NULL bound itself (1566), so we never
        // compare Null to Null here. LIST matching does not use this path.
        Datum::Null => Some(Ordering::Less),
        Datum::Enum(_) => None,
    }
}

fn parse_bound_time(bound: &str) -> Option<sealdb_types::time::Time> {
    let bound = strip_bound_quotes(bound);
    sealdb_types::time::parse_timestamp_literal(bound)
        .ok()
        .or_else(|| sealdb_types::time::parse_date_literal(bound).ok())
        // A bound validated under `ALLOW_INVALID_DATES` (`2020-02-31`) is
        // compared at locate time even after the mode is reset.
        .or_else(|| {
            sealdb_types::time::relaxed_temporal(bound, sealdb_types::time::TimeType::Datetime)
        })
        // MySQL also accepts a bare digit run as a datetime literal
        // (`20220610` is `2022-06-10 00:00:00`, TiDB `parseDatetime`'s
        // "No delimiter" cases). A `RANGE COLUMNS` bound on a DATETIME column
        // is written that way in DDL dumps.
        .or_else(|| compact_datetime_literal(bound.trim()))
}

/// TiDB `parseDatetime` with a single digit run (`YYYYMMDD`, `YYMMDDHHMMSS`,
/// …). Years given with two digits follow MySQL's `70..=99 → 19xx` rule.
pub fn compact_datetime_literal(s: &str) -> Option<sealdb_types::time::Time> {
    if s.is_empty() || s.len() > 14 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let part = |range: std::ops::Range<usize>| -> Option<u32> { s.get(range)?.parse().ok() };
    let two = |range: std::ops::Range<usize>| -> Option<u32> {
        part(range).map(|y| if y <= 69 { 2000 + y } else { 1900 + y })
    };
    let (year, month, day, hour, minute, second) = match s.len() {
        14 => (
            part(0..4)?,
            part(4..6)?,
            part(6..8)?,
            part(8..10)?,
            part(10..12)?,
            part(12..14)?,
        ),
        12 => (
            two(0..2)?,
            part(2..4)?,
            part(4..6)?,
            part(6..8)?,
            part(8..10)?,
            part(10..12)?,
        ),
        11 => (
            two(0..2)?,
            part(2..4)?,
            part(4..6)?,
            part(6..8)?,
            part(8..10)?,
            part(10..11)?,
        ),
        10 => (
            two(0..2)?,
            part(2..4)?,
            part(4..6)?,
            part(6..8)?,
            part(8..10)?,
            0,
        ),
        9 => (
            two(0..2)?,
            part(2..4)?,
            part(4..6)?,
            part(6..8)?,
            part(8..9)?,
            0,
        ),
        8 => (part(0..4)?, part(4..6)?, part(6..8)?, 0, 0, 0),
        7 => (two(0..2)?, part(2..4)?, part(4..6)?, part(6..7)?, 0, 0),
        6 | 5 => (two(0..2)?, part(2..4)?, part(4..5)?, 0, 0, 0),
        _ => return None,
    };
    if month == 0 || month > 12 || day == 0 || day > 31 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some(sealdb_types::time::Time {
        year: u16::try_from(year).ok()?,
        month: month as u8,
        day: day as u8,
        hour: hour as u16,
        minute: minute as u8,
        second: second as u8,
        micro: 0,
        fsp: 0,
        neg: false,
        tp: sealdb_types::time::TimeType::Datetime,
    })
}

/// Partition interval is `[low, high)`; true when a value of the predicate's
/// type can satisfy `op` inside it.
fn range_overlaps_bound(
    op: Op,
    value: &Datum,
    low: Option<&str>,
    high: Option<&str>,
    ci: bool,
) -> bool {
    let low_cmp = low.and_then(|l| compare_bound(value, l, ci));
    let high_cmp = high.and_then(|h| compare_bound(value, h, ci));
    // No usable comparison (unsupported type): prune conservatively.
    if (low.is_some() && low_cmp.is_none()) || (high.is_some() && high_cmp.is_none()) {
        return true;
    }
    let above_low = low.is_none() || low_cmp.is_some_and(|c| c != Ordering::Less);
    match op {
        Op::Eq => above_low && high.is_none_or(|_| high_cmp == Some(Ordering::Less)),
        Op::Lt => low.is_none() || low_cmp == Some(Ordering::Greater),
        Op::Le => above_low,
        Op::Gt => match high {
            // Integer partitions are discrete: the largest value is `high - 1`.
            None => true,
            Some(h) => match (datum_i64(value), h.parse::<i64>()) {
                (Some(v), Ok(h)) => h.checked_sub(1).is_some_and(|m| m > v),
                _ => high_cmp == Some(Ordering::Less),
            },
        },
        Op::Ge => high.is_none() || high_cmp == Some(Ordering::Less),
        _ => true,
    }
}

fn flip_cmp(op: Op) -> Option<Op> {
    Some(match op {
        Op::Eq => Op::Eq,
        Op::Lt => Op::Gt,
        Op::Le => Op::Ge,
        Op::Gt => Op::Lt,
        Op::Ge => Op::Le,
        _ => return None,
    })
}

fn collect_cmp_bounds(
    expr: &ExprNode,
    column: &str,
    low: &mut Option<(i128, bool)>,
    high: &mut Option<(i128, bool)>,
) -> Option<()> {
    match expr {
        ExprNode::Binary(bin) if bin.op == Op::LogicAnd => {
            collect_cmp_bounds(&bin.left, column, low, high)?;
            collect_cmp_bounds(&bin.right, column, low, high)
        }
        ExprNode::Binary(bin) => {
            let (col, value, op) = match (as_column(&bin.left), const_datum(&bin.right)) {
                (Some(col), Some(datum)) => (col, datum, bin.op),
                _ => match (const_datum(&bin.left), as_column(&bin.right)) {
                    (Some(datum), Some(col)) => (col, datum, flip_cmp(bin.op)?),
                    _ => return None,
                },
            };
            if !col.eq_ignore_ascii_case(column) {
                return None;
            }
            let value = datum_i128(&value)?;
            match op {
                Op::Ge => {
                    if low.is_none_or(|(v, _)| value > v) {
                        *low = Some((value, true));
                    }
                }
                Op::Gt => {
                    if low.is_none_or(|(v, _)| value >= v) {
                        *low = Some((value, false));
                    }
                }
                Op::Le => {
                    if high.is_none_or(|(v, _)| value < v) {
                        *high = Some((value, true));
                    }
                }
                Op::Lt => {
                    if high.is_none_or(|(v, _)| value <= v) {
                        *high = Some((value, false));
                    }
                }
                _ => return None,
            }
            Some(())
        }
        _ => None,
    }
}

/// Lex endpoint used when building a multi-column RANGE COLUMNS query range.
#[derive(Clone, Debug)]
enum BoundDatum {
    NegInf,
    Value(Datum),
    PosInf,
}

/// Collect leading-key point sets (eq / IN / IS NULL) under AND, with OR only
/// when both arms pin the same single key column. `IN (…, NULL)` drops NULL
/// (TiDB ranger); `IS NULL` keeps it.
fn collect_range_columns_points(
    expr: &ExprNode,
    columns: &[CIStr],
    points: &mut [Option<Vec<Datum>>],
) -> bool {
    match expr {
        ExprNode::Binary(bin) if bin.op == Op::LogicAnd => {
            collect_range_columns_points(&bin.left, columns, points)
                && collect_range_columns_points(&bin.right, columns, points)
        }
        ExprNode::Binary(bin) if bin.op == Op::LogicOr => {
            let mut left = vec![None; columns.len()];
            let mut right = vec![None; columns.len()];
            if !collect_range_columns_points(&bin.left, columns, &mut left)
                || !collect_range_columns_points(&bin.right, columns, &mut right)
            {
                return false;
            }
            let left_cols: Vec<usize> = left
                .iter()
                .enumerate()
                .filter_map(|(i, v)| v.as_ref().map(|_| i))
                .collect();
            let right_cols: Vec<usize> = right
                .iter()
                .enumerate()
                .filter_map(|(i, v)| v.as_ref().map(|_| i))
                .collect();
            if left_cols.len() != 1 || left_cols != right_cols {
                return false;
            }
            let i = left_cols[0];
            let mut vals = left[i].take().unwrap_or_default();
            if let Some(r) = right[i].take() {
                for v in r {
                    if !vals
                        .iter()
                        .any(|x| datum_ordering(x, &v, false) == Some(Ordering::Equal))
                    {
                        vals.push(v);
                    }
                }
            }
            merge_point_column(&mut points[i], vals);
            true
        }
        ExprNode::Binary(bin) if matches!(bin.op, Op::Eq | Op::NullSafeEq) => {
            let (left, _) = unwrap_explicit_collate(&bin.left);
            let (right, _) = unwrap_explicit_collate(&bin.right);
            let (col, value) = match (as_column(left), const_datum(right)) {
                (Some(col), Some(datum)) => (col, datum),
                _ => match (const_datum(left), as_column(right)) {
                    (Some(datum), Some(col)) => (col, datum),
                    _ => return false,
                },
            };
            let Some(idx) = columns.iter().position(|c| c.o().eq_ignore_ascii_case(col)) else {
                return true; // non-key predicate
            };
            merge_point_column(&mut points[idx], vec![value]);
            true
        }
        ExprNode::InList(list) if !list.not => {
            let Some(col) = as_column(&list.expr) else {
                return false;
            };
            let Some(idx) = columns.iter().position(|c| c.o().eq_ignore_ascii_case(col)) else {
                return true;
            };
            let mut vals = Vec::new();
            for item in &list.list {
                let Some(v) = const_datum(item) else {
                    return false;
                };
                if matches!(v, Datum::Null) {
                    continue;
                }
                vals.push(v);
            }
            if vals.is_empty() {
                return false;
            }
            merge_point_column(&mut points[idx], vals);
            true
        }
        ExprNode::IsNull(isnull) if !isnull.not => {
            let Some(col) = as_column(&isnull.expr) else {
                return false;
            };
            let Some(idx) = columns.iter().position(|c| c.o().eq_ignore_ascii_case(col)) else {
                return true;
            };
            merge_point_column(&mut points[idx], vec![Datum::Null]);
            true
        }
        _ => false,
    }
}

fn merge_point_column(slot: &mut Option<Vec<Datum>>, vals: Vec<Datum>) {
    match slot {
        None => *slot = Some(vals),
        Some(existing) => {
            // AND of two point-sets on the same column: intersect.
            existing.retain(|e| {
                vals.iter()
                    .any(|v| datum_ordering(e, v, false) == Some(Ordering::Equal))
            });
        }
    }
}

/// Fold AND-of-comparisons over RANGE COLUMNS keys into per-column eq/low/high.
/// Returns `false` when the tree contains an OR / unusable key predicate so
/// the caller can fall back to the generic AND intersect path.
fn collect_range_columns_and(
    expr: &ExprNode,
    columns: &[CIStr],
    eqs: &mut [Option<Datum>],
    lows: &mut [Option<(Datum, bool)>],
    highs: &mut [Option<(Datum, bool)>],
    conflict: &mut bool,
    ci: bool,
) -> bool {
    match expr {
        ExprNode::Binary(bin) if bin.op == Op::LogicAnd => {
            collect_range_columns_and(&bin.left, columns, eqs, lows, highs, conflict, ci)
                && collect_range_columns_and(&bin.right, columns, eqs, lows, highs, conflict, ci)
        }
        ExprNode::Binary(bin) if bin.op == Op::LogicOr => false,
        ExprNode::Binary(bin)
            if matches!(
                bin.op,
                Op::Eq | Op::NullSafeEq | Op::Lt | Op::Le | Op::Gt | Op::Ge
            ) =>
        {
            let (left, _) = unwrap_explicit_collate(&bin.left);
            let (right, _) = unwrap_explicit_collate(&bin.right);
            let (col, value, op) = match (as_column(left), const_datum(right)) {
                (Some(col), Some(datum)) => (col, datum, bin.op),
                _ => match (const_datum(left), as_column(right)) {
                    (Some(datum), Some(col)) => match flip_cmp(bin.op) {
                        Some(op) => (col, datum, op),
                        None => return true,
                    },
                    // Non-key / non-const predicate: ignore for pruning.
                    _ => return true,
                },
            };
            let Some(idx) = columns.iter().position(|c| c.o().eq_ignore_ascii_case(col)) else {
                return true;
            };
            match op {
                Op::Eq | Op::NullSafeEq => match &eqs[idx] {
                    Some(prev) => {
                        if datum_ordering(prev, &value, ci) != Some(Ordering::Equal) {
                            *conflict = true;
                        }
                    }
                    None => eqs[idx] = Some(value),
                },
                Op::Ge => set_lower(&mut lows[idx], value, true, ci),
                Op::Gt => set_lower(&mut lows[idx], value, false, ci),
                Op::Le => set_upper(&mut highs[idx], value, true, ci),
                Op::Lt => set_upper(&mut highs[idx], value, false, ci),
                _ => {}
            }
            true
        }
        // `col IS NULL` on a key column pins equality to NULL.
        ExprNode::IsNull(isnull) if !isnull.not => {
            let Some(col) = as_column(&isnull.expr) else {
                return true;
            };
            let Some(idx) = columns.iter().position(|c| c.o().eq_ignore_ascii_case(col)) else {
                return true;
            };
            match &eqs[idx] {
                Some(prev) if !matches!(prev, Datum::Null) => *conflict = true,
                None => eqs[idx] = Some(Datum::Null),
                _ => {}
            }
            true
        }
        // BETWEEN already rewritten in prune_expr; anything else is ignored.
        _ => true,
    }
}

/// Build inclusive/exclusive lex endpoints for a RANGE COLUMNS query.
fn make_range_columns_query(
    prefix: &[Datum],
    ncols: usize,
    next_low: Option<(Datum, bool)>,
    next_high: Option<(Datum, bool)>,
) -> (Vec<BoundDatum>, bool, Vec<BoundDatum>, bool) {
    if prefix.len() >= ncols {
        let row: Vec<BoundDatum> = prefix
            .iter()
            .take(ncols)
            .map(|d| BoundDatum::Value(d.clone()))
            .collect();
        return (row.clone(), true, row, true);
    }

    let mut q_lo: Vec<BoundDatum> = prefix
        .iter()
        .map(|d| BoundDatum::Value(d.clone()))
        .collect();
    let mut q_hi = q_lo.clone();

    let lo_inc = match next_low {
        Some((v, inc)) => {
            q_lo.push(BoundDatum::Value(v));
            inc
        }
        None => {
            q_lo.push(BoundDatum::NegInf);
            true
        }
    };
    let hi_inc = match next_high {
        Some((v, inc)) => {
            q_hi.push(BoundDatum::Value(v));
            inc
        }
        None => {
            q_hi.push(BoundDatum::PosInf);
            // Prefix equalities with unconstrained trailing columns form a
            // half-open slice `[prefix|-inf, prefix|+inf)`. An inclusive
            // +inf endpoint would also keep the next partition whose lower
            // bound is `(prefix, MAXVALUE, …)`.
            false
        }
    };

    // Pad trailing columns: inclusive low starts at (-inf…); exclusive low
    // starts just after the whole (prefix, v, +inf…) slice. Inclusive high
    // ends at (+inf…); exclusive high ends at the start of that slice.
    while q_lo.len() < ncols {
        q_lo.push(if lo_inc {
            BoundDatum::NegInf
        } else {
            BoundDatum::PosInf
        });
    }
    while q_hi.len() < ncols {
        q_hi.push(if hi_inc {
            BoundDatum::PosInf
        } else {
            BoundDatum::NegInf
        });
    }
    (q_lo, lo_inc, q_hi, hi_inc)
}

/// Whether partition slab `[part_lo, part_hi)` overlaps the query range.
fn range_columns_query_overlaps(
    part_lo: Option<&[String]>,
    part_hi: &[String],
    q_lo: &[BoundDatum],
    _q_lo_inc: bool,
    q_hi: &[BoundDatum],
    q_hi_inc: bool,
    ci: bool,
) -> bool {
    // [part_lo, part_hi) ∩ query ≠ ∅ ⇔ part_lo ≼ q_hi ∧ q_lo ≺ part_hi
    // (with inclusivity: equal endpoints only count when the closed side
    // includes the point). Exclusive q_lo with part_lo == q_lo still keeps
    // the partition — TiDB over-approximates that case.
    let part_before_q_end = match part_lo {
        None => true,
        Some(lo) => bound_strings_cmp_query(lo, q_hi, ci).map_or(false, |ord| match ord {
            Ordering::Less => true,
            Ordering::Equal => q_hi_inc,
            Ordering::Greater => false,
        }),
    };
    if !part_before_q_end {
        return false;
    }
    match cmp_bound_row_to_strings(q_lo, part_hi, ci) {
        Ordering::Less => true,
        // part_hi is exclusive, so q_lo == part_hi never lands inside.
        Ordering::Equal | Ordering::Greater => false,
    }
}

fn cmp_bound_row_to_strings(row: &[BoundDatum], bound: &[String], ci: bool) -> Ordering {
    let n = row.len().max(bound.len());
    for i in 0..n {
        let b = bound.get(i).map(String::as_str).unwrap_or("MAXVALUE");
        if b.eq_ignore_ascii_case("MAXVALUE") {
            match row.get(i).unwrap_or(&BoundDatum::NegInf) {
                BoundDatum::PosInf => continue,
                BoundDatum::NegInf | BoundDatum::Value(_) => return Ordering::Less,
            }
        }
        match row.get(i).unwrap_or(&BoundDatum::NegInf) {
            BoundDatum::NegInf => return Ordering::Less,
            BoundDatum::PosInf => return Ordering::Greater,
            BoundDatum::Value(v) => match compare_bound(v, b, ci) {
                Some(Ordering::Equal) => continue,
                Some(ord) => return ord,
                // Coercion gap: treat as not-less (same as tuple_less).
                None => return Ordering::Greater,
            },
        }
    }
    Ordering::Equal
}

fn bound_strings_cmp_query(bound: &[String], row: &[BoundDatum], ci: bool) -> Option<Ordering> {
    let n = bound.len().max(row.len());
    for i in 0..n {
        let b = bound.get(i).map(String::as_str).unwrap_or("MAXVALUE");
        let q = row.get(i).unwrap_or(&BoundDatum::NegInf);
        if b.eq_ignore_ascii_case("MAXVALUE") {
            // A real row value is always below MAXVALUE, even when the query
            // upper bound is extended by unconstrained trailing columns
            // (`a <= 20` → `(20, +inf)`). A partition slab starting at
            // `(20, MAXVALUE)` therefore cannot overlap that query.
            return Some(Ordering::Greater);
        }
        match q {
            BoundDatum::NegInf => return Some(Ordering::Greater),
            BoundDatum::PosInf => return Some(Ordering::Less),
            BoundDatum::Value(v) => match compare_bound(v, b, ci) {
                Some(Ordering::Equal) => continue,
                Some(ord) => return Some(ord.reverse()),
                None => return Some(Ordering::Less),
            },
        }
    }
    Some(Ordering::Equal)
}

/// Fold `col >= lo AND col <= hi` conjuncts into `Datum` bounds for LIST
/// pruning. Unlike [`collect_cmp_bounds`] the operands need not be numeric:
/// LIST COLUMNS varchar / date keys compare as text.
fn collect_list_bounds(
    expr: &ExprNode,
    column: &str,
    low: &mut Option<(Datum, bool)>,
    high: &mut Option<(Datum, bool)>,
    ci: bool,
) -> Option<()> {
    match expr {
        ExprNode::Binary(bin) if bin.op == Op::LogicAnd => {
            collect_list_bounds(&bin.left, column, low, high, ci)?;
            collect_list_bounds(&bin.right, column, low, high, ci)
        }
        ExprNode::Binary(bin) => {
            let (col, value, op) = match (as_column(&bin.left), const_datum(&bin.right)) {
                (Some(col), Some(datum)) => (col, datum, bin.op),
                _ => match (const_datum(&bin.left), as_column(&bin.right)) {
                    (Some(datum), Some(col)) => (col, datum, flip_cmp(bin.op)?),
                    _ => return None,
                },
            };
            if !col.eq_ignore_ascii_case(column) {
                return None;
            }
            match op {
                Op::Ge => set_lower(low, value, true, ci),
                Op::Gt => set_lower(low, value, false, ci),
                Op::Le => set_upper(high, value, true, ci),
                Op::Lt => set_upper(high, value, false, ci),
                _ => return None,
            }
            Some(())
        }
        _ => None,
    }
}

fn set_lower(slot: &mut Option<(Datum, bool)>, value: Datum, inclusive: bool, ci: bool) {
    let tighter = match slot {
        None => true,
        Some((current, _)) => {
            matches!(datum_ordering(&value, current, ci), Some(Ordering::Greater))
        }
    };
    if tighter {
        *slot = Some((value, inclusive));
    } else if let Some((current, current_inc)) = slot.as_mut()
        && datum_ordering(&value, current, ci) == Some(Ordering::Equal)
    {
        *current_inc = *current_inc && inclusive;
    }
}

fn set_upper(slot: &mut Option<(Datum, bool)>, value: Datum, inclusive: bool, ci: bool) {
    let tighter = match slot {
        None => true,
        Some((current, _)) => {
            matches!(datum_ordering(&value, current, ci), Some(Ordering::Less))
        }
    };
    if tighter {
        *slot = Some((value, inclusive));
    } else if let Some((current, current_inc)) = slot.as_mut()
        && datum_ordering(&value, current, ci) == Some(Ordering::Equal)
    {
        *current_inc = *current_inc && inclusive;
    }
}

fn datum_ordering(a: &Datum, b: &Datum, ci: bool) -> Option<Ordering> {
    match (a, b) {
        (Datum::Null, Datum::Null) => Some(Ordering::Equal),
        (Datum::Null, _) => Some(Ordering::Less),
        (_, Datum::Null) => Some(Ordering::Greater),
        (Datum::Time(l), Datum::Time(r)) => Some(l.cmp(r)),
        _ => match (datum_i128(a), datum_i128(b)) {
            (Some(l), Some(r)) => Some(l.cmp(&r)),
            _ => {
                let a = String::from_utf8_lossy(&a.as_bytes()).into_owned();
                let b = String::from_utf8_lossy(&b.as_bytes()).into_owned();
                Some(compare_strings(&a, &b, ci))
            }
        },
    }
}

fn intersect(left: &[i64], right: &[i64]) -> Vec<i64> {
    left.iter()
        .copied()
        .filter(|id| right.contains(id))
        .collect()
}

fn union(left: &[i64], right: &[i64]) -> Vec<i64> {
    let mut out = left.to_vec();
    for id in right {
        if !out.contains(id) {
            out.push(*id);
        }
    }
    out
}

fn datum_i128(value: &Datum) -> Option<i128> {
    match value {
        Datum::I64(v) => Some(*v as i128),
        Datum::U64(v) => Some(*v as i128),
        Datum::F64(v) if v.fract() == 0.0 => Some(*v as i128),
        _ => None,
    }
}

/// Accumulate one column constraint (`col = v`, `col IN (…)`, `col IS NULL`)
/// for multi-column LIST COLUMNS pruning. Repeated constraints on the same
/// column intersect their allowed sets.
fn collect_list_column_constraints(
    part: &PartitionInfo,
    expr: &ExprNode,
    constraints: &mut [Option<Vec<ListLiteral>>],
) -> bool {
    fn constrain(
        slot: &mut Option<Vec<ListLiteral>>,
        values: Vec<ListLiteral>,
        ci: bool,
    ) {
        match slot {
            None => *slot = Some(values),
            Some(current) => {
                current.retain(|a| {
                    values
                        .iter()
                        .any(|b| list_literal_eq(a, b, ci))
                });
            }
        }
    }
    fn key_index(part: &PartitionInfo, expr: &ExprNode) -> Option<usize> {
        let name = as_column(expr)?;
        part.columns
            .iter()
            .position(|c| c.o().eq_ignore_ascii_case(name))
    }
    match expr {
        ExprNode::Binary(bin) if bin.op == Op::LogicAnd => {
            collect_list_column_constraints(part, &bin.left, constraints)
                && collect_list_column_constraints(part, &bin.right, constraints)
        }
        ExprNode::Binary(bin) if bin.op == Op::Eq => {
            let (idx, datum) = match (key_index(part, &bin.left), const_datum(&bin.right)) {
                (Some(idx), Some(datum)) => (idx, datum),
                _ => match (const_datum(&bin.left), key_index(part, &bin.right)) {
                    (Some(datum), Some(idx)) => (idx, datum),
                    _ => return false,
                },
            };
            let Some(literal) = list_literal_from_datum(&datum) else {
                return false;
            };
            constrain(&mut constraints[idx], vec![literal], part.collation_ci);
            true
        }
        ExprNode::InList(list) if !list.not => {
            let Some(idx) = key_index(part, &list.expr) else {
                return false;
            };
            let Some(values) = list
                .list
                .iter()
                .map(|item| {
                    let datum = in_list_item_datum(item, part.collation_ci)?;
                    list_literal_from_datum(&datum)
                })
                .collect::<Option<Vec<_>>>()
            else {
                return false;
            };
            constrain(&mut constraints[idx], values, part.collation_ci);
            true
        }
        ExprNode::IsNull(isnull) if !isnull.not => {
            let Some(idx) = key_index(part, &isnull.expr) else {
                return false;
            };
            constrain(
                &mut constraints[idx],
                vec![ListLiteral::Null],
                part.collation_ci,
            );
            true
        }
        _ => false,
    }
}

fn list_literal_from_datum(value: &Datum) -> Option<ListLiteral> {
    match value {
        Datum::Null => Some(ListLiteral::Null),
        Datum::I64(v) => Some(ListLiteral::Number(v.to_string())),
        Datum::Year(v) => Some(ListLiteral::Number(v.to_string())),
        Datum::U64(v) => Some(ListLiteral::Number(v.to_string())),
        Datum::Bytes(b) => Some(ListLiteral::String(match std::str::from_utf8(b) {
            Ok(text) => text.to_string(),
            // Non-UTF-8 key bytes (a GBK literal stored in VARBINARY) keep
            // their exact value for the `_binary` comparison.
            Err(_) => binary_bound_text(b),
        })),
        Datum::Decimal(d) => Some(ListLiteral::Number(d.to_string())),
        Datum::Time(t) => Some(ListLiteral::String(t.to_string())),
        _ => None,
    }
}

fn list_row_from_datum(value: &Datum) -> Option<Vec<ListLiteral>> {
    Some(vec![list_literal_from_datum(value)?])
}

fn list_row_matches(declared: &[ListLiteral], got: &[ListLiteral], ci: bool) -> bool {
    if declared.len() != got.len() {
        return false;
    }
    declared
        .iter()
        .zip(got.iter())
        .all(|(a, b)| list_literal_eq(a, b, ci))
}

fn list_literal_eq(a: &ListLiteral, b: &ListLiteral, ci: bool) -> bool {
    match (a, b) {
        (ListLiteral::Null, ListLiteral::Null) => true,
        (ListLiteral::Number(x), ListLiteral::Number(y)) => {
            // Compare numerically when both parse, else textually.
            match (x.parse::<i128>(), y.parse::<i128>()) {
                (Ok(xv), Ok(yv)) => xv == yv,
                _ => x == y,
            }
        }
        (ListLiteral::String(x), ListLiteral::String(y))
            if binary_bound_bytes(x).is_some() || binary_bound_bytes(y).is_some() =>
        {
            let bytes = |s: &str| binary_bound_bytes(s).unwrap_or_else(|| s.as_bytes().to_vec());
            bytes(x) == bytes(y)
        }
        (ListLiteral::String(x), ListLiteral::String(y)) => {
            compare_strings(x, y, ci) == Ordering::Equal || date_midnight_eq(x, y)
        }
        // LIST COLUMNS varchar often stores coerced numbers as strings.
        (ListLiteral::Number(n), ListLiteral::String(s))
        | (ListLiteral::String(s), ListLiteral::Number(n)) => {
            compare_strings(n, s, ci) == Ordering::Equal
        }
        _ => false,
    }
}

/// A `DATE`-typed declared literal (`'2023-08-29'`) matches the midnight
/// `DATETIME` row value TiDB stores for it (`'2023-08-29 00:00:00'`).
fn date_midnight_eq(a: &str, b: &str) -> bool {
    let (date, datetime) = if a.len() == 10 && b.len() >= 19 {
        (a, b)
    } else if b.len() == 10 && a.len() >= 19 {
        (b, a)
    } else {
        return false;
    };
    datetime.starts_with(date) && datetime[10..].starts_with(" 00:00:00")
}

fn datum_i64(value: &Datum) -> Option<i64> {
    match value {
        Datum::I64(v) => Some(*v),
        Datum::Year(v) => Some(*v),
        Datum::U64(v) => i64::try_from(*v).ok(),
        _ => None,
    }
}

fn as_column(expr: &ExprNode) -> Option<&str> {
    match expr {
        ExprNode::Column(col) => Some(col.name.as_str()),
        _ => None,
    }
}

/// Fold `Value` / `UnaryMinus(Value)` into a Datum for partition prune.
/// Strip an `expr COLLATE name` wrapper, returning the inner expression and
/// whether the collation is case-insensitive (`*_ci`).
fn unwrap_explicit_collate(expr: &ExprNode) -> (&ExprNode, Option<bool>) {
    let ExprNode::Func(func) = expr else {
        return (expr, None);
    };
    if !func.name.eq_ignore_ascii_case("__collate") {
        return (expr, None);
    }
    let Some(inner) = func.args.first() else {
        return (expr, None);
    };
    let ci = match func.args.get(1) {
        Some(ExprNode::Value(ValueExpr {
            datum: Datum::Bytes(name),
        })) => String::from_utf8_lossy(name)
            .to_ascii_lowercase()
            .ends_with("_ci"),
        _ => false,
    };
    (inner, Some(ci))
}

/// Constant member of an `IN` list. A `*_ci` literal cannot be binary-searched
/// over binary partition bounds, so it disables pruning (like `prune_cmp`).
fn in_list_item_datum(expr: &ExprNode, bounds_ci: bool) -> Option<Datum> {
    let (inner, explicit_ci) = unwrap_explicit_collate(expr);
    if explicit_ci == Some(true) && !bounds_ci {
        return None;
    }
    const_datum(inner)
}

fn const_datum(expr: &ExprNode) -> Option<Datum> {
    match expr {
        ExprNode::Value(ValueExpr { datum }) => Some(datum.clone()),
        ExprNode::Func(func) if func.name.eq_ignore_ascii_case("__collate") => {
            func.args.first().and_then(const_datum)
        }
        ExprNode::Unary(u) if u.op == Op::UnaryMinus => match u.expr.as_ref() {
            ExprNode::Value(ValueExpr {
                datum: Datum::I64(v),
            }) => Some(Datum::I64(v.wrapping_neg())),
            ExprNode::Value(ValueExpr {
                datum: Datum::U64(v),
            }) => Some(Datum::I64((*v as i64).wrapping_neg())),
            ExprNode::Value(ValueExpr {
                datum: Datum::F64(v),
            }) => Some(Datum::F64(-*v)),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a declared LIST value satisfies `literal <op> value`.
fn list_literal_matches_op(literal: &ListLiteral, op: Op, value: &Datum, ci: bool) -> bool {
    // Declared numbers compare numerically; quoted values (LIST COLUMNS
    // varchar / date keys) compare as text even when they look numeric, so
    // `a <= "4"` keeps a partition holding `"2"` but not `"10"`.
    let literal_num = match literal {
        ListLiteral::Number(n) => n.parse::<i128>().ok(),
        _ => None,
    };
    let value_num = datum_i128(value);
    let ordering = match (literal_num, value_num) {
        (Some(l), Some(r)) => l.cmp(&r),
        _ => {
            let l = match literal {
                ListLiteral::Number(n) => n.clone(),
                ListLiteral::String(s) => s.clone(),
                ListLiteral::Null => return false,
            };
            let r = String::from_utf8_lossy(&value.as_bytes()).into_owned();
            compare_strings(&l, &r, ci)
        }
    };
    match op {
        Op::Eq => ordering == Ordering::Equal,
        Op::Lt => ordering == Ordering::Less,
        Op::Le => ordering != Ordering::Greater,
        Op::Gt => ordering == Ordering::Greater,
        Op::Ge => ordering != Ordering::Less,
        _ => true,
    }
}

/// Escape a value for MySQL string-literal output: a backslash, quote and the
/// control characters TiDB spells with an escape sequence.
pub fn escape_mysql_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("''"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            '\x1a' => out.push_str("\\Z"),
            other => out.push(other),
        }
    }
    out
}

/// Reverse of [`escape_mysql_string`] for the inner text of a quoted literal.
pub fn unescape_mysql_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\'' {
            // A doubled quote stays one quote.
            if chars.clone().next() == Some('\'') {
                chars.next();
            }
            out.push('\'');
            continue;
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some('b') => out.push('\x08'),
            Some('Z') => out.push('\x1a'),
            Some('\\') => out.push('\\'),
            Some('\'') => out.push('\''),
            Some('"') => out.push('"'),
            Some('%') => out.push_str("\\%"),
            Some('_') => out.push_str("\\_"),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn no_partition_value(value: &Datum) -> Error {
    Error::new(
        ERR_NO_PARTITION_FOR_GIVEN_VALUE,
        format!("Table has no partition for value {}", value.display()),
    )
}

fn no_partition() -> Error {
    Error::new(
        ERR_NO_PARTITION_FOR_GIVEN_VALUE,
        "Table has no partition for value from column_list",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::column::ColumnInfo;
    use sealdb_parser::ast::expressions::{BinaryOpExpr, ColumnNameExpr, ValueExpr};
    use sealdb_types::FieldType;

    fn range_table() -> TableInfo {
        let mut info = TableInfo::new(
            100,
            "t",
            vec![ColumnInfo::new(1, 0, "id", FieldType::new_longlong())],
        );
        info.partition = Some(PartitionInfo::new(
            PartitionType::Range,
            "id",
            vec![
                PartitionDefinition::new(101, "p0", vec!["10".into()]),
                PartitionDefinition::new(102, "p1", vec!["20".into()]),
                PartitionDefinition::new(103, "p2", vec!["MAXVALUE".into()]),
            ],
        ));
        info
    }

    fn pred(op: Op, v: i64) -> ExprNode {
        ExprNode::Binary(BinaryOpExpr {
            op,
            left: Box::new(ExprNode::Column(ColumnNameExpr {
                schema: None,
                table: None,
                name: "id".into(),
            })),
            right: Box::new(ExprNode::Value(ValueExpr {
                datum: Datum::I64(v),
            })),
            single_cnf_item: false,
        })
    }

    #[test]
    fn test_range_prune_skips_maxvalue_on_lt() {
        let info = range_table();
        let lt = pred(Op::Lt, 10);
        let le = pred(Op::Le, 10);
        let eq = pred(Op::Eq, 15);
        let ge = pred(Op::Ge, 20);
        assert_eq!(info.prune_partitions(Some(&lt)), vec![101]);
        assert_eq!(info.prune_partitions(Some(&le)), vec![101, 102]);
        assert_eq!(info.prune_partitions(Some(&eq)), vec![102]);
        assert_eq!(info.prune_partitions(Some(&ge)), vec![103]);
    }
}
