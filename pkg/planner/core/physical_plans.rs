use sealdb_parser::ast::ExplainFormat;
use sealdb_parser::ast::ExprNode;
use sealdb_parser::ast::SetOprType;
use serde::Serialize;

/// Structured EXPLAIN-only metadata carried beside execution fields
/// (ADR-0014). Fields here are never read by execution; they replace the
/// legacy `Value(Bytes("<PREFIX>…"))` display sentinels incrementally.
/// Structural classification of a `PhysicalPlan::Apply` node's logical
/// semantics (ADR-0014). Consumers branch on this enum instead of matching
/// rendered display text in [`ExplainMeta::info`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ApplyForm {
    /// Other Apply shapes (left outer joins, markers, undecorrelated filters).
    #[default]
    Other,
    /// Lateral correlated `Apply(CARTESIAN inner join)`.
    CartesianInner,
    /// Uncorrelated semi `Apply(CARTESIAN semi join)`.
    CartesianSemi,
    /// Decorrelated `ANY`/`ALL` `Apply(CARTESIAN inner join, other cond:…)`.
    CartesianInnerOtherCond,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExplainMeta {
    /// Pre-rendered operator ExplainInfo for shape-only variants whose
    /// display string was lifted off execution fields (ADR-0014).
    pub info: Option<String>,
    /// Coprocessor partial aggregate ExplainInfo under a reader
    /// (`data:HashAgg` / `data:StreamAgg`). `Some(_)` means the aggregate was
    /// pushed into the cop task (formerly `HashAgg.cop_info`/`StreamAgg.cop_info`).
    pub cop_info: Option<String>,
    /// Prefix-index lookup: `IndexLookUpReader` over a prefix index renders
    /// `keep order:false` instead of `pushed:…` and skips build-side TopN
    /// (formerly the pushed `PREFIX_INDEX|` marker).
    pub prefix_index: bool,
    /// Coprocessor `Limit` pushed into an `IndexReader` (formerly the pushed
    /// `COP_LIMIT|…` / `COP_LIMIT_SEL|…` markers).
    pub cop_limit: Option<CopLimitMeta>,
    /// Prefix index supplying partial order for `ORDER BY … LIMIT`:
    /// `(desc, qualified column, prefix length)` (formerly the pushed
    /// `KEEP_ORDER_PARTIAL|…` marker).
    pub partial_order: Option<(bool, String, i64)>,
    /// Pinned GLOBAL partition index read filtered cop rows by `_tidb_tid`
    /// (formerly the pushed `TID_SEL|…` marker): bare tid list (e.g. `tid0`).
    pub tid_sel: Option<String>,
    /// Pinned GLOBAL partition index read over a decided range (formerly the
    /// pushed `TID_SEL_INFO|…` marker): rendered cop Selection info.
    pub tid_sel_info: Option<String>,
    /// Ordered full index scan (`IndexFullScan keep order:true`; formerly the
    /// pushed `KEEP_ORDER*` markers).
    pub keep_order: Option<KeepOrderMeta>,
    /// Table scan whose pushed cop Selection references columns added after
    /// the last `ANALYZE` (TiDB `stats:partial[…]`; formerly the pushed
    /// `PARTIAL_SEL|…` marker).
    pub partial_sel: Option<PartialSelMeta>,
    /// Reader whose pushed cop Selection has a hand-computed estimate
    /// (formerly the pushed `FILTER_EST|…` marker).
    pub filter_est: Option<FilterEstMeta>,
    /// Pre-rendered cop `Selection` info for an EXPLAIN-only shaped reader
    /// (formerly stored as a Bytes sentinel in `pushed`; ADR-0014).
    pub cop_selection_info: Option<String>,
    /// Reader whose cop task has a pushed `TopN` and/or Selection estimated by
    /// a `MIN`/`MAX` elimination or `InjectProjBelowSort` (formerly the
    /// `MINMAX_SEL|…`/`MINMAX_TOPN|…`/`TOPN_PUSH|…` markers).
    pub topn_push: Option<TopnPushMeta>,
    /// Decided/range-probed reader metadata (formerly the pushed `RANGE:` /
    /// `RANGE_PSEUDO:` / `RANGE_SEL|…` markers).
    pub range: Option<RangeMeta>,
    /// Cop `Projection` over a pushed `Selection` (formerly the pushed
    /// `COP_PROJ_SEL|…` marker).
    pub cop_proj_sel: Option<CopProjSelMeta>,
    /// Cop `Projection` pushed into the reader's cop task (formerly the
    /// `COP_PROJ|…` marker in a wrapper `Projection` expression list).
    pub cop_projection: Option<String>,
    /// Cop `Limit` pushed into a double-read `IndexLookUpReader` probe
    /// (formerly encoded into `probe_selection_info` as `PROBE_LIMIT|…`).
    pub probe_limit: Option<ProbeLimitMeta>,
    /// Correlated `EXISTS … LIMIT n` probe scan with a cop `Selection` below
    /// the pushed Limit (formerly the pushed `DATA_LIMIT_SEL|…` marker).
    pub data_limit_sel: Option<DataLimitSelMeta>,
    /// Hypothetical TiFlash replica rendered as an MPP `ExchangeSender` scan
    /// (formerly the pushed `HYPO_MPP_TIFLASH` marker).
    pub hypo_mpp_tiflash: bool,
    /// Structural `Apply` classification consumed by planner rewrites,
    /// EXPLAIN heuristics, and executor dispatch (ADR-0014).
    pub apply_form: ApplyForm,
    /// EXPLAIN renders the child directly: set on a column-reordering
    /// `Projection` that only restores TiDB's join schema order after the
    /// executor's probe ++ build output (formerly `StarOrderProjection`).
    pub hidden: bool,
    /// Reader scan over unanalyzed (pseudo) statistics: EXPLAIN renders
    /// `stats:pseudo` on the cop scan and sizes it at the pseudo row count
    /// (formerly `TableReader.stats_pseudo`).
    pub stats_pseudo: bool,
    /// Filtered cardinality of a `TableReader` scan from exact statistics
    /// (TiDB partition-prune estimate; formerly `TableReader.filter_est`).
    /// Distinct from [`ExplainMeta::filter_est`], which carries hand-computed
    /// cop Selection metadata.
    pub filtered_est: Option<f64>,
    /// Precomputed cardinality of a `Selection` node (formerly
    /// `Selection.est_rows`); consumed by EXPLAIN/cardinality heuristics.
    pub selection_est: Option<f64>,
    /// Root cardinality of an `IndexMerge` after the probe filters
    /// (formerly `IndexMerge.est_rows`); consumed by EXPLAIN/cardinality
    /// heuristics and semi-join/aggregate estimates.
    pub index_merge_est: Option<f64>,
    /// TiDB logical Selection cardinality above a hinted `IndexMerge`
    /// (`table_rows × filter selectivity`; formerly
    /// `IndexMerge.logical_est`). `None` when the merge has no residual
    /// filter (both estimates agree).
    pub index_merge_logical_est: Option<f64>,
    /// Logical cardinality of a `Projection` node (formerly
    /// `Projection.est_rows`); `None` reuses the child's physical cardinality.
    pub projection_est: Option<f64>,
    /// Join cardinality from key NDVs for `HashJoin`/`MergeJoin` (formerly
    /// `HashJoin.est_rows` / `MergeJoin.est_rows`); `None` falls back to the
    /// pseudo heuristics in `explain::est_rows`.
    pub join_est: Option<f64>,
    /// Aggregate/distinct-union cardinality for `HashAgg`/`StreamAgg`/
    /// `DistinctUnion` (formerly their `est_rows` fields).
    pub agg_est: f64,
    /// Cardinality of an `IndexJoin` node (formerly `IndexJoin.est_rows`).
    pub index_join_est: f64,
    /// Cardinality of a `UnionScan` node (formerly `UnionScan.est_rows`).
    pub union_scan_est: f64,
    /// Cardinality of a `NullAwareAntiJoin` node (formerly
    /// `NullAwareAntiJoin.est_rows`).
    pub null_aware_anti_join_est: f64,
    /// Rendered cop `Selection(Build)` info wrapped around an
    /// `IndexLookUpReader` index range scan; EXPLAIN-only. Formerly
    /// `IndexLookUpReader.selection_info`.
    pub selection_info: Option<String>,
    /// Rendered cop `Selection(Probe)` info wrapped around an
    /// `IndexLookUpReader` table row-id scan; EXPLAIN-only. Formerly
    /// `IndexLookUpReader.probe_selection_info`.
    pub probe_selection_info: Option<String>,
    /// Rows kept by the probe-side Selection on an `IndexLookUpReader`, or
    /// the `TableRowIDScan` merged-row cardinality before probe filters on an
    /// `IndexMerge` (EXPLAIN estRows). Formerly `IndexLookUpReader.probe_est`
    /// / `IndexMerge.probe_est`.
    pub probe_est: f64,
    /// TiDB `partition:all` / `partition:pN` access label printed on the
    /// reader's EXPLAIN access object (`all` / `p1,p2`; empty = omit).
    /// Formerly `partition_access` on `TableReader`, `IndexLookUpReader`,
    /// `IndexReader`, and `IndexMerge`.
    pub partition_access: String,
    /// Static EXPLAIN partition names read by a `TableReader`,
    /// `IndexLookUpReader`, or `IndexReader` (`partition:p2`). Formerly
    /// `partition_names` on those reader variants; execution uses the raw
    /// partition ids (`partitions`) instead.
    pub partition_names: Vec<String>,
    /// Index key column names for an `IndexLookUpReader` / `IndexReader`
    /// (`index:idx(b, c)`). Formerly the `index_columns` fields on those
    /// reader variants; planner heuristics and EXPLAIN read this sidecar.
    pub index_columns: Vec<String>,
    /// TiDB `data:Limit` / Scan `Limit` metadata on a `TableReader`:
    /// `(offset, count)` for max/min elimination or pushed plain `LIMIT`.
    /// Formerly `TableReader.data_limit`.
    pub data_limit: Option<(u64, u64)>,
    /// EXPLAIN-only handle range (`[lo,hi]`) with optional cop shape suffix
    /// for a widened clustered-PK scan; execution still filters via `pushed`.
    /// Formerly `TableReader.range_scan`.
    pub range_scan: Option<String>,
    /// Planner-built access range on the index prefix for
    /// `IndexLookUpReader`/`IndexReader` (`None` = full index scan). Drives
    /// the `IndexRangeScan range:…` EXPLAIN shape and its estRows.
    /// Formerly `IndexLookUpReader.range_scan` / `IndexReader.range_scan`.
    pub index_range_scan: Option<IndexScanRange>,
    /// Per-arm EXPLAIN metadata for `IndexMerge` partial paths, parallel to
    /// `PhysicalPlan::IndexMerge.paths` (ADR-0014). Carries the range text and
    /// cardinality, access columns, order flags, embedded limit/TopN, and
    /// residual selection info formerly stored on `IndexMergePath`.
    pub index_merge_paths: Vec<IndexMergePathMeta>,
    /// A point get's handle column is an UNSIGNED integer: EXPLAIN prints the
    /// bit pattern as `u64` (`handle:18446744073709551615`). Formerly
    /// `PointGet.handle_unsigned`.
    pub handle_unsigned: bool,
    /// The serving index is a common-handle PRIMARY KEY: EXPLAIN prints
    /// `clustered index:PRIMARY(a, b)` instead of `index:PRIMARY(a, b)`.
    /// Formerly `PointGet.common_handle` / `BatchPointGet.common_handle`.
    pub common_handle: bool,
    /// GLOBAL index point get: partitions constrain execution
    /// (`partition_names`) but stay out of EXPLAIN's access label. Formerly
    /// `PointGet.global_index` / `BatchPointGet.global_index`.
    pub global_index: bool,
    /// Pre-rendered `MergeJoin` left join key label (`select.t.a`). Formerly
    /// `MergeJoin.left_key`; execution hashes `on` and never reads the label.
    pub merge_left_key: String,
    /// Pre-rendered `MergeJoin` right join key label.
    pub merge_right_key: String,
}

/// Structured `DATA_LIMIT_SEL|<selection>|<scan rows>` metadata for a
/// `TableReader` probe under a correlated `EXISTS … LIMIT` (ADR-0014).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DataLimitSelMeta {
    /// Rendered cop `Selection` info below the pushed Limit.
    pub selection: String,
    /// Scan cardinality under the Selection, before Apply scaling.
    pub scan_rows: f64,
}

/// Structured decided/probed range metadata for an EXPLAIN-only reader
/// (ADR-0014). Replaces the `RANGE:`, `RANGE_PSEUDO:`, and `RANGE_SEL|…`
/// markers.
#[derive(Clone, Debug, PartialEq)]
pub enum RangeMeta {
    /// Bare decided range (`RANGE:<info>` / `RANGE_PSEUDO:<info>`) with no
    /// cop Selection above the range scan.
    Decided {
        info: String,
        /// `RANGE_PSEUDO:` — rows were scaled below the pseudo threshold while
        /// the scan is still unanalyzed.
        pseudo: bool,
    },
    /// Decided range with a cop `Selection` above it (`RANGE_SEL|…`).
    Selection {
        selection: String,
        info: String,
        /// Optional scan cardinality when it differs from the Selection's.
        scan_rows: Option<f64>,
    },
}

/// Structured cop `Projection` above a pushed `Selection` on a reader
/// (ADR-0014). Replaces the `COP_PROJ_SEL|<proj>|<sel>` marker.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CopProjSelMeta {
    pub projection: String,
    pub selection: String,
}

/// Structured cop `Limit` pushed into an `IndexLookUpReader` probe
/// (ADR-0014). Replaces the `PROBE_LIMIT|<offset>|<count>|<selection>`
/// encoding; any residual probe filter stays in `probe_selection_info`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProbeLimitMeta {
    pub offset: u64,
    pub count: u64,
}

/// Structured Selection/scan cardinality split for a reader with a
/// hand-computed cop filter estimate (ADR-0014). Replaces the
/// `FILTER_EST|<selection est>|<scan rows>|<sel info>` marker.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FilterEstMeta {
    /// Cop `Selection` cardinality.
    pub selection_est: f64,
    /// Scan cardinality under the Selection.
    pub scan_rows: f64,
    /// Rendered cop `Selection` info.
    pub selection: String,
}

/// Structured cop `TopN`/`Selection` metadata for an EXPLAIN-only reader under
/// a scalar `MIN`/`MAX` elimination or pushed `TopN` (ADR-0014).
///
/// `by_info = None` represents `MINMAX_SEL|…` (the reader's direct parent
/// already supplies the cop `TopN`); `by_info = Some(_)` represents
/// `MINMAX_TOPN|…` (offset 0, count 1) or `TOPN_PUSH|…`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TopnPushMeta {
    /// Cop `TopN` sort keys, or `None` for `MINMAX_SEL`.
    pub by_info: Option<String>,
    pub offset: u64,
    pub count: u64,
    /// Cop `Selection` cardinality below the `TopN`.
    pub selection_est: f64,
    /// Rendered cop `Selection` info (empty when none).
    pub selection: String,
}

/// Structured `stats:partial[…]` metadata for a `TableReader` Selection
/// (ADR-0014). Replaces the `PARTIAL_SEL|<missing cols>|<sel info>` marker.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PartialSelMeta {
    /// Comma-separated lowercase column names missing from table statistics.
    pub missing: String,
    /// Rendered cop `Selection` info.
    pub selection: String,
}

/// Structured form of an ordered full index scan's EXPLAIN metadata
/// (ADR-0014). Replaces the `KEEP_ORDER` / `KEEP_ORDER_PSEUDO` /
/// `KEEP_ORDER_DESC` / `KEEP_ORDER_PSEUDO_DESC` / `KEEP_ORDER_SEL|…` markers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeepOrderMeta {
    /// Stats are pseudo/scaled (`stats:pseudo` suffix even when row count is
    /// below the pseudo threshold).
    pub pseudo: bool,
    /// Descending key order (`desc` suffix).
    pub desc: bool,
    /// Cop `Selection` above the ordered full index scan (formerly
    /// `KEEP_ORDER_SEL|<sel>`); `None` means the bare keep-order flag.
    pub selection: Option<String>,
}

/// Structured form of a pushed cop `Limit` on an `IndexReader` (ADR-0014).
#[derive(Clone, Debug, PartialEq)]
pub enum CopLimitMeta {
    /// `Limit(Build)` over a plain index scan (`IndexFullScan` / range scan).
    /// `keep_order` preserves the Window/MergeJoin index order.
    Limit {
        offset: u64,
        count: u64,
        keep_order: bool,
    },
    /// `Limit(Build)` over a cop `Selection` above an indexed range scan.
    Selection {
        sel_est: f64,
        limit_est: f64,
        offset: u64,
        count: u64,
        sel_info: String,
    },
}

#[derive(Clone, Debug, Serialize)]
pub enum DdlKind {
    CreateDatabase,
    DropDatabase,
    AlterDatabase,
    CreateTable,
    CreateView,
    CreateSequence,
    DropSequence,
    AlterSequence,
    DropTable,
    TruncateTable,
    CreateIndex,
    DropIndex,
    AlterTable,
}

/// Reference action planned under a DML statement (TiDB `FKCheck` / `FKCascade`
/// physical plans).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum FkAction {
    /// `Foreign_Key_Check`: the inserted/updated value must exist in the parent.
    CheckExist,
    /// `Foreign_Key_Check`: no child row may still reference the parent key.
    CheckNotExist,
    /// `Foreign_Key_Cascade` on the child table.
    OnUpdateCascade,
    OnDeleteCascade,
}

/// One `Foreign_Key_Check` / `Foreign_Key_Cascade` child of an `Insert`,
/// `Update` or `Delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FkNode {
    /// Table rendered in the access object and the operator info: the
    /// referenced (parent) table for checks, the child table for cascades.
    pub table: String,
    /// Index used for the lookup (`index:idx`), when not the row handle.
    pub index: Option<String>,
    pub fk_name: String,
    pub action: FkAction,
}

/// Structured execution seek range for an index reader (ADR-0014, AU-013).
///
/// One entry per key range the ranger produced from the effective selection
/// (statement WHERE plus table-local join ON conjuncts), with every seek datum
/// already converted to the shape stored in the index key. The executor scans
/// these ranges directly instead of re-deriving them from the statement AST.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexSeekRange {
    pub low: Vec<sealdb_types::Datum>,
    pub low_inclusive: bool,
    pub high: Vec<sealdb_types::Datum>,
    pub high_inclusive: bool,
    pub high_prefix: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct IndexScanRange {
    /// TiDB `ranger.Range.String()`: `[-inf,3)`, `[1,1]`, `(3,+inf]`.
    pub text: String,
    /// `IndexRangeScan` estRows — rows kept by the range alone.
    pub rows: f64,
    /// Rows kept by the range plus the residual cop Selection.
    pub filter_rows: f64,
    /// Unanalyzed table: EXPLAIN prints `stats:pseudo` on the scan.
    pub pseudo: bool,
    /// Index key columns the table statistics do not carry: EXPLAIN prints
    /// `stats:partial[col:missing]` on the scan.
    #[serde(default)]
    pub partial: Option<String>,
    /// Equality-constrained key prefix makes the scan already ordered by the
    /// remaining keys (`a = 1 ORDER BY b` on `idx(a, b)` keeps key order).
    #[serde(default)]
    pub keep_order: bool,
    /// The ordered range scan walks the index backward (`ORDER BY … DESC`),
    /// printed as `keep order:true, desc`.
    #[serde(default)]
    pub keep_order_desc: bool,
}

/// Inclusive/exclusive bounds of one index range, `None` meaning the
/// `-inf` / `+inf` sentinels (TiDB `ranger.Range`).
pub type IndexBounds = (
    Option<(sealdb_types::Datum, bool)>,
    Option<(sealdb_types::Datum, bool)>,
);

#[derive(Clone, Debug, Serialize)]
/// One partial path of a TiDB `IndexMerge`: the index name plus the KV ranges
/// the executor scans and any residual cop filter it applies. Display-only
/// metadata lives in [`IndexMergePathMeta`] on the plan's `ExplainMeta`.
pub struct IndexMergePath {
    pub index: String,
    /// Clustered PRIMARY KEY / integer handle arm: the path scans table rows
    /// (`TableRangeScan` in EXPLAIN) instead of a secondary index.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub table_range: bool,
    /// A conjunct another arm already consumes, but this arm's index also
    /// covers (a common handle column is in every secondary index key), so the
    /// arm re-checks it as a cop `Selection(Build)`: the residual filter.
    #[serde(skip)]
    pub residual_selection: Option<sealdb_parser::ast::ExprNode>,
    /// KV seek bounds; the EXPLAIN range text/cardinality sits in
    /// [`IndexMergePathMeta::range`].
    #[serde(skip)]
    pub ranges: Vec<IndexBounds>,
    /// Exact seek key of the arm when the KV bounds cannot be expressed as one
    /// datum per range (a multi-valued element inside a composite index key:
    /// `[c = 1, element = 4, b = "x"]`). `None` falls back to `ranges`.
    #[serde(skip)]
    pub seek: Option<Vec<sealdb_types::Datum>>,
}

/// EXPLAIN-only metadata for one `IndexMerge` partial path (ADR-0014),
/// parallel to [`IndexMergePath`]. Formerly stored directly on
/// `IndexMergePath` and serialized with the plan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexMergePathMeta {
    /// The path's access range and cardinality; `None` scans the whole index.
    pub range: Option<IndexScanRange>,
    /// Index key columns, for the `index:idx(a, c)` access-object text.
    pub index_columns: Vec<String>,
    /// The arm reads the index in key order (`keep order:true`).
    pub keep_order: bool,
    /// Backward key order (`keep order:true, desc`).
    pub desc: bool,
    /// Limit embedded into the arm (`Limit(Build)` over the scan).
    pub limit: Option<(u64, u64)>,
    /// Arm whose index order does not satisfy the query ORDER BY: TiDB keeps a
    /// cop `TopN(Build)` over the scan instead of a `Limit`.
    pub topn: Option<(u64, u64)>,
    /// A GLOBAL index arm under `FROM PARTITION (pN)` cannot tell the row's
    /// partition from the index key, so TiDB filters the arm with
    /// `_tidb_tid IN (…)`: the EXPLAIN `Selection(Build)` info text.
    pub tid_selection: Option<String>,
    /// Cardinality of the cop `Selection(Build)` above the residual filter.
    /// A correlation equality the probe applies per outer row (`t1.c1 =
    /// t2.c1` under an `Apply`) prints at its own selectivity instead of the
    /// merged row count.
    pub selection_est: Option<f64>,
    /// A full-table-scan arm of an unanalyzed table: EXPLAIN marks its
    /// `TableFullScan` with `stats:pseudo` (TiDB `PhysicalTableScan` with
    /// pseudo statistics and no table ranges).
    pub table_scan_pseudo: bool,
}

#[derive(Clone, Debug, Serialize)]
// Physical plan variants intentionally carry execution fields inline; the
// sidecar EXPLAIN metadata (`ExplainMeta`) is shared by every reader variant.
#[allow(clippy::large_enum_variant)]
pub enum PhysicalPlan {
    TableDual {
        row_count: usize,
    },
    Projection {
        exprs: Vec<String>,
        child: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014): `hidden` marks a
        /// column-reordering projection that only restores the logical FROM
        /// order the HashJoin build/probe swap reversed. It stays in the plan
        /// for execution while EXPLAIN renders the child directly.
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    DDL {
        kind: DdlKind,
    },
    Show {
        kind: String,
    },
    Simple {
        kind: String,
    },
    /// `INSERT` / `REPLACE`: `child` is the source plan (`INSERT … SELECT`).
    Insert {
        child: Option<Box<PhysicalPlan>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fk_children: Vec<FkNode>,
    },
    InfoSchema {
        table: String,
        /// Pushed equality ranges in structured form: the memtable scan applies them
        /// to its rows (TiDB `MemTableScan` ranges), so no `Selection` prints.
        #[serde(skip)]
        ranges: Vec<(String, String)>,
        /// Pushed `LIKE` / `RLIKE` patterns (`(column, pattern, is_regexp)`):
        /// TiDB folds them into the scan as `<col>_pattern:[…]` and filters the
        /// rows inside the memory table.
        #[serde(skip)]
        patterns: Vec<(String, String, bool)>,
        /// Contradictory extractors keep the MemTableScan shape but yield no
        /// rows (execution semantics, formerly parsed from `pushed` text).
        #[serde(skip)]
        skip_rows: bool,
        /// Structured EXPLAIN-only metadata (ADR-0014).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// `UPDATE`: `child` reads the rows to update.
    Update {
        child: Option<Box<PhysicalPlan>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fk_children: Vec<FkNode>,
    },
    /// `DELETE`: `child` reads the row handles to delete.
    Delete {
        child: Option<Box<PhysicalPlan>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fk_children: Vec<FkNode>,
    },
    TableReader {
        table: String,
        partitions: Vec<i64>,
        /// Scan cardinality (pseudo 10000 or analyzed count).
        row_count: f64,
        /// `ORDER BY` the handle: TiDB scans the table in handle order
        /// (`keep order:true`) and drops the Sort.
        #[serde(default)]
        keep_order: bool,
        #[serde(skip)]
        pushed: Option<ExprNode>,
        /// Structured EXPLAIN-only metadata (ADR-0014).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// Static-mode multi-partition gather (TiDB `PartitionUnion`).
    PartitionUnion {
        children: Vec<PhysicalPlan>,
    },
    PointGet {
        table: String,
        handle: Option<i64>,
        index: Option<String>,
        /// Columns of the unique index serving the point get (`index:uidx(c)`).
        #[serde(default)]
        index_columns: Vec<String>,
        /// `FROM t PARTITION (pN)` pins the lookup to those physical partitions.
        #[serde(default)]
        partition_names: Vec<String>,
        /// `FOR UPDATE` handled by the point get itself (`handle:1, lock`).
        #[serde(default)]
        lock: bool,
        /// Structured EXPLAIN-only metadata (ADR-0014): `handle_unsigned`,
        /// `global_index`, and `common_handle` shape the access label.
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    BatchPointGet {
        table: String,
        column: String,
        index: Option<String>,
        n_keys: usize,
        /// Deduped, ascending row handles for a handle batch point get
        /// (`handle:[1 2 3]`).
        #[serde(default)]
        handles: Vec<i64>,
        /// Columns of the unique index serving the batch point get.
        #[serde(default)]
        index_columns: Vec<String>,
        /// Row-IN column order (`(a, b) IN ((1, 2), …)`); empty for a plain
        /// single-column IN list.
        #[serde(default)]
        tuple_columns: Vec<String>,
        /// Pruned partitions (`table:t, partition:p0,p1`).
        #[serde(default)]
        partition_names: Vec<String>,
        /// `FOR UPDATE` handled by the batch point get (`desc:false, lock`).
        #[serde(default)]
        lock: bool,
        /// Batch goes out in key order: `ORDER BY` the point-get key needs no Sort.
        #[serde(default)]
        keep_order: bool,
        /// Key order is descending (`keep order:true, desc:true`).
        #[serde(default)]
        desc: bool,
        /// Conjuncts (restored text) the index point ranges encode. Non-empty
        /// when the keys come from the ranger (`index_key_ranges`) rather than
        /// one IN / row-IN / DNF list; every other conjunct is a residual.
        #[serde(default)]
        consumed: Vec<String>,
        /// Structured EXPLAIN-only metadata (ADR-0014): `global_index` and
        /// `common_handle` shape the access label.
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// Row lock above a scan (`SELECT … FOR UPDATE`).
    SelectLock {
        child: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014): `info` carries
        /// `for update 0` / `for share 0`.
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    IndexLookUpReader {
        table: String,
        index: String,
        partitions: Vec<i64>,
        /// Analyzed / pseudo cardinality for EXPLAIN estRows.
        row_count: f64,
        /// Index lookup push-down: Build collects `offset+count` matching index
        /// keys before the table probe (TiDB `tryPushDownLookUp`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        push_down: bool,
        /// Offsets into `index_columns` that hold the handle (or common handle)
        /// columns, used by the pushed-down coprocessor plan.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        handle_offsets: Vec<u32>,
        #[serde(skip)]
        pushed: Option<ExprNode>,
        /// Structured execution seek ranges (ADR-0014, AU-013): planner-built
        /// key bounds the executor scans without touching the statement AST.
        #[serde(skip)]
        seek_ranges: Option<Vec<IndexSeekRange>>,
        /// Structured EXPLAIN-only metadata (ADR-0014).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    IndexReader {
        table: String,
        index: String,
        partitions: Vec<i64>,
        /// Analyzed / pseudo cardinality for EXPLAIN estRows.
        row_count: f64,
        #[serde(skip)]
        pushed: Option<ExprNode>,
        /// Structured execution seek ranges (ADR-0014, AU-013): planner-built
        /// key bounds the executor scans without touching the statement AST.
        #[serde(skip)]
        seek_ranges: Option<Vec<IndexSeekRange>>,
        /// Structured EXPLAIN-only metadata (ADR-0014).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// Union / intersection of partial index scans, then table lookup.
    /// TiDB `PhysicalIndexMergeReader` (EXPLAIN `type: union` / `type: intersection`).
    IndexMerge {
        table: String,
        indexes: Vec<String>,
        partitions: Vec<i64>,
        #[serde(skip)]
        pushed: Option<ExprNode>,
        /// TiDB `IndexMerge` intersection: keep only row IDs present in every
        /// partial path (AND of indexed predicates). `false` = union (OR arms).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        intersection: bool,
        /// Partial paths in plan/EXPLAIN order; empty for the legacy union
        /// shape that derives arms from the selection at execution time.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        paths: Vec<IndexMergePath>,
        /// Residual filter above `TableRowIDScan` (`Selection(Probe)`).
        #[serde(skip)]
        probe_selection: Option<ExprNode>,
        /// Limit pushed into the IndexMerge root
        /// (`limit embedded(offset:0, count:N)`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<(u64, u64)>,
        /// IndexMerge already returns rows in the query's ORDER BY order.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        keep_order: bool,
        /// Order column whose key order the merged arms provide.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        order_column: Option<String>,
        /// `ORDER BY <order_column> DESC`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        order_desc: bool,
        /// Structured EXPLAIN-only metadata (ADR-0014): `partition_access`
        /// carries the TiDB `partition:all` / `partition:pN` label.
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    Selection {
        child: Box<PhysicalPlan>,
        #[serde(skip)]
        filter: ExprNode,
        /// Structured EXPLAIN-only metadata (ADR-0014): `info` carries the
        /// pre-rendered filter text when the alias/workspace scope is only
        /// alive while planning. Executors evaluate `filter`, never this text.
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    Sort {
        child: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014): `info` carries TiDB
        /// ExplainInfo (`Column#4` or `select.t.a`).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    TopN {
        child: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014): `info` carries TiDB
        /// ExplainInfo (`select.t.a`).
        #[serde(skip)]
        explain_meta: ExplainMeta,
        offset: u64,
        count: u64,
    },
    Limit {
        child: Box<PhysicalPlan>,
        offset: u64,
        count: u64,
    },
    HashAgg {
        child: Box<PhysicalPlan>,
        /// Pre-rendered EXPLAIN-only aggregate info (`group by:…, funcs:…`
        /// plus optional cop partial info) lifted off execution fields
        /// (ADR-0014, AU-028).
        #[serde(skip)]
        explain_meta: ExplainMeta,
        /// Partial aggregate pushed into one side of a join by
        /// `tidb_opt_agg_push_down`. EXPLAIN renders it normally, but execution
        /// folds it back into the final aggregate over the raw join rows because
        /// the executor evaluates the outer SELECT against the raw inputs.
        #[serde(skip)]
        pushed_partial: bool,
    },
    StreamAgg {
        child: Box<PhysicalPlan>,
        /// Pre-rendered EXPLAIN-only aggregate info lifted off execution fields
        /// (ADR-0014, AU-028).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// Left-deep hash join. `on` is skipped in explain JSON; `Cross` has no
    /// equality keys; `Semi`/`Anti` emit the left schema only.
    HashJoin {
        tp: JoinType,
        left: Box<PhysicalPlan>,
        right: Box<PhysicalPlan>,
        left_table: String,
        right_table: String,
        /// `NOT IN` anti join: three-valued null-aware semantics (TiDB
        /// `NullAwareAntiJoin`). Replaces the old `__NOT_IN__` Bytes sentinel
        /// inside `on` (AU-004).
        #[serde(skip)]
        not_in: bool,
        /// Inner join rewritten from a non-correlated `IN` subquery whose
        /// build side may stay un-aggregated (unique key): only the outer
        /// side's columns are visible downstream. Replaces the old
        /// `__SEALDB_IN_REWRITE__` Bytes sentinel inside `on` (AU-004).
        #[serde(skip)]
        in_rewrite: bool,
        /// Structured EXPLAIN-only metadata (ADR-0014). `info` carries the
        /// pre-rendered join ExplainInfo (semi/anti alias → physical table
        /// scope, shaped join labels); display-only and never an execution
        /// condition (AU-028).
        #[serde(skip)]
        explain_meta: ExplainMeta,
        #[serde(skip)]
        on: ExprNode,
    },
    /// `STRAIGHT_JOIN` on ordered keys (TiDB PhysicalMergeJoin). Executed as
    /// HashJoin; EXPLAIN shows MergeJoin + keep order:true scans.
    MergeJoin {
        left: Box<PhysicalPlan>,
        right: Box<PhysicalPlan>,
        left_table: String,
        right_table: String,
        /// TiDB keeps the SQL join kind here (`left outer join …`).
        tp: JoinType,
        /// Structured EXPLAIN-only metadata (ADR-0014): `info` carries the
        /// rendered join ExplainInfo when `tp` / residual conds decorate it.
        #[serde(skip)]
        explain_meta: ExplainMeta,
        #[serde(skip)]
        on: ExprNode,
    },
    Explain {
        format: ExplainFormat,
        #[serde(default)]
        analyze: bool,
        child: Box<PhysicalPlan>,
        /// Executable plan for `EXPLAIN ANALYZE` when `child` is an
        /// EXPLAIN-only shape (for example an `IndexJoin` hint plan). The
        /// printed plan stays `child`; execution runs this generic plan.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exec_child: Option<Box<PhysicalPlan>>,
    },
    Apply {
        /// Build / outer child.
        child: Box<PhysicalPlan>,
        #[serde(skip)]
        filter: ExprNode,
        /// Probe side when dual-child Apply (TiDB correlated left outer semi).
        probe: Option<Box<PhysicalPlan>>,
        /// Structured EXPLAIN-only metadata (ADR-0014): `info` carries the
        /// ExplainInfo override (CARTESIAN left outer semi join, …) and the
        /// shaped DML decorrelation marker.
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// Index nested-loop join (TiDB PhysicalIndexJoin). Outer listed first (Build).
    IndexJoin {
        outer: Box<PhysicalPlan>,
        inner: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014): `info` carries the
        /// rendered join ExplainInfo (`IndexHashJoin|…` / `IndexJoin|…`).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// Dirty-read gather over snapshot + uncommitted writes (TiDB PhysicalUnionScan).
    UnionScan {
        child: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014): `info` carries the
        /// rendered filters (empty for a Build-side bare UnionScan).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// TiDB `PhysicalUnionAll`: n-ary children. `op` keeps the set-operator
    /// semantics for the executor; EXPLAIN always prints empty info.
    Union {
        op: SetOprType,
        children: Vec<Box<PhysicalPlan>>,
    },
    /// TiDB `HashAgg` that eliminates duplicates for a distinct UNION group
    /// (`buildDistinct` over `LogicalUnionAll`). EXPLAIN prints `HashAgg` →
    /// child `Union`.
    DistinctUnion {
        child: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    Window {
        child: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// Parallel window/stream-agg shuffle (TiDB `PhysicalShuffle`).
    Shuffle {
        child: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// Receiver stub under Shuffle (TiDB `PhysicalShuffleReceiverStub`).
    ShuffleReceiver {
        child: Box<PhysicalPlan>,
    },
    CTE {
        name: String,
        /// FROM alias when different from `name` (`cte1 AS dt2` → alias dt2).
        alias: Option<String>,
        columns: Vec<String>,
        seed: Box<PhysicalPlan>,
        /// Recursive UNION arm plan for EXPLAIN (Seed Part / Recursive Part).
        recursive_plan: Option<Box<PhysicalPlan>>,
        /// `AS NOT MATERIALIZED` inlines filters into `seed` and omits the CTE
        /// operator from EXPLAIN; recursive CTEs stay materialized.
        inline: bool,
        /// WITH RECURSIVE — EXPLAIN shows CTEFullScan + separate producer tree.
        recursive: bool,
        /// Outer LIMIT/OFFSET on a recursive CTE (`… UNION ALL … LIMIT n`).
        limit: Option<u64>,
        offset: Option<u64>,
    },
    /// Dedup child rows by `keys` (TiDB SemiJoinRewriter inner aggregation).
    /// `fields`/`names` are the `SELECT DISTINCT` output projection; empty for
    /// the semi-join rewriter, which emits full child rows.
    Distinct {
        keys: Vec<String>,
        #[serde(skip)]
        fields: Vec<ExprNode>,
        #[serde(skip)]
        names: Vec<String>,
        child: Box<PhysicalPlan>,
    },
    /// Null-aware anti join (TiDB `PhysicalHashJoin` with `NullAwareAntiJoin`):
    /// the row-constructor rewrite of `(a, b) NOT IN (SELECT a, b …)` /
    /// `(a, b) != ALL (…)`. `left_outer` emits `probe row + bool` (anti left
    /// outer semi), otherwise only the matching probe rows (anti semi).
    NullAwareAntiJoin {
        /// Emit `probe row + bool` instead of probe rows only.
        left_outer: bool,
        /// Emit only the boolean column (`SELECT (a,b) IN (…)` form).
        bool_only: bool,
        /// Null-aware row-constructor semantics; `false` for the correlated
        /// equality rewrite, which behaves like a plain anti join.
        null_aware: bool,
        /// Marker polarity: `true` emits the positive `in`/`exists` marker
        /// (`Column#N` = 1 on a match), `false` the anti `not in`/`not exists`
        /// marker the operator is named after.
        semi: bool,
        /// Name of the appended boolean column (`Column#N`).
        bool_column: String,
        /// (probe expr, build expr) equality key pairs.
        #[serde(skip)]
        keys: Vec<(ExprNode, ExprNode)>,
        /// ON condition over `[probe cols…, build cols…]`.
        #[serde(skip)]
        other_cond: Option<ExprNode>,
        /// Outer / inner table names, for qualified column resolution.
        probe_table: String,
        build_table: String,
        /// Emit only the first N probe columns (`SELECT *` drops the injected
        /// row-operand columns TiDB keeps internal to the operator).
        probe_width: Option<usize>,
        probe: Box<PhysicalPlan>,
        build: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// Plan-level Projection that computes row-constructor operands under a
    /// null-aware anti join (TiDB `injectExtraProjection`). `info` is the
    /// EXPLAIN rendering; `exprs`/`names` feed the real projection executor so
    /// the injected `Column#N` operands exist at runtime.
    RowProjection {
        #[serde(skip)]
        exprs: Vec<ExprNode>,
        names: Vec<String>,
        child: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
    /// EXPLAIN-only projection above a join build side: TiDB computes the
    /// expression join key (`t1.a + 1`) there, while SealDB evaluates the key
    /// directly from the child row, so execution passes the row through.
    KeyProjection {
        child: Box<PhysicalPlan>,
        /// Structured EXPLAIN-only metadata (ADR-0014).
        #[serde(skip)]
        explain_meta: ExplainMeta,
    },
}

/// Physical join kind. `Cross` is a cartesian product with no equality keys.
/// `Semi` / `Anti` emit the left schema only (match / no-match).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum JoinType {
    Inner,
    LeftOuter,
    RightOuter,
    Cross,
    Semi,
    Anti,
}

impl PhysicalPlan {
    pub fn explain(&self) -> String {
        match self {
            PhysicalPlan::TableDual { row_count } => format!("TableDual_{row_count}"),
            PhysicalPlan::Projection { exprs, child, .. } => {
                format!("Projection({}) -> {}", exprs.join(","), child.explain())
            }
            PhysicalPlan::DDL { kind } => format!("DDL_{kind:?}"),
            PhysicalPlan::Show { kind } => format!("Show_{kind}"),
            PhysicalPlan::Simple { kind } => format!("Simple_{kind}"),
            PhysicalPlan::Insert { child, .. } => format!("Insert{}", dml_child(child)),
            PhysicalPlan::InfoSchema { table, .. } => format!("InfoSchema_{table}"),
            PhysicalPlan::Update { child, .. } => format!("Update{}", dml_child(child)),
            PhysicalPlan::Delete { child, .. } => format!("Delete{}", dml_child(child)),
            PhysicalPlan::TableReader {
                table,
                partitions,
                pushed,
                ..
            } => {
                let mut name = if partitions.is_empty() {
                    format!("TableReader_{table}")
                } else {
                    format!(
                        "TableReader_{table}_{}",
                        partitions
                            .iter()
                            .map(|id| id.to_string())
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                };
                if let Some(filter) = pushed {
                    name.push_str(&format!("[{}]", filter.restore_string()));
                }
                name
            }
            PhysicalPlan::PartitionUnion { children } => {
                format!(
                    "PartitionUnion({})",
                    children
                        .iter()
                        .map(|c| c.explain())
                        .collect::<Vec<_>>()
                        .join(" | ")
                )
            }
            PhysicalPlan::PointGet {
                table,
                handle: Some(handle),
                index: None,
                ..
            } => format!("PointGet_{table}_{handle}"),
            PhysicalPlan::PointGet {
                table,
                index: Some(index),
                ..
            } => format!("PointGet_{table}_{index}"),
            PhysicalPlan::PointGet { table, .. } => format!("PointGet_{table}"),
            PhysicalPlan::BatchPointGet {
                table,
                index: Some(index),
                n_keys,
                ..
            } => format!("BatchPointGet_{table}_{index}_{n_keys}"),
            PhysicalPlan::BatchPointGet { table, n_keys, .. } => {
                format!("BatchPointGet_{table}_{n_keys}")
            }
            PhysicalPlan::IndexLookUpReader {
                table,
                index,
                partitions,
                pushed,
                ..
            } => index_plan_name(
                "IndexLookUpReader",
                table,
                index,
                partitions,
                pushed.as_ref(),
            ),
            PhysicalPlan::IndexReader {
                table,
                index,
                partitions,
                pushed,
                ..
            } => index_plan_name("IndexReader", table, index, partitions, pushed.as_ref()),
            PhysicalPlan::IndexMerge {
                table,
                indexes,
                partitions,
                pushed,
                ..
            } => {
                let mut name = if partitions.is_empty() {
                    format!("IndexMerge_{table}_{}", indexes.join("+"))
                } else {
                    format!(
                        "IndexMerge_{table}_{}_{}",
                        indexes.join("+"),
                        partitions
                            .iter()
                            .map(|id| id.to_string())
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                };
                if let Some(filter) = pushed {
                    name.push_str(&format!("[{}]", filter.restore_string()));
                }
                name
            }
            PhysicalPlan::Selection { child, .. } => format!("Selection -> {}", child.explain()),
            PhysicalPlan::SelectLock { child, .. } => {
                format!("SelectLock -> {}", child.explain())
            }
            PhysicalPlan::Sort {
                child,
                explain_meta,
            } => {
                let info = explain_meta.info.as_deref().unwrap_or_default();
                format!("Sort({info}) -> {}", child.explain())
            }
            PhysicalPlan::TopN {
                child,
                explain_meta,
                offset,
                count,
            } => {
                let info = explain_meta.info.as_deref().unwrap_or_default();
                format!(
                    "TopN({info},offset:{offset},count:{count}) -> {}",
                    child.explain()
                )
            }
            PhysicalPlan::Limit {
                child,
                offset,
                count,
            } => format!(
                "Limit(offset:{offset},count:{count}) -> {}",
                child.explain()
            ),
            PhysicalPlan::HashAgg {
                child,
                explain_meta,
                ..
            } => {
                let info = explain_meta.info.as_deref().unwrap_or_default();
                format!("HashAgg({info}) -> {}", child.explain())
            }
            PhysicalPlan::StreamAgg {
                child,
                explain_meta,
                ..
            } => {
                let info = explain_meta.info.as_deref().unwrap_or_default();
                format!("StreamAgg({info}) -> {}", child.explain())
            }
            PhysicalPlan::HashJoin {
                tp, left, right, ..
            } => {
                format!("HashJoin_{tp:?}({}, {})", left.explain(), right.explain())
            }
            PhysicalPlan::MergeJoin { left, right, .. } => {
                format!("MergeJoin({}, {})", left.explain(), right.explain())
            }
            PhysicalPlan::Explain {
                format,
                analyze,
                child,
                ..
            } => {
                let tag = if *analyze { "Analyze" } else { "" };
                format!("Explain{tag}_{format:?} -> {}", child.explain())
            }
            PhysicalPlan::Apply { child, probe, .. } => match probe {
                Some(p) => format!("Apply({}, {})", child.explain(), p.explain()),
                None => format!("Apply -> {}", child.explain()),
            },
            PhysicalPlan::IndexJoin {
                outer,
                inner,
                explain_meta,
                ..
            } => format!(
                "IndexJoin({}, {}, {})",
                explain_meta.info.as_deref().unwrap_or_default(),
                outer.explain(),
                inner.explain()
            ),
            PhysicalPlan::UnionScan {
                child,
                explain_meta,
                ..
            } => {
                let info = explain_meta.info.as_deref().unwrap_or_default();
                format!("UnionScan({info}) -> {}", child.explain())
            }
            PhysicalPlan::Union { op, children } => {
                let parts: Vec<String> = children.iter().map(|c| c.explain()).collect();
                format!("Union_{}({})", op.restore(), parts.join(", "))
            }
            PhysicalPlan::DistinctUnion { child, .. } => {
                format!("DistinctUnion -> {}", child.explain())
            }
            PhysicalPlan::Window {
                explain_meta,
                child,
            } => {
                let info = explain_meta.info.as_deref().unwrap_or_default();
                format!("Window({info}) -> {}", child.explain())
            }
            PhysicalPlan::Shuffle {
                explain_meta,
                child,
            } => {
                let info = explain_meta.info.as_deref().unwrap_or_default();
                format!("Shuffle({info}) -> {}", child.explain())
            }
            PhysicalPlan::ShuffleReceiver { child } => {
                format!("ShuffleReceiver -> {}", child.explain())
            }
            PhysicalPlan::CTE {
                name,
                seed,
                inline,
                recursive,
                ..
            } => {
                if *inline {
                    seed.explain()
                } else if *recursive {
                    format!("CTEFullScan_{name}")
                } else {
                    format!("CTE_{name} -> {}", seed.explain())
                }
            }
            PhysicalPlan::Distinct {
                keys,
                fields: _,
                names: _,
                child,
            } => {
                format!("Distinct({}) -> {}", keys.join(","), child.explain())
            }
            PhysicalPlan::NullAwareAntiJoin {
                explain_meta,
                probe,
                build,
                ..
            } => {
                let info = explain_meta.info.as_deref().unwrap_or_default();
                format!(
                    "NullAwareAntiJoin({info}, {}, {})",
                    probe.explain(),
                    build.explain()
                )
            }
            PhysicalPlan::RowProjection {
                child,
                explain_meta,
                ..
            } => {
                let info = explain_meta.info.as_deref().unwrap_or_default();
                format!("RowProjection({info}) -> {}", child.explain())
            }
            PhysicalPlan::KeyProjection {
                child,
                explain_meta,
                ..
            } => {
                let info = explain_meta.info.as_deref().unwrap_or_default();
                format!("Projection({info}) -> {}", child.explain())
            }
        }
    }

    pub fn table_reader(table: impl Into<String>, partitions: Vec<i64>) -> Self {
        PhysicalPlan::TableReader {
            table: table.into(),
            partitions,
            row_count: 10_000.0,
            keep_order: false,
            pushed: None,
            explain_meta: ExplainMeta {
                filtered_est: None,
                stats_pseudo: true,
                partition_access: String::new(),
                partition_names: Vec::new(),
                ..Default::default()
            },
        }
    }

    pub fn table_reader_parts(
        table: impl Into<String>,
        partitions: Vec<i64>,
        partition_names: Vec<String>,
        partition_access: impl Into<String>,
        row_count: f64,
        stats_pseudo: bool,
    ) -> Self {
        PhysicalPlan::TableReader {
            table: table.into(),
            partitions,
            row_count,
            keep_order: false,
            pushed: None,
            explain_meta: ExplainMeta {
                filtered_est: None,
                stats_pseudo,
                partition_access: partition_access.into(),
                partition_names,
                ..Default::default()
            },
        }
    }

    pub fn hash_agg(child: PhysicalPlan, info: impl Into<String>, est_rows: f64) -> Self {
        PhysicalPlan::HashAgg {
            child: Box::new(child),
            explain_meta: ExplainMeta {
                agg_est: est_rows,
                info: Some(info.into()),
                ..Default::default()
            },
            pushed_partial: false,
        }
    }

    pub fn hash_agg_cop(
        child: PhysicalPlan,
        info: impl Into<String>,
        cop_info: impl Into<String>,
        est_rows: f64,
    ) -> Self {
        let cop_info = cop_info.into();
        PhysicalPlan::HashAgg {
            child: Box::new(child),
            explain_meta: ExplainMeta {
                agg_est: est_rows,
                info: Some(info.into()),
                cop_info: (!cop_info.is_empty()).then_some(cop_info),
                ..Default::default()
            },
            pushed_partial: false,
        }
    }

    pub fn stream_agg(
        child: PhysicalPlan,
        info: impl Into<String>,
        cop_info: impl Into<String>,
        est_rows: f64,
    ) -> Self {
        let cop_info = cop_info.into();
        PhysicalPlan::StreamAgg {
            child: Box::new(child),
            explain_meta: ExplainMeta {
                agg_est: est_rows,
                info: Some(info.into()),
                cop_info: (!cop_info.is_empty()).then_some(cop_info),
                ..Default::default()
            },
        }
    }

    pub fn limit(child: PhysicalPlan, offset: u64, count: u64) -> Self {
        // TiDB folds the `Limit` away when the child's row count already fits:
        // a `TableDual` yields an exact row count, so `… FROM dual LIMIT 1`
        // keeps only `Projection -> TableDual`.
        if matches!(child, PhysicalPlan::TableDual { .. })
            && (offset + count) as f64 >= crate::core::explain::est_rows(&child)
        {
            return child;
        }
        PhysicalPlan::Limit {
            child: Box::new(child),
            offset,
            count,
        }
    }
}

fn dml_child(child: &Option<Box<PhysicalPlan>>) -> String {
    match child {
        Some(child) => format!(" -> {}", child.explain()),
        None => String::new(),
    }
}

fn index_plan_name(
    kind: &str,
    table: &str,
    index: &str,
    partitions: &[i64],
    pushed: Option<&ExprNode>,
) -> String {
    let mut name = if partitions.is_empty() {
        format!("{kind}_{table}_{index}")
    } else {
        format!(
            "{kind}_{table}_{index}_{}",
            partitions
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    if let Some(filter) = pushed {
        name.push_str(&format!("[{}]", filter.restore_string()));
    }
    name
}
